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
        system: "kernel".into(),
        saved_at: 1_000_000,
        mounts: vec![],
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
    // The root's saved listing still names `gone` — the log did not name the root — which is
    // what a walker whose directory vanished under it would send too.
    assert_eq!(replayed.len(), 5);
    let _ = fs::remove_dir_all(&dir);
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

/// What can never be read again goes: an older format, a file that is no saved scan, one made
/// under another system, one whose volume's log was reset. A newer format (another build's),
/// another volume's, and what is not ours by name are left alone.
#[test]
fn the_sweep_removes_what_cannot_be_used_again() {
    let dir = temp_dir("sweep-dead");
    let now = stamp();
    let current = saved_file(&dir, "/current", &now, VERSION, 10);
    let older = saved_file(&dir, "/older", &now, VERSION - 1, 10);
    let newer = saved_file(&dir, "/newer", &now, VERSION + 1, 10);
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
        .chain(["garbage.scan".to_string()])
        .collect();
    expected.sort();
    assert_eq!(names(&removed), expected);
    for path in [&current, &newer, &elsewhere] {
        assert!(path.exists(), "{} kept", path.display());
    }
    assert!(dir.join("notes.txt").exists());
    let _ = fs::remove_dir_all(&dir);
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
    let cut_short = dir.join(format!("abc.scan.{gone}.part"));
    let mine = dir.join(format!("abc.scan.{}.part", std::process::id()));
    // Process 1 is always there, and not ours to signal: alive all the same.
    let launchd = dir.join("abc.scan.1.part");
    for path in [&cut_short, &mine, &launchd] {
        fs::write(path, b"part").expect("write");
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

/// A reader is allowed to return one byte even when the buffer has room for many.
#[test]
fn a_header_survives_short_reads_and_leaves_the_body_unread() {
    struct OneByte<R>(R);
    impl<R: io::Read> io::Read for OneByte<R> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let length = out.len().min(1);
            self.0.read(&mut out[..length])
        }
    }
    let key = key(Path::new("/header"));
    let stamp = Stamp {
        system: "s".repeat(9000),
        ..stamp()
    };
    let header = encode_clear(&key, &stamp);
    let mut file = header.clone();
    file.extend_from_slice(b"body");
    let mut reader = OneByte(io::Cursor::new(file));
    let read = read_header(&mut reader).expect("one byte at a time is a valid read");
    assert_eq!(read, header);
    assert_eq!(decode_clear(&read), Some((key, stamp, header.len())));
    let mut body = Vec::new();
    io::Read::read_to_end(&mut reader, &mut body).unwrap();
    assert_eq!(body, b"body");
}

#[test]
fn a_truncated_or_oversized_header_is_refused() {
    let header = encode_clear(&key(Path::new("/header")), &stamp());
    for length in 0..header.len() {
        assert!(
            read_header(&mut &header[..length]).is_none(),
            "cut at {length}"
        );
    }
    let mut oversized = header[..MAGIC.len() + 4].to_vec();
    put_varint(&mut oversized, MAX_HEADER as u64 + 1);
    assert!(read_header(&mut oversized.as_slice()).is_none());
}

/// A tenth byte can carry one bit, not seven: previously high bits were silently lost.
#[test]
fn a_varint_wider_than_u64_is_refused_in_memory_and_on_a_stream() {
    for last in 2..=255u8 {
        let mut bytes = [0xFF; 10];
        bytes[9] = last;
        assert!(
            Cursor {
                bytes: &bytes,
                pos: 0
            }
            .varint()
            .is_none()
        );
        assert!(read_number(&mut bytes.as_slice()).is_none());
    }
    let mut bytes = Vec::new();
    put_varint(&mut bytes, u64::MAX);
    assert_eq!(read_number(&mut bytes.as_slice()), Some(u64::MAX));
}

#[test]
fn a_different_volume_at_the_same_path_invalidates_the_saved_scan() {
    let volume = MountedVolume {
        point: PathBuf::from("/scan/mounted"),
        device: 99,
        uuid: [1; 16],
    };
    let then = Stamp {
        mounts: vec![volume.clone()],
        ..stamp()
    };
    let mut now = then.clone();
    assert!(then.holds(&now));
    // Root/log/system/device and mount path all match. Root inode numbers can match too;
    // the persistent UUID is what distinguishes the replacement volume.
    now.mounts[0].uuid = [2; 16];
    assert!(!then.holds(&now));
    now.mounts.clear();
    assert!(
        !then.holds(&now),
        "unmounting also changes what the saved tree shows"
    );
    now.mounts = vec![volume];
    now.mounts[0].device += 1;
    assert!(
        !then.holds(&now),
        "a remount under a different device is re-read"
    );
    let key = key(Path::new("/scan"));
    let encoded = encode_clear(&key, &then);
    assert_eq!(decode_clear(&encoded).unwrap().1, then);
}

#[test]
fn every_header_reader_accepts_a_large_volume_manifest() {
    let dir = temp_dir("large-manifest");
    let root = dir.join("tree");
    make_tree(&root);
    let key = key(&root);
    let then = Stamp {
        mounts: (0..150)
            .map(|index| MountedVolume {
                point: PathBuf::from(format!("/scan/volume-{index:03}")),
                device: index,
                uuid: [1; 16],
            })
            .collect(),
        ..stamp()
    };
    assert!(encode_clear(&key, &then).len() > 4096);
    let _: Vec<_> =
        Recorder::new(walk_std(&root).into_iter(), &dir, key.clone(), then.clone()).collect();
    settle(|| Saved::open(&dir, &key).is_ok());
    assert_eq!(peek(&dir, &key), Some(then.clone()));
    let saved = Saved::open(&dir, &key).unwrap();
    let stream = SavedStream::open(&dir, &key, "saved".into()).unwrap();
    assert_eq!(stream.stamp, then);
    assert_eq!(stream.count() as u64, saved.header.directories);
    let removed = sweep(&dir, &then, &key.file_name(), ROOM);
    assert!(
        removed.is_empty(),
        "a large manifest is not a damaged header"
    );
    let _ = fs::remove_dir_all(dir);
}

mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn streamed_and_memory_numbers_agree(bytes in prop::collection::vec(any::<u8>(), 0..20)) {
            let memory = Cursor { bytes: &bytes, pos: 0 }.varint();
            prop_assert_eq!(memory, read_number(&mut bytes.as_slice()));
        }

        /// Both entry points must reject malformed fields without panicking. Prefix the bytes
        /// with a valid version and exact length so cases reach the newly added volume list.
        #[cfg(unix)]
        #[test]
        fn arbitrary_header_fields_are_refused_or_decoded_safely(fields in prop::collection::vec(any::<u8>(), 0..1024)) {
            let mut bytes = MAGIC.to_vec();
            bytes.extend_from_slice(&VERSION.to_le_bytes());
            put_bytes(&mut bytes, &fields);
            let read = read_header(&mut bytes.as_slice()).unwrap();
            prop_assert_eq!(decode_clear(&read), decode_clear(&bytes));
        }

        #[test]
        fn volume_manifests_round_trip(volumes in prop::collection::vec(("[a-z]{1,20}", any::<u64>(), prop::array::uniform16(any::<u8>())), 0..16)) {
            let stamp = Stamp {
                mounts: volumes.into_iter().map(|(point, device, uuid)| MountedVolume { point: PathBuf::from(point), device, uuid }).collect(),
                ..stamp()
            };
            let key = key(Path::new("/manifest"));
            let encoded = encode_clear(&key, &stamp);
            prop_assert_eq!(decode_clear(&encoded).unwrap().1, stamp);
        }
    }
}

#[test]
fn a_nonminimal_header_length_still_leaves_the_body_at_its_start() {
    let key = key(Path::new("/short"));
    let stamp = stamp();
    let header = encode_clear(&key, &stamp);
    let prefix = MAGIC.len() + 4;
    assert!(header[prefix] < 128);
    let mut bytes = header[..prefix].to_vec();
    bytes.extend_from_slice(&[header[prefix] | 0x80, 0]);
    bytes.extend_from_slice(&header[prefix + 1..]);
    bytes.extend_from_slice(b"body");
    let mut reader = bytes.as_slice();
    let read = read_header(&mut reader).unwrap();
    assert_eq!(decode_clear(&read).unwrap().1, stamp);
    assert_eq!(reader, b"body");
}

fn decoded_listing(
    parent: Option<u64>,
    name: &[u8],
    listing: &DirEntries,
    paths: &mut Vec<Arc<Path>>,
) -> Option<DirEntries> {
    let mut bytes = Vec::new();
    encode_directory(&mut bytes, parent, name, listing);
    let mut cursor = Cursor {
        bytes: &bytes,
        pos: 1,
    };
    decode_directory(cursor.bytes()?, Path::new("/saved-root"), paths).map(|(_, listing)| listing)
}

#[test]
fn saved_paths_cannot_leave_the_root_or_inject_entry_components() {
    let listing = DirEntries::new(Arc::from(Path::new("/saved-root")));
    let mut paths = vec![Arc::from(Path::new("/saved-root"))];
    for name in [
        b"/outside".as_slice(),
        b"../outside",
        b"a/../../outside",
        b"a\0b",
    ] {
        assert!(decoded_listing(None, name, &listing, &mut paths).is_none());
        assert_eq!(
            paths.len(),
            1,
            "a failed decode must not publish a parent path"
        );
    }
    for name in [b"a/b".as_slice(), b"", b".", b".."] {
        assert!(decoded_listing(Some(0), name, &listing, &mut paths).is_none());
        assert_eq!(paths.len(), 1);
    }
    for name in ["/outside", "..", "a/b", "a\0b", ""] {
        let mut bad = DirEntries::new(Arc::from(Path::new("/saved-root")));
        bad.push(
            name.as_ref(),
            EntryMeta {
                size: KEEP_FROM,
                ..Default::default()
            },
        );
        assert!(decoded_listing(None, b"", &bad, &mut paths).is_none());
        assert_eq!(paths.len(), 1);
    }
    assert!(decoded_listing(None, b"a/b", &listing, &mut paths).is_some());
    assert!(decoded_listing(Some(1), b"child", &listing, &mut paths).is_some());
    assert_eq!(
        paths.last().unwrap().as_ref(),
        Path::new("/saved-root/a/b/child")
    );
}

#[test]
fn a_truncated_large_record_is_not_read_as_an_empty_record() {
    let mut bytes = vec![DIRECTORY];
    put_varint(&mut bytes, 1 << 30);
    let mut records = Records {
        reader: bytes.as_slice(),
    };
    assert!(records.next().is_none());
}

mod directory_properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn arbitrary_directory_fields_cannot_publish_a_path_on_failure(
            record in prop::collection::vec(any::<u8>(), 0..1024)
        ) {
            let root = Path::new("/saved-root");
            let mut paths = vec![Arc::from(root)];
            if let Some((_, directory)) = decode_directory(&record, root, &mut paths) {
                prop_assert!(directory.path.starts_with(root));
                prop_assert_eq!(paths.len(), 2);
                for (name, _) in directory.iter() {
                    prop_assert_eq!(Path::new(name).file_name(), Some(name));
                    prop_assert!(!name.as_encoded_bytes().contains(&0));
                }
            } else {
                prop_assert_eq!(paths, vec![Arc::from(root)]);
            }
        }
    }
}
