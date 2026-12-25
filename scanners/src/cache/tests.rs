//! The saved scan on every platform: the format round trip, and the replay with a fake log
//! against a real tree — a directory gone, a subfolder new, a subtree walked whole, a
//! hard-linked file grown through its other name.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::*;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("duscape-cache-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    // Canonical, as the app's roots are: on macOS `temp_dir()` is a symlink into `/private`.
    dir.canonicalize().expect("canonical temp dir")
}

/// A listing through `std::fs`, in the walkers' shape: directories at size 0, files with
/// their block size and length.
fn list_std(path: &Path) -> io::Result<DirEntries> {
    let mut directory = DirEntries::new(Arc::from(path));
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        directory.directory_inode = path.symlink_metadata()?.ino();
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        let is_dir = meta.is_dir();
        let (size, apparent, inode, links) = std_sizes(&meta, is_dir);
        directory.push(
            &entry.file_name(),
            EntryMeta {
                size,
                apparent,
                inode,
                links,
                is_dir,
                shared_extent: 0,
            },
        );
    }
    Ok(directory)
}

#[cfg(unix)]
fn std_sizes(meta: &fs::Metadata, is_dir: bool) -> (u64, u64, u64, u64) {
    use std::os::unix::fs::MetadataExt;
    if is_dir {
        (0, 0, meta.ino(), 1)
    } else {
        (meta.blocks() * 512, meta.len(), meta.ino(), meta.nlink())
    }
}

#[cfg(not(unix))]
fn std_sizes(meta: &fs::Metadata, is_dir: bool) -> (u64, u64, u64, u64) {
    if is_dir {
        (0, 0, 0, 1)
    } else {
        (meta.len(), meta.len(), 0, 1)
    }
}

/// A walk through `std::fs`, parent before child, as the walkers send it.
fn walk_std(root: &Path) -> Vec<DirEntries> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(listing) = list_std(&dir) else {
            continue;
        };
        let mut subs: Vec<PathBuf> = listing
            .iter()
            .filter(|(_, meta)| meta.is_dir)
            .map(|(name, _)| dir.join(name))
            .collect();
        subs.sort();
        subs.reverse();
        stack.extend(subs);
        out.push(listing);
    }
    out
}

fn lister(path: &Path, _depth: usize) -> io::Result<DirEntries> {
    list_std(path)
}

fn walker<'a>() -> Walker<'a> {
    Box::new(|path, _| Box::new(walk_std(path).into_iter()))
}

fn total<'a>(stream: impl IntoIterator<Item = &'a DirEntries>) -> (u64, u64) {
    let mut entries = 0;
    let mut bytes = 0;
    for directory in stream {
        entries += directory.len() as u64;
        bytes += directory.iter().map(|(_, m)| m.apparent).sum::<u64>();
    }
    (entries, bytes)
}

/// An entry as compared: its name, length and whether it is a folder.
type Named = (String, u64, bool);

/// Every directory's entries by name and length, order-free, for comparing two streams. A
/// directory read from a saved scan lists only what was kept and sums the rest
/// (`KEEP_FROM`); it compares equal to a fresh listing whose small files sum to the same,
/// so the entries below the threshold are folded into one line here, from either side.
fn listing_map<'a>(stream: impl IntoIterator<Item = &'a DirEntries>) -> Vec<(PathBuf, Vec<Named>)> {
    let mut out: Vec<_> = stream
        .into_iter()
        .map(|directory| {
            let mut entries: Vec<_> = directory
                .iter()
                .filter(|(_, meta)| kept(meta))
                .map(|(name, meta)| {
                    (
                        name.to_string_lossy().into_owned(),
                        meta.apparent,
                        meta.is_dir,
                    )
                })
                .collect();
            let mut rest = directory.unlisted;
            for (_, meta) in directory.iter().filter(|(_, meta)| !kept(meta)) {
                rest.add(meta);
            }
            if rest.count > 0 {
                entries.push(("<unlisted>".to_string(), rest.apparent, false));
                entries.push(("<unlisted count>".to_string(), rest.count, false));
            }
            entries.sort();
            (directory.path.to_path_buf(), entries)
        })
        .collect();
    out.sort();
    out
}

fn write(path: &Path, bytes: usize) {
    fs::write(path, vec![b'x'; bytes]).expect("write");
}

fn make_tree(root: &Path) {
    fs::create_dir_all(root.join("a/deep/deeper")).unwrap();
    // One file large enough to be kept one by one; the rest are summed.
    write(&root.join("a/big"), KEEP_FROM as usize + 1);
    fs::create_dir_all(root.join("b")).unwrap();
    fs::create_dir_all(root.join("gone/inside")).unwrap();
    write(&root.join("top.txt"), 10);
    write(&root.join("a/one"), 100);
    // Large enough to be kept one by one: the hard-link case below needs it listed.
    write(&root.join("a/deep/two"), KEEP_FROM as usize + 2);
    write(&root.join("a/deep/deeper/three"), 300);
    write(&root.join("b/four"), 400);
    write(&root.join("gone/five"), 500);
    write(&root.join("gone/inside/six"), 600);
}

fn key(root: &Path) -> Key {
    Key::new(root, ScanOptions::default())
}

fn stamp() -> Stamp {
    Stamp {
        event_id: 42,
        device: 7,
        log_uuid: "uuid".into(),
        mounts: Vec::new(),
        system: "kernel".into(),
        saved_at: 1_000_000,
    }
}

/// The writer thread finishes the file after the stream ends: wait for `ready`, briefly.
fn settle(mut ready: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ready() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the writer thread did not finish");
}

/// Record a walk of `root` into `cache`, and read it back.
fn save(root: &Path, cache: &Path) -> Saved {
    let recorded: Vec<DirEntries> =
        Recorder::new(walk_std(root).into_iter(), cache, key(root), stamp()).collect();
    assert!(!recorded.is_empty());
    settle(|| cache.join(key(root).file_name()).exists());
    Saved::open(cache, &key(root)).expect("the saved scan reads back")
}

#[test]
fn the_saved_scan_reads_back_as_it_was_written() {
    let dir = temp_dir("roundtrip");
    let root = dir.join("tree");
    make_tree(&root);
    let cache = dir.join("cache");
    let saved = save(&root, &cache);
    assert_eq!(saved.header.key, key(&root));
    assert_eq!(saved.header.stamp, stamp());
    assert_eq!(saved.header.directories, 7);
    assert_eq!(
        saved.header.entries, 8,
        "the six folders and the two big files are kept"
    );
    let a = saved
        .directories(&root)
        .find(|d| *d.path == *root.join("a"))
        .unwrap();
    assert_eq!(a.unlisted.count, 1, "`one` is summed, not listed");
    assert_eq!(a.unlisted.apparent, 100);
    assert!(a.iter().any(|(name, _)| name == "big"));
    let replayed: Vec<DirEntries> = saved.directories(&root).collect();
    assert_eq!(listing_map(&replayed), listing_map(&walk_std(&root)));
    // Nothing but the final file is left, and it is the owner's alone.
    let files: Vec<_> = fs::read_dir(&cache)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(cache.join(&files[0]))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_stopped_scan_saves_nothing() {
    let dir = temp_dir("stopped");
    let root = dir.join("tree");
    make_tree(&root);
    let cache = dir.join("cache");
    let mut recorder = Recorder::new(walk_std(&root).into_iter(), &cache, key(&root), stamp());
    let _ = recorder.next();
    drop(recorder);
    settle(|| fs::read_dir(&cache).unwrap().next().is_none());
    assert_eq!(Saved::open(&cache, &key(&root)).err(), Some(Unusable::None));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_file_for_another_key_or_a_damaged_one_is_not_used() {
    let dir = temp_dir("invalid");
    let root = dir.join("tree");
    make_tree(&root);
    let cache = dir.join("cache");
    let saved = save(&root, &cache);
    let other = Key {
        one_file_system: true,
        ..key(&root)
    };
    assert_ne!(other.file_name(), key(&root).file_name());
    fs::copy(
        cache.join(key(&root).file_name()),
        cache.join(other.file_name()),
    )
    .unwrap();
    assert_eq!(Saved::open(&cache, &other).err(), Some(Unusable::Invalid));
    // A byte flipped in the body fails the checksum; a truncated file fails the footer.
    let path = cache.join(key(&root).file_name());
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, &bytes[..bytes.len() - 5]).unwrap();
    assert_eq!(
        Saved::open(&cache, &key(&root)).err(),
        Some(Unusable::Invalid)
    );
    drop(saved);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn streaming_requires_the_root_record_with_its_catch_up_note() {
    let dir = temp_dir("stream-root");
    let root = dir.join("tree");
    make_tree(&root);
    let cache = dir.join("cache");
    let saved = save(&root, &cache);
    let key = key(&root);
    let stream: Vec<_> = SavedStream::open(&cache, &key, "catch up".into())
        .unwrap()
        .collect();
    assert_eq!(listing_map(&stream), listing_map(&walk_std(&root)));
    let noted: Vec<_> = stream
        .iter()
        .filter(|d| {
            d.issues
                .kinds
                .keys()
                .any(|(action, _)| *action == NOTE_OWED)
        })
        .map(|d| d.path.as_ref())
        .collect();
    assert_eq!(noted, [root.as_path()]);

    let path = cache.join(key.file_name());
    let header = encode_clear(&key, &saved.header.stamp);
    fs::write(&path, &header).unwrap();
    assert_eq!(peek(&cache, &key), Some(stamp()));
    assert_eq!(
        SavedStream::open(&cache, &key, String::new()).err(),
        Some(Unusable::Invalid)
    );

    // Even a well-formed gzip stream with only the footer has no catch-up marker.
    let mut packed = GzEncoder::new(header, Compression::default());
    packed
        .write_all(&encode_footer(0, 0, Fnv::new().finish()))
        .unwrap();
    fs::write(&path, packed.finish().unwrap()).unwrap();
    assert_eq!(
        SavedStream::open(&cache, &key, String::new()).err(),
        Some(Unusable::Invalid)
    );
    assert_eq!(Saved::open(&cache, &key).err(), Some(Unusable::Invalid));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn nothing_changed_replays_the_saved_scan_whole() {
    let dir = temp_dir("unchanged");
    let root = dir.join("tree");
    make_tree(&root);
    let cache = dir.join("cache");
    let saved = save(&root, &cache);
    let changes = Changes::default();
    let scan = CachedScan::new(saved, &root, &changes, &lister, 2, walker(), "note".into());
    let replayed: Vec<DirEntries> = scan.collect();
    assert_eq!(listing_map(&replayed), listing_map(&walk_std(&root)));
    // The root carries the note, and nothing else does.
    let notes: Vec<_> = replayed
        .iter()
        .filter(|d| {
            d.issues
                .kinds
                .keys()
                .any(|(action, _)| *action == NOTE_CAUGHT_UP)
        })
        .map(|d| d.path.to_path_buf())
        .collect();
    assert_eq!(notes, vec![root.clone()]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_changes_named_are_listed_again_and_the_rest_read_from_the_file() {
    let dir = temp_dir("changes");
    let root = dir.join("tree");
    make_tree(&root);
    let cache = dir.join("cache");
    let saved = save(&root, &cache);

    // A file grown, a folder removed with what was under it, a folder new with a subtree
    // under it, and a saved subtree the log says to walk whole after it changed.
    write(&root.join("a/one"), 1000);
    fs::remove_dir_all(root.join("gone")).unwrap();
    fs::create_dir_all(root.join("b/new/inner")).unwrap();
    write(&root.join("b/new/seven"), 700);
    write(&root.join("b/new/inner/eight"), 800);
    write(&root.join("a/deep/deeper/three"), 3000);
    let changes = Changes {
        listed: vec![PathBuf::from("a"), PathBuf::new(), PathBuf::from("b")],
        walked: vec![PathBuf::from("a/deep")],
        events: 5,
    };
    assert!(!too_stale(&changes, &saved.header));
    let scan = CachedScan::new(saved, &root, &changes, &lister, 2, walker(), "note".into());
    let replayed: Vec<DirEntries> = scan.collect();
    assert_eq!(listing_map(&replayed), listing_map(&walk_std(&root)));
    assert_eq!(total(&replayed), total(&walk_std(&root)));
    // Parents come before children, as the tree builder needs.
    let order: Vec<PathBuf> = replayed.iter().map(|d| d.path.to_path_buf()).collect();
    for (i, path) in order.iter().enumerate() {
        if let Some(parent) = path.parent()
            && parent.starts_with(&root)
        {
            {
                let at = order
                    .iter()
                    .position(|p| p == parent)
                    .expect("parent listed");
                assert!(at < i, "{parent:?} after {path:?}");
            }
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_changed_directory_that_is_gone_drops_what_was_under_it() {
    let dir = temp_dir("gone");
    let root = dir.join("tree");
    make_tree(&root);
    let cache = dir.join("cache");
    let saved = save(&root, &cache);
    fs::remove_dir_all(root.join("gone")).unwrap();
    // The log names the folder itself (its parent's event is what a walker would get, but
    // the folder's own removal is reported on it too), not its parent.
    let changes = Changes {
        listed: vec![PathBuf::from("gone"), PathBuf::from("gone/inside")],
        ..Changes::default()
    };
    let scan = CachedScan::new(saved, &root, &changes, &lister, 2, walker(), "note".into());
    let replayed: Vec<DirEntries> = scan.collect();
    assert!(
        replayed
            .iter()
            .all(|d| !d.path.starts_with(root.join("gone")))
    );
    assert_eq!(listing_map(&replayed), listing_map(&walk_std(&root)));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_child_only_event_repairs_its_parent_before_re_recording() {
    let dir = temp_dir("child-only");
    for change in ["new", "gone", "to-file", "to-folder"] {
        let root = dir.join(change);
        let child = root.join("parent/child");
        fs::create_dir_all(root.join("parent")).unwrap();
        match change {
            "new" => {}
            "to-folder" => write(&child, 2048),
            _ => {
                fs::create_dir(&child).unwrap();
                write(&child.join("old"), 2048);
            }
        }
        let cache = dir.join("cache");
        save(&root, &cache);
        match change {
            "gone" => fs::remove_dir_all(&child).unwrap(),
            "to-file" => {
                fs::remove_dir_all(&child).unwrap();
                write(&child, 4096);
            }
            _ => {
                if change == "to-folder" {
                    fs::remove_file(&child).unwrap();
                }
                fs::create_dir(&child).unwrap();
                write(&child.join("new"), 4096);
            }
        }
        let expected = listing_map(&walk_std(&root));
        for whole in [false, true] {
            let mut changes = Changes::default();
            if whole {
                changes.walked.push("parent/child".into());
            } else {
                changes.listed.push("parent/child".into());
            }
            let saved = Saved::open(&cache, &key(&root)).unwrap();
            let scan = CachedScan::new(saved, &root, &changes, &lister, 2, walker(), "note".into());
            let next = dir.join(format!("next-{change}-{whole}"));
            let replayed: Vec<_> = Recorder::new(scan, &next, key(&root), stamp()).collect();
            assert_eq!(listing_map(&replayed), expected, "{change} whole={whole}");
            settle(|| next.join(key(&root).file_name()).exists());
            let recorded = Saved::open(&next, &key(&root)).unwrap();
            let stream: Vec<_> = recorded.directories(&root).collect();
            assert_eq!(listing_map(&stream), expected, "{change} whole={whole}");
        }
    }
    let _ = fs::remove_dir_all(dir);
}

/// Check both the viewer's catch-up and the next saved scan it records.
fn replay_and_record(scan: CachedScan<'_>, next: &Path) -> [Vec<DirEntries>; 2] {
    let key = scan.header().key.clone();
    let replayed = Recorder::new(scan, next, key.clone(), stamp()).collect();
    settle(|| next.join(key.file_name()).exists());
    let next = Saved::open(next, &key).unwrap();
    [replayed, next.directories(&key.root).collect()]
}

fn child_event(path: &Path, whole: bool) -> Changes {
    let mut changes = Changes::default();
    if whole {
        changes.walked.push(path.to_path_buf());
    } else {
        changes.listed.push(path.to_path_buf());
    }
    changes
}

#[cfg(unix)]
#[test]
fn a_child_only_event_checks_the_parent_row_even_when_the_name_still_opens() {
    use std::os::unix::fs::{MetadataExt, symlink};
    for link in [false, true] {
        let dir = temp_dir("changed-row");
        let root = dir.join("tree");
        let item = root.join("item");
        fs::create_dir_all(&item).unwrap();
        fs::create_dir(root.join("other")).unwrap();
        write(&root.join("other/file"), 2 << 20);
        let cache = dir.join("cache");
        save(&root, &cache);
        fs::rename(&item, dir.join("old")).unwrap();
        if link {
            symlink("other", &item).unwrap();
        } else {
            fs::create_dir(&item).unwrap();
            write(&item.join("new"), 1 << 20);
        }
        let expected = listing_map(&walk_std(&root));
        for whole in [false, true] {
            let saved = Saved::open(&cache, &key(&root)).unwrap();
            let changes = child_event(Path::new("item"), whole);
            let list = |path: &Path, _| {
                assert!(!link || path != item, "must not list the link target");
                list_std(path)
            };
            let scan = CachedScan::new(saved, &root, &changes, &list, 2, walker(), "note".into());
            for pass in replay_and_record(scan, &dir.join(format!("next-{whole}"))) {
                assert_eq!(listing_map(&pass), expected);
                if !link {
                    let (_, row) = pass[0].iter().find(|(name, _)| *name == "item").unwrap();
                    assert_eq!(row.inode, item.metadata().unwrap().ino());
                }
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_change_at_a_boundary_relists_only_its_parent() {
    for (name, max_depth) in [("child", Some(2)), ("#snapshot", None)] {
        let dir = temp_dir("changed-boundary");
        let root = dir.join("tree");
        let parent = root.join("parent");
        let child = parent.join(name);
        fs::create_dir_all(&parent).unwrap();
        write(&child, 2 << 20);
        let cache = dir.join("cache");
        let key = Key {
            max_depth,
            ..key(&root)
        };
        Recorder::new(walk_std(&root).into_iter(), &cache, key.clone(), stamp()).count();
        settle(|| cache.join(key.file_name()).exists());
        fs::remove_file(&child).unwrap();
        fs::create_dir(&child).unwrap();
        write(&child.join("excluded"), 5000);
        let expected = listing_map(&[list_std(&root).unwrap(), list_std(&parent).unwrap()]);
        for whole in [false, true] {
            let saved = Saved::open(&cache, &key).unwrap();
            let changes = child_event(child.strip_prefix(&root).unwrap(), whole);
            let list = |path: &Path, _| {
                assert_eq!(path, parent);
                list_std(path)
            };
            let scan = CachedScan::new(
                saved,
                &root,
                &changes,
                &list,
                2,
                Box::new(|path, _| panic!("walked {path:?}")),
                "note".into(),
            );
            assert_eq!(scan.relisted(), 1);
            for pass in replay_and_record(scan, &dir.join(format!("next-{whole}"))) {
                assert_eq!(listing_map(&pass), expected);
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn a_retry_without_an_event_checks_the_saved_parent_before_walking() {
    use std::os::unix::fs::{MetadataExt, symlink};
    for link in [false, true] {
        let dir = temp_dir("retry-replaced");
        let root = dir.join("tree");
        let sub = root.join("sub");
        fs::create_dir_all(&sub).unwrap();
        write(&sub.join("partial"), 1024);
        let mut listings = walk_std(&root);
        listings[1].fail("stat", None, "temporary");
        let cache = dir.join("cache");
        Recorder::new(listings.into_iter(), &cache, key(&root), stamp()).count();
        settle(|| cache.join(key(&root).file_name()).exists());
        let saved = Saved::open(&cache, &key(&root)).unwrap();

        let old = dir.join("old");
        fs::rename(&sub, &old).unwrap();
        if link {
            symlink(&old, &sub).unwrap();
        } else {
            fs::create_dir(&sub).unwrap();
            write(&sub.join("new"), 2 << 20);
        }
        let now = sub.symlink_metadata().unwrap().ino();
        let scan = CachedScan::new(
            saved,
            &root,
            &Changes::default(),
            &lister,
            2,
            Box::new(|path, _| {
                assert_eq!(path, root, "check the parent before retrying the subtree");
                Box::new(walk_std(path).into_iter())
            }),
            "note".into(),
        );
        for pass in replay_and_record(scan, &dir.join("next")) {
            assert_eq!(listing_map(&pass), listing_map(&walk_std(&root)));
            if !link {
                assert_eq!(pass[0].iter().next().unwrap().1.inode, now);
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_failed_entry_beside_successful_entries_is_retried_without_an_event() {
    for kept in [1024, 2 << 20] {
        let dir = temp_dir("partial-retry");
        let root = dir.join("tree");
        fs::create_dir(&root).unwrap();
        write(&root.join("ok"), kept);
        let mut partial = list_std(&root).unwrap();
        write(&root.join("recovered"), 4 << 20);
        partial.fail("stat", Some("recovered".as_ref()), "temporary");
        let cache = dir.join("cache");
        let key = key(&root);
        Recorder::new(std::iter::once(partial), &cache, key.clone(), stamp()).count();
        settle(|| cache.join(key.file_name()).exists());
        let saved = Saved::open(&cache, &key).unwrap();
        let scan = CachedScan::new(
            saved,
            &root,
            &Changes::default(),
            &lister,
            2,
            walker(),
            "note".into(),
        );
        for pass in replay_and_record(scan, &dir.join("next")) {
            assert_eq!(listing_map(&pass), listing_map(&walk_std(&root)));
            assert_eq!(pass[0].failed, 0);
        }
        fs::remove_dir_all(dir).unwrap();
    }
}

fn mount_stamp(mount: &Path) -> Stamp {
    Stamp {
        mounts: vec![MountStamp {
            path: mount.to_path_buf(),
            source: "/dev/example".into(),
            kind: "apfs".into(),
            identity: Some((9, "other-uuid".into())),
        }],
        ..stamp()
    }
}

#[test]
fn an_excluded_mount_stays_excluded_across_events_and_recordings() {
    let dir = temp_dir("excluded-mount");
    for action in ["image", "left out"] {
        let root = dir.join(action);
        let mount = root.join("volume");
        fs::create_dir_all(mount.join("inside")).unwrap();
        write(&root.join("volume.dmg"), 8192);
        write(&mount.join("inside/repeated"), 4096);
        let identity = mount_stamp(&mount);
        let mut cache = dir.join("cache");
        let mut excluded = DirEntries::new(Arc::from(mount.as_path()));
        excluded.note(action, None, "omitted volume");
        let full = [list_std(&root).unwrap(), excluded];
        let expected = listing_map(&full);
        Recorder::new(full.into_iter(), &cache, key(&root), identity.clone()).count();
        for whole in [false, true] {
            settle(|| cache.join(key(&root).file_name()).exists());
            let saved = Saved::open(&cache, &key(&root)).unwrap();
            assert!(saved.header.stamp.same_volumes(&identity));
            let mut changes = Changes::default();
            let paths = vec!["volume".into(), "volume/inside".into()];
            if whole {
                changes.walked = paths;
            } else {
                changes.listed = paths;
            }
            let scan = CachedScan::new(
                saved,
                &root,
                &changes,
                &|path, _| panic!("listed excluded mount {path:?}"),
                2,
                Box::new(|path, _| panic!("walked excluded mount {path:?}")),
                "note".into(),
            );
            cache = dir.join(format!("next-{action}-{whole}"));
            let replayed: Vec<_> =
                Recorder::new(scan, &cache, key(&root), identity.clone()).collect();
            assert_eq!(listing_map(&replayed), expected);
            assert_eq!(replayed[1].issues.examples[0].action, action);
        }
        settle(|| cache.join(key(&root).file_name()).exists());
        let saved = Saved::open(&cache, &key(&root)).unwrap();
        assert_eq!(
            listing_map(&saved.directories(&root).collect::<Vec<_>>()),
            expected
        );
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn replay_near_a_mount_uses_the_original_scan_root() {
    let dir = temp_dir("mount-boundary");
    let root = dir.join("tree");
    let mount = root.join("parent/volume");
    fs::create_dir_all(mount.join("inside")).unwrap();
    let cache = dir.join("cache");
    let mut options = key(&root);
    options.one_file_system = true;
    let full = || {
        walk_std(&root)
            .into_iter()
            .filter(|d| !d.path.starts_with(&mount))
    };
    Recorder::new(full(), &cache, options.clone(), mount_stamp(&mount)).count();
    settle(|| cache.join(options.file_name()).exists());
    for changes in [
        Changes {
            listed: vec!["parent/volume/inside".into()],
            ..Changes::default()
        },
        Changes {
            walked: vec!["parent".into()],
            ..Changes::default()
        },
    ] {
        let saved = Saved::open(&cache, &options).unwrap();
        let scan = CachedScan::new(
            saved,
            &root,
            &changes,
            &|_, _| panic!("listed a nested volume"),
            2,
            Box::new(|path, depth| {
                assert_eq!(path, root);
                assert_eq!(depth, 0);
                Box::new(full())
            }),
            "note".into(),
        );
        let replayed: Vec<_> = scan.collect();
        assert_eq!(
            listing_map(&replayed),
            listing_map(&full().collect::<Vec<_>>())
        );
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn replay_filters_changes_and_new_children_before_reading_past_max_depth() {
    let dir = temp_dir("depth");
    let root = dir.join("tree");
    fs::create_dir_all(root.join("a/b/c")).unwrap();
    let mut options = key(&root);
    options.max_depth = Some(2);
    let cache = dir.join("cache");
    let full = || [list_std(&root).unwrap(), list_std(&root.join("a")).unwrap()];
    Recorder::new(full().into_iter(), &cache, options.clone(), stamp()).count();
    settle(|| cache.join(options.file_name()).exists());
    fs::create_dir(root.join("a/new")).unwrap();
    let changes = Changes {
        listed: vec!["a".into(), "a/b".into(), "a/b/c".into()],
        walked: vec!["a/b".into(), "a/b/c".into()],
        ..Changes::default()
    };
    let scan = CachedScan::new(
        Saved::open(&cache, &options).unwrap(),
        &root,
        &changes,
        &|path, depth| {
            assert_eq!(path, root.join("a"));
            assert_eq!(depth, 1);
            list_std(path)
        },
        2,
        Box::new(|path, _| panic!("walked {path:?}")),
        "note".into(),
    );
    assert_eq!(scan.relisted(), 1);
    assert_eq!(listing_map(&scan.collect::<Vec<_>>()), listing_map(&full()));
    let _ = fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn a_hard_linked_file_grown_through_another_name_is_patched_everywhere() {
    let dir = temp_dir("links");
    let root = dir.join("tree");
    make_tree(&root);
    fs::hard_link(root.join("a/one"), root.join("b/one-too")).unwrap();
    let cache = dir.join("cache");
    let saved = save(&root, &cache);
    // Written through `b`'s name, and `a/deep/two` linked into `b` since the save: the log
    // names `b` alone.
    write(&root.join("b/one-too"), 5000);
    fs::hard_link(root.join("a/deep/two"), root.join("b/two-too")).unwrap();
    let changes = Changes {
        listed: vec![PathBuf::from("b")],
        ..Changes::default()
    };
    let scan = CachedScan::new(saved, &root, &changes, &lister, 2, walker(), "note".into());
    let replayed: Vec<DirEntries> = scan.collect();
    let a = replayed
        .iter()
        .find(|d| *d.path == *root.join("a"))
        .unwrap();
    let (_, one) = a.iter().find(|(name, _)| *name == "one").unwrap();
    assert_eq!(
        one.apparent, 5000,
        "the saved copy under `a` took the size listed under `b`"
    );
    assert_eq!(one.links, 2);
    let deep = replayed
        .iter()
        .find(|d| *d.path == *root.join("a/deep"))
        .unwrap();
    let (_, two) = deep.iter().find(|(name, _)| *name == "two").unwrap();
    assert_eq!(
        two.links, 2,
        "the saved copy was one name; it has two now, and the ledger must see it"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The first or last saved folder can be the one that reports a changed link. A whole
/// subtree reports it through the walker, a single folder through the lister.
#[cfg(unix)]
#[test]
fn hard_link_totals_are_independent_of_where_the_log_reports_the_change() {
    use libduscape::{FileTree, Folder};

    let dir = temp_dir("link-order");
    let root = dir.join("tree");
    let cache = dir.join("cache");
    for name in ["a", "b"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    write(&root.join("a/link"), 4096);
    fs::hard_link(root.join("a/link"), root.join("b/link")).unwrap();
    drop(save(&root, &cache));
    write(&root.join("a/link"), 8192);

    let tree = |directories: Vec<DirEntries>| {
        let mut tree = FileTree::new(Folder::new(&root), &root);
        for directory in directories {
            tree.add_dir_entries(directory);
        }
        tree
    };
    let fresh = walk_std(&root);
    let listings = listing_map(&fresh);
    let expected = tree(fresh);
    for changed in ["a", "b"] {
        for whole in [false, true] {
            let mut changes = Changes::default();
            if whole {
                changes.walked.push(changed.into());
            } else {
                changes.listed.push(changed.into());
            }
            let saved = Saved::open(&cache, &key(&root)).unwrap();
            let scan = CachedScan::new(saved, &root, &changes, &lister, 2, walker(), "note".into());
            let replayed = scan.collect::<Vec<_>>();
            assert!(
                replayed[0]
                    .issues
                    .kinds
                    .keys()
                    .any(|(action, _)| *action == NOTE_CAUGHT_UP),
                "stable link ownership still permits incremental replay"
            );
            assert_eq!(listing_map(&replayed), listings, "{changes:?}");
            assert_eq!(
                tree(replayed).total_sizes(),
                expected.total_sizes(),
                "{changes:?}"
            );
        }
    }
    let _ = fs::remove_dir_all(dir);
}

/// A write followed by unlink leaves no new size in the only folder the log
/// names. Check a relisting, a subtree walk, and a removed ancestor.
#[cfg(unix)]
#[test]
fn losing_an_alias_refreshes_the_surviving_single_link() {
    let dir = temp_dir("lost-alias");
    let root = dir.join("tree");
    let cache = dir.join("cache");
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir_all(root.join("b/deep")).unwrap();
    let original = root.join("a/original");
    let alias = root.join("b/deep/alias");
    write(&original, 2 << 20);
    fs::hard_link(&original, &alias).unwrap();
    save(&root, &cache);
    write(&alias, 4 << 20);
    fs::remove_file(alias).unwrap();
    for changes in [
        Changes {
            listed: vec!["b/deep".into()],
            ..Changes::default()
        },
        Changes {
            walked: vec!["b".into()],
            ..Changes::default()
        },
        Changes {
            listed: vec![PathBuf::new()],
            ..Changes::default()
        },
    ] {
        if changes.listed == [PathBuf::new()] {
            fs::remove_dir_all(root.join("b")).unwrap();
        }
        let saved = Saved::open(&cache, &key(&root)).unwrap();
        let scan = CachedScan::new(saved, &root, &changes, &lister, 2, walker(), "note".into());
        let replayed: Vec<_> = scan.collect();
        assert_eq!(listing_map(&replayed), listing_map(&walk_std(&root)));
        let (_, survivor) = replayed
            .iter()
            .flat_map(DirEntries::iter)
            .find(|(name, _)| *name == "original")
            .unwrap();
        assert_eq!((survivor.links, survivor.apparent), (1, 4 << 20));
    }
    let _ = fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn a_new_link_to_a_trimmed_file_is_correct_before_fill_and_after_recording() {
    let dir = temp_dir("trimmed-origin");
    let root = dir.join("tree");
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir_all(root.join("b")).unwrap();
    write(&root.join("a/original"), 4096);
    let saved = save(&root, &dir.join("first"));
    assert!(saved.directories(&root).any(|d| d.unlisted.count == 1));
    fs::hard_link(root.join("a/original"), root.join("b/alias")).unwrap();
    write(&root.join("b/alias"), 4 << 20);
    let changes = Changes {
        listed: vec!["b".into()],
        ..Changes::default()
    };
    let scan = CachedScan::new(saved, &root, &changes, &lister, 2, walker(), "note".into());
    let second = dir.join("second");
    let replayed: Vec<_> = Recorder::new(scan, &second, key(&root), stamp()).collect();
    let expected = listing_map(&walk_std(&root));
    assert_eq!(listing_map(&replayed), expected);
    settle(|| second.join(key(&root).file_name()).exists());
    let recorded = Saved::open(&second, &key(&root)).unwrap();
    let directories: Vec<_> = recorded.directories(&root).collect();
    assert_eq!(listing_map(&directories), expected);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_new_clone_refreshes_its_unreported_origin() {
    use libduscape::{FileTree, Folder};

    let dir = temp_dir("new-clone");
    let root = dir.join("tree");
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir_all(root.join("b")).unwrap();
    write(&root.join("a/original"), 2 << 20);
    let saved = save(&root, &dir.join("cache"));
    write(&root.join("b/clone"), 2 << 20);
    // Model APFS reporting the same extent for both files only after cloning.
    let clones = |directory: DirEntries| {
        let mut listing = DirEntries::new(Arc::clone(&directory.path));
        for (name, meta) in directory.iter() {
            let mut entry = *meta;
            if !entry.is_dir {
                entry.shared_extent = 99;
                entry.size = 2 << 20;
            }
            listing.push(name, entry);
        }
        listing
    };
    let changes = Changes {
        listed: vec!["b".into()],
        ..Changes::default()
    };
    let walk: Walker<'_> =
        Box::new(move |path, _| Box::new(walk_std(path).into_iter().map(clones)));
    let list = |path: &Path, _| list_std(path).map(clones);
    let scan = CachedScan::new(saved, &root, &changes, &list, 2, walk, "note".into());
    let mut tree = FileTree::new(Folder::new(&root), &root);
    for directory in scan {
        tree.add_dir_entries(directory);
    }
    assert_eq!(tree.total_sizes().disk, 2 << 20);
    let _ = fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn a_link_in_a_new_subtree_patches_an_earlier_saved_folder() {
    let dir = temp_dir("new-link");
    let root = dir.join("tree");
    make_tree(&root);
    let cache = dir.join("cache");
    save(&root, &cache);
    fs::create_dir(root.join("b/new")).unwrap();
    fs::hard_link(root.join("a/big"), root.join("b/new/also-big")).unwrap();
    write(&root.join("b/new/also-big"), 8192);
    for changed in ["b", "b/new"] {
        let saved = Saved::open(&cache, &key(&root)).unwrap();
        let changes = Changes {
            listed: vec![changed.into()],
            ..Changes::default()
        };
        let scan = CachedScan::new(saved, &root, &changes, &lister, 2, walker(), "note".into());
        let replayed: Vec<_> = scan.collect();
        assert_eq!(listing_map(&replayed), listing_map(&walk_std(&root)));
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_walk_past_the_room_falls_back_before_yielding_any_saved_directory() {
    let dir = temp_dir("walk-room");
    let root = dir.join("tree");
    make_tree(&root);
    let saved = save(&root, &dir.join("cache"));
    write(&root.join("b/four"), 8192);
    let changes = Changes {
        walked: vec!["b".into()],
        ..Changes::default()
    };
    let mut scan = CachedScan::new(saved, &root, &changes, &lister, 2, walker(), "note".into());
    scan.room = 0;
    let replayed: Vec<_> = scan.collect();
    assert!(replayed.iter().all(|listing| listing.unlisted.is_zero()));
    assert_eq!(listing_map(&replayed), listing_map(&walk_std(&root)));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_new_snapshot_folder_obeys_the_saved_scan_option() {
    let dir = temp_dir("new-snapshot");
    let cache = dir.join("cache");
    for snapshots in [false, true] {
        let root = dir.join(format!("tree-{snapshots}"));
        fs::create_dir_all(&root).unwrap();
        let key = Key {
            snapshots,
            ..key(&root)
        };
        Recorder::new(walk_std(&root).into_iter(), &cache, key.clone(), stamp()).count();
        settle(|| cache.join(key.file_name()).exists());
        let saved = Saved::open(&cache, &key).unwrap();
        let snapshot = root.join(".snapshots");
        fs::create_dir_all(snapshot.join("yesterday")).unwrap();
        write(&snapshot.join("yesterday/file"), 8192);
        let changes = Changes {
            listed: vec![PathBuf::new(), ".snapshots/yesterday".into()],
            walked: vec![".snapshots".into()],
            ..Changes::default()
        };
        let list = |path: &Path, _depth| {
            let mut listing = list_std(path)?;
            if path == root {
                listing.leave_out(OsStr::new(".snapshots"), true, snapshots);
            }
            Ok(listing)
        };
        let scan = CachedScan::new(saved, &root, &changes, &list, 2, walker(), "note".into());
        let relisted = scan.relisted();
        let replayed: Vec<_> = scan.collect();
        let mut expected = walk_std(&root);
        if !snapshots {
            expected.retain(|listing| !listing.path.starts_with(&snapshot));
        }
        assert_eq!(listing_map(&replayed), listing_map(&expected));
        assert_eq!(relisted, if snapshots { 2 } else { 1 });
    }
    let _ = fs::remove_dir_all(dir);
}

/// `mv App App.old && mv App.new App`: the log names the parent alone, and by name nothing
/// happened to `App`. Its saved contents are another folder's now.
#[cfg(unix)]
#[test]
fn a_folder_swapped_for_another_of_its_name_is_walked_again() {
    let dir = temp_dir("swapped");
    let root = dir.join("tree");
    make_tree(&root);
    let cache = dir.join("cache");
    let saved = save(&root, &cache);
    fs::rename(root.join("a"), root.join("t")).unwrap();
    fs::rename(root.join("b"), root.join("a")).unwrap();
    fs::rename(root.join("t"), root.join("b")).unwrap();
    let changes = Changes {
        listed: vec![PathBuf::new()],
        ..Changes::default()
    };
    let scan = CachedScan::new(saved, &root, &changes, &lister, 2, walker(), "note".into());
    let replayed: Vec<DirEntries> = scan.collect();
    assert_eq!(listing_map(&replayed), listing_map(&walk_std(&root)));
    let _ = fs::remove_dir_all(&dir);
}

/// A folder that could not be read when the scan was saved is read once it can be, though
/// nothing in it changed and the log names nothing.
#[test]
fn a_folder_unreadable_when_saved_is_asked_for_again() {
    let dir = temp_dir("unread");
    let root = dir.join("tree");
    make_tree(&root);
    #[cfg(unix)]
    fs::hard_link(root.join("a/big"), root.join("a/deep/other-name")).unwrap();
    let cache = dir.join("cache");
    let then = walk_std(&root)
        .into_iter()
        .filter(|listing| !listing.path.starts_with(root.join("a/deep")))
        .chain(::std::iter::once({
            let mut unread = DirEntries::new(Arc::from(root.join("a/deep").as_path()));
            unread.fail("open", None, "not permitted");
            unread
        }));
    let _: Vec<_> = Recorder::new(then, &cache, key(&root), stamp()).collect();
    settle(|| cache.join(key(&root).file_name()).exists());
    let saved = Saved::open(&cache, &key(&root)).unwrap();
    // Even without any log entries, a walk of the previously unread folder
    // can update the size of a link saved earlier in the stream.
    #[cfg(unix)]
    write(&root.join("a/deep/other-name"), 8192);
    let nothing = Changes::default();
    let scan = CachedScan::new(saved, &root, &nothing, &lister, 2, walker(), "note".into());
    let replayed: Vec<DirEntries> = scan.collect();
    assert_eq!(listing_map(&replayed), listing_map(&walk_std(&root)));
    assert!(replayed.iter().all(|listing| listing.failed == 0));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn another_users_saved_scan_is_not_this_ones() {
    let mine = key(Path::new("/x"));
    let theirs = Key {
        user: mine.user + 1,
        ..mine.clone()
    };
    assert_ne!(mine.file_name(), theirs.file_name());
    let (read, _, _) = decode_clear(&encode_clear(&theirs, &stamp())).unwrap();
    assert_eq!(read, theirs);
}

/// A window can start a folder again while the last recording of it is still ending: each has
/// a part file of its own, so the old one stopping takes nothing from the new.
#[test]
fn two_recordings_of_one_folder_do_not_share_a_file() {
    let dir = temp_dir("two");
    let root = dir.join("tree");
    make_tree(&root);
    let cache = dir.join("cache");
    let record = || Recorder::new(walk_std(&root).into_iter(), &cache, key(&root), stamp());
    let mut stopped = record();
    let _ = stopped.next();
    let whole = record();
    drop(stopped);
    assert_eq!(whole.count(), 7);
    settle(|| Saved::open(&cache, &key(&root)).is_ok());
    let _ = fs::remove_dir_all(&dir);
}

/// An inode number names a file on one volume alone.
#[cfg(unix)]
#[test]
fn a_link_on_another_volume_is_not_patched() {
    let dir = temp_dir("volumes");
    let listing = |links| {
        let mut listing = DirEntries::new(Arc::from(dir.as_path()));
        let meta = EntryMeta {
            size: 4096 * links,
            apparent: 4096 * links,
            inode: 77,
            links,
            ..EntryMeta::default()
        };
        listing.push(OsStr::new("file"), meta);
        listing
    };
    let mut linked = Linked::default();
    linked.note(&listing(2));
    let links = |patched: DirEntries| patched.iter().next().unwrap().1.links;
    assert_eq!(links(linked.patch(listing(1))), 2, "the same volume");
    let elsewhere = linked.0.remove(&77).unwrap().into_values().next().unwrap();
    let other_device = device_of(&dir) + 1;
    linked
        .0
        .insert(77, HashMap::from([(other_device, elsewhere)]));
    assert_eq!(links(linked.patch(listing(1))), 1, "another volume");
    // A saved scope survives both decoding and a size patch, even when the
    // folder now reachable through that path is on another volume.
    let mut linked = Linked::default();
    let mut current = listing(2);
    current.inode_space = Some(0);
    linked.note(&current);
    for (space, expected) in [(0, 2), (u64::MAX, 3)] {
        let mut saved = listing(3);
        saved.inode_space = Some(space);
        let mut bytes = Vec::new();
        encode_directory(&mut bytes, None, b"", &saved);
        let record = Saved::record_at(&bytes, &mut 0).unwrap();
        let decoded = decode_directory(record, &dir, &mut Vec::new()).unwrap();
        let patched = linked.patch(decoded);
        assert_eq!(patched.inode_space, Some(space));
        assert_eq!(links(patched), expected);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn too_much_named_is_too_stale() {
    let header = Header {
        key: key(Path::new("/x")),
        stamp: stamp(),
        directories: 1000,
        entries: 0,
    };
    let few = Changes {
        listed: (0..64).map(|i| PathBuf::from(format!("d{i}"))).collect(),
        ..Changes::default()
    };
    assert!(!too_stale(&few, &header));
    let many = Changes {
        listed: (0..300).map(|i| PathBuf::from(format!("d{i}"))).collect(),
        ..Changes::default()
    };
    assert!(too_stale(&many, &header));
    let root_whole = Changes {
        walked: vec![PathBuf::new()],
        ..Changes::default()
    };
    assert!(too_stale(&root_whole, &header));
    // A small tree may have every one of its folders named and still be worth it.
    let small = Header {
        directories: 10,
        ..header
    };
    assert!(!too_stale(&few, &small));
}

#[test]
fn varints_round_trip() {
    for value in [0u64, 1, 127, 128, 300, u64::from(u32::MAX), u64::MAX] {
        let mut out = Vec::new();
        put_varint(&mut out, value);
        let mut cursor = Cursor {
            bytes: &out,
            pos: 0,
        };
        assert_eq!(cursor.varint(), Some(value));
        assert!(cursor.done());
    }
    let mut cursor = Cursor {
        bytes: &[0x80; 12],
        pos: 0,
    };
    assert_eq!(cursor.varint(), None, "an endless varint is not a number");
}

#[cfg(unix)]
#[test]
fn a_fill_cannot_add_a_link_to_an_already_charged_file() {
    use libduscape::model::{FileTree, Folder};
    for same_folder in [true, false] {
        let dir = temp_dir("fill-link");
        let root = dir.join("tree");
        let sub = root.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let source = if same_folder { &sub } else { &root }.join("large");
        write(&source, 2 << 20);
        write(&sub.join("small"), 1);
        let saved = save(&root, &dir.join("cache"));
        let mut tree = FileTree::new(Folder::new(&root), &root);
        for listing in saved.directories(&root) {
            tree.add_dir_entries(listing);
        }
        let before = tree.total_sizes();
        fs::hard_link(&source, sub.join("new")).unwrap();
        let listing = crate::fill::list_for_tests(&sub).unwrap();
        assert_eq!(tree.try_fill(&sub, &listing), None);
        assert_eq!(tree.total_sizes(), before);
        assert_eq!(tree.unfilled_folders(), [sub]);
        assert!(tree.needs_recount(&[]));
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_fill_compares_the_sharing_of_retained_rows_after_replay() {
    use libduscape::model::{FileTree, Folder};

    let dir = temp_dir("retained-sharing");
    let root = dir.join("tree");
    fs::create_dir_all(&root).unwrap();
    let listing = |extent, links| {
        let mut listing = DirEntries::new(Arc::from(root.as_path()));
        for (i, name) in ["one", "two"].into_iter().enumerate() {
            listing.push(
                name.as_ref(),
                EntryMeta {
                    inode: i as u64 + 11,
                    size: 2 << 20,
                    apparent: 2 << 20,
                    links,
                    shared_extent: extent,
                    ..Default::default()
                },
            );
        }
        listing.push(
            "trimmed".as_ref(),
            EntryMeta {
                inode: 21,
                size: 4096,
                apparent: 4096,
                links: 1,
                ..Default::default()
            },
        );
        listing
    };

    for (index, (before, after, links, accepted)) in [
        (0, 17, 1, false),
        (17, 0, 1, false),
        (17, 18, 1, false),
        (17, 17, 1, true),
        (0, 0, 2, false),
    ]
    .into_iter()
    .enumerate()
    {
        let cache = dir.join(format!("cache-{index}"));
        Recorder::new(
            [listing(before, 1)].into_iter(),
            &cache,
            key(&root),
            stamp(),
        )
        .count();
        settle(|| cache.join(key(&root).file_name()).exists());
        let saved = Saved::open(&cache, &key(&root)).unwrap();
        let mut tree = FileTree::new(Folder::new(&root), &root);
        for rows in saved.directories(&root) {
            tree.add_dir_entries(rows);
        }
        let total = tree.total_sizes();
        assert_eq!(
            tree.try_fill(&root, &listing(after, links)),
            accepted.then_some(true)
        );
        assert_eq!(tree.total_sizes(), total);
        assert_eq!(tree.unfilled_folders().is_empty(), accepted);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_trimmed_only_folder_still_checks_its_own_identity_on_fill() {
    use libduscape::model::{FileTree, Folder};
    for at_root in [false, true] {
        let dir = temp_dir("fill-replaced");
        let root = dir.join("tree");
        let sub = if at_root {
            root.clone()
        } else {
            root.join("sub")
        };
        fs::create_dir_all(&sub).unwrap();
        write(&sub.join("small"), 1);
        let saved = save(&root, &dir.join("cache"));
        let mut tree = FileTree::new(Folder::new(&root), &root);
        for listing in saved.directories(&root) {
            tree.add_dir_entries(listing);
        }
        let before = tree.total_sizes();
        fs::rename(&sub, dir.join("old")).unwrap();
        fs::create_dir(&sub).unwrap();
        write(&sub.join("new"), 2 << 20);
        let listing = crate::fill::list_for_tests(&sub).unwrap();
        assert_eq!(tree.try_fill(&sub, &listing), None);
        assert_eq!(tree.total_sizes(), before);
        assert_eq!(tree.unfilled_folders(), [sub]);
        assert!(tree.needs_recount(&[]));
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_fill_checks_the_open_mount_not_the_directory_it_covers() {
    use libduscape::model::{FileTree, Folder};
    let dir = temp_dir("fill-mount");
    let root = dir.join("tree");
    let mount = root.join("mount");
    fs::create_dir_all(&mount).unwrap();
    write(&mount.join("small"), 1);
    let mut parent = DirEntries::new(Arc::from(root.as_path()));
    parent.push(
        "mount".as_ref(),
        EntryMeta {
            inode: 11,
            is_dir: true,
            ..Default::default()
        },
    );
    let mut opened = list_std(&mount).unwrap();
    opened.directory_inode = 22;
    opened.inode_space = Some(222);
    let cache = dir.join("cache");
    Recorder::new([parent, opened].into_iter(), &cache, key(&root), stamp()).count();
    settle(|| cache.join(key(&root).file_name()).exists());
    let saved = Saved::open(&cache, &key(&root)).unwrap();
    for id in [11, 22, 33] {
        let mut tree = FileTree::new(Folder::new(&root), &root);
        for listing in saved.directories(&root) {
            tree.add_dir_entries(listing);
        }
        let mut fresh = list_std(&mount).unwrap();
        fresh.directory_inode = id;
        fresh.inode_space = Some(222);
        assert_eq!(tree.try_fill(&mount, &fresh), (id == 22).then_some(true));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_tree_holds_the_unlisted_sum_and_a_fill_puts_the_files_back() {
    use libduscape::model::{FileTree, Folder};
    let dir = temp_dir("fill");
    let root = dir.join("tree");
    make_tree(&root);
    let cache = dir.join("cache");
    let saved = save(&root, &cache);
    let mut tree = FileTree::new(Folder::new(&root), root.clone());
    for directory in saved.directories(&root) {
        tree.add_dir_entries(directory);
    }
    let mut fresh = FileTree::new(Folder::new(&root), root.clone());
    for directory in walk_std(&root) {
        fresh.add_dir_entries(directory);
    }
    assert_eq!(
        tree.get_total_size(),
        fresh.get_total_size(),
        "the sums stand in for the files"
    );
    assert_eq!(tree.get_total_descendants(), fresh.get_total_descendants());
    let mut to_fill = tree.unfilled_folders();
    to_fill.sort();
    assert_eq!(to_fill.len(), 6, "{to_fill:?}");
    for folder in &to_fill {
        assert!(tree.fill(folder, &list_std(folder).unwrap()));
    }
    assert!(tree.unfilled_folders().is_empty());
    assert_eq!(tree.get_total_size(), fresh.get_total_size());
    assert_eq!(tree.get_total_descendants(), fresh.get_total_descendants());
    let a = tree.get_current_folder();
    let _ = a;
    // Filling again changes nothing.
    assert!(!tree.fill(&to_fill[0], &list_std(&to_fill[0]).unwrap()));
    let _ = fs::remove_dir_all(&dir);
}

/// A saved scan's file as the sweep sees it: the clear header for `root` and `stamp` in
/// `version`'s format, and `bytes` of body.
fn saved_file(dir: &Path, root: &str, stamp: &Stamp, version: u32, bytes: usize) -> PathBuf {
    let key = key(Path::new(root));
    let mut contents = encode_clear(&key, stamp);
    contents[MAGIC.len()..MAGIC.len() + 4].copy_from_slice(&version.to_le_bytes());
    contents.resize(contents.len() + bytes, 0);
    let path = dir.join(key.file_name());
    fs::write(&path, contents).expect("write a saved scan");
    path
}

fn names(removed: &[Removed]) -> Vec<String> {
    let mut names: Vec<String> = removed
        .iter()
        .map(|removed| {
            removed
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

/// What can never be read again goes: an older format, one made
/// under another system, one whose volume's log was reset. A newer format (another build's),
/// another volume's, and what is not ours by name are left alone.
#[test]
fn the_sweep_removes_what_cannot_be_used_again() {
    let dir = temp_dir("sweep-dead");
    let now = stamp();
    let current = saved_file(&dir, "/current", &now, VERSION, 10);
    let older = saved_file(&dir, "/older", &now, VERSION - 1, 10);
    let newer = saved_file(&dir, "/newer", &now, VERSION + 1, 10);
    // A newer version need not have the same header layout after its version number.
    fs::OpenOptions::new()
        .write(true)
        .open(&newer)
        .unwrap()
        .set_len((MAGIC.len() + 4) as u64)
        .unwrap();
    let updated = saved_file(
        &dir,
        "/updated",
        &Stamp {
            system: "an older kernel".into(),
            ..now.clone()
        },
        VERSION,
        10,
    );
    let reset = saved_file(
        &dir,
        "/reset",
        &Stamp {
            log_uuid: "another log".into(),
            ..now.clone()
        },
        VERSION,
        10,
    );
    let elsewhere = saved_file(
        &dir,
        "/elsewhere",
        &Stamp {
            device: 8,
            log_uuid: "its own log".into(),
            ..now.clone()
        },
        VERSION,
        10,
    );
    fs::write(dir.join("garbage.scan"), b"not one").expect("write");
    fs::write(dir.join("notes.txt"), b"not ours").expect("write");

    let removed = sweep(&dir, &now, "none", u64::MAX);
    let mut expected: Vec<String> = [&older, &updated, &reset]
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    expected.sort();
    assert_eq!(names(&removed), expected);
    for path in [&current, &newer, &elsewhere] {
        assert!(path.exists(), "{} kept", path.display());
    }
    assert!(dir.join("notes.txt").exists() && dir.join("garbage.scan").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_sweep_keeps_a_saved_scan_with_a_large_mount_table() {
    let root = temp_dir("sweep-mounts");
    let cache = root.join("cache");
    let key = key(&root);
    let mut saved = stamp();
    for n in 0..72 {
        saved.mounts.push(MountStamp {
            path: format!("/Volumes/Example{n}").into(),
            source: format!("/dev/disk{n}").into(),
            kind: "apfs".into(),
            identity: Some((n, format!("{n:036}"))),
        });
    }
    let length = encode_clear(&key, &saved).len();
    assert!(length > 4096 && length <= MAX_HEADER);
    let listing = DirEntries::new(Arc::from(root.as_path()));
    Recorder::new(std::iter::once(listing), &cache, key.clone(), saved.clone()).count();
    settle(|| cache.join(key.file_name()).exists());
    assert_eq!(peek(&cache, &key), Some(saved.clone()));

    let removed = sweep(&cache, &stamp(), "other.scan", ROOM);
    assert!(removed.is_empty(), "{removed:?}");
    let stream = SavedStream::open(&cache, &key, String::new()).unwrap();
    assert_eq!(stream.count(), 1);
    assert_eq!(Saved::open(&cache, &key).unwrap().header.stamp, saved);
    let _ = fs::remove_dir_all(root);
}

/// Past the room, the least recently saved go first; the file just saved never does, however
/// old its neighbours make it look.
#[test]
fn the_sweep_keeps_the_saved_scans_within_the_room() {
    let dir = temp_dir("sweep-room");
    let at = |saved_at| Stamp {
        saved_at,
        ..stamp()
    };
    let just_saved = saved_file(&dir, "/just-saved", &at(1), VERSION, 1000);
    let oldest = saved_file(&dir, "/oldest", &at(2), VERSION, 1000);
    let newest = saved_file(&dir, "/newest", &at(3), VERSION, 1000);
    let size = fs::metadata(&oldest).unwrap().len();
    let keep = just_saved
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let removed = sweep(&dir, &stamp(), &keep, 2 * size + size / 2);
    assert_eq!(
        names(&removed),
        [oldest.file_name().unwrap().to_string_lossy()]
    );
    assert!(just_saved.exists() && newest.exists());

    // Even when it alone is past the room.
    let removed = sweep(&dir, &stamp(), &keep, 1);
    assert_eq!(
        names(&removed),
        [newest.file_name().unwrap().to_string_lossy()]
    );
    assert!(just_saved.exists());
    let _ = fs::remove_dir_all(&dir);
}

/// The id of a process that has ended: a fork of this one that exits at once. No program
/// is run, so it needs neither `true` on the `PATH` nor an executable the host can start:
/// under `qemu-user` (`docs/probes/cross-arch-tests.sh`, no binfmt) `execve` of this test
/// binary, a guest ELF, fails with `ENOEXEC`, and `fork` alone is emulated fine.
#[cfg(unix)]
fn exited_pid() -> i32 {
    // SAFETY: the child does nothing but `_exit`, which is async-signal-safe, so forking a
    // multi-threaded test process is sound; the parent reaps it with `waitpid`.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
    if pid == 0 {
        // SAFETY: ends the child without running destructors or atexit handlers.
        unsafe { libc::_exit(0) };
    }
    let mut status = 0;
    // SAFETY: `status` is a valid out-pointer for the call's duration.
    let reaped = unsafe { libc::waitpid(pid, &raw mut status, 0) };
    assert_eq!(reaped, pid, "waitpid: {}", std::io::Error::last_os_error());
    pid
}

/// A recording whose process is gone is removed; one this process or another live one is
/// making is left to finish.
#[cfg(unix)]
#[test]
fn the_sweep_removes_recordings_cut_short() {
    let dir = temp_dir("sweep-parts");
    let gone = exited_pid();
    let part = |pid| dir.join(format!("{}.0.{pid}.part", key(&dir).file_name()));
    let cut_short = part(gone);
    let mine = part(std::process::id() as i32);
    // Process 1 is always there, and not ours to signal: alive all the same.
    let launchd = part(1);
    for path in [&cut_short, &mine, &launchd] {
        fs::write(path, encode_clear(&key(&dir), &stamp())).expect("write");
    }
    let removed = sweep(&dir, &stamp(), "none", u64::MAX);
    assert_eq!(
        names(&removed),
        [cut_short.file_name().unwrap().to_string_lossy()]
    );
    assert!(mine.exists() && launchd.exists());
    let _ = fs::remove_dir_all(&dir);
}

/// `--clear-cache`: every saved scan goes, whatever its format, and nothing else.
#[test]
fn clearing_removes_every_saved_scan() {
    let dir = temp_dir("clear");
    saved_file(&dir, "/a", &stamp(), VERSION, 10);
    saved_file(&dir, "/b", &stamp(), VERSION - 1, 10);
    fs::write(dir.join("notes.txt"), b"not ours").expect("write");
    let mine = dir.join(format!("abc.scan.{}.part", std::process::id()));
    fs::write(&mine, b"part").expect("write");
    assert_eq!(clear(&dir).len(), 2);
    assert!(dir.join("notes.txt").exists() && mine.exists());
    let _ = fs::remove_dir_all(&dir);
}

/// A save sweeps after it: a file of an older format beside it is gone once the new one is in.
#[test]
fn a_save_sweeps_the_directory() {
    let root = temp_dir("sweep-save-root");
    make_tree(&root);
    let cache = temp_dir("sweep-save-cache");
    let older = saved_file(&cache, "/older", &stamp(), VERSION - 1, 10);
    save(&root, &cache);
    settle(|| !older.exists());
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn saving_and_clearing_a_mixed_directory_leave_foreign_files_alone() {
    let dir = temp_dir("mixed-cache");
    let root = dir.join("tree");
    make_tree(&root);
    let cache = dir.join("cache");
    fs::create_dir(&cache).unwrap();
    let foreign = [
        "personal.scan",
        "file.2147483646.part",
        "0000000000000000.scan",
        "0000000000000000.scan.1.2147483646.part",
    ];
    for name in foreign {
        fs::write(cache.join(name), b"another application's data").unwrap();
    }
    fs::write(
        cache.join("renamed.scan"),
        encode_clear(&key(&root), &stamp()),
    )
    .unwrap();
    save(&root, &cache);
    wait_for_saves(std::time::Duration::from_secs(2));
    assert_eq!(names(&clear(&cache)), [key(&root).file_name()]);
    for name in foreign {
        assert_eq!(
            fs::read(cache.join(name)).unwrap(),
            b"another application's data"
        );
    }
    assert!(cache.join("renamed.scan").exists());

    let exact = cache.join(key(&root).file_name());
    fs::write(&exact, b"collision").unwrap();
    Recorder::new(walk_std(&root).into_iter(), &cache, key(&root), stamp()).count();
    wait_for_saves(std::time::Duration::from_secs(2));
    assert_eq!(fs::read(exact).unwrap(), b"collision");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn root_disables_the_environment_selected_cache() {
    assert!(!cache_allowed(0));
    assert!(cache_allowed(501));
}

#[cfg(unix)]
#[test]
fn cache_part_creation_is_exclusive() {
    use std::os::unix::fs::symlink;

    let temp = temp_dir("exclusive-part");
    let victim = temp.join("existing");
    let part = temp.join("part");
    fs::write(&victim, b"keep").unwrap();
    symlink(&victim, &part).unwrap();
    assert_eq!(
        open_private(&part).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&victim).unwrap(), b"keep");
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn a_replaced_nested_volume_invalidates_the_saved_scan_stamp() {
    let root = temp_dir("relocated-volume");
    let key = key(&root);
    let mut then = stamp();
    then.mounts.push(MountStamp {
        path: root.join("mounted"),
        source: "/dev/disk7".into(),
        kind: "apfs".into(),
        identity: Some((7, "first-volume-log".into())),
    });
    let (decoded_key, saved, _) = decode_clear(&encode_clear(&key, &then)).unwrap();
    assert_eq!(decoded_key, key);
    assert_eq!(saved, then);
    let mut now = then.clone();
    now.event_id += 1;
    assert!(saved.same_volumes(&now));
    // A different filesystem can appear with the same mount path, device name and inode.
    now.mounts[0].identity.as_mut().unwrap().1 = "replacement-volume-log".into();
    assert!(!saved.same_volumes(&now));
    now.mounts.clear();
    assert!(!saved.same_volumes(&now));
    fs::remove_dir_all(root).unwrap();
}
