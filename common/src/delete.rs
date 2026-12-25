//! Deleting what a viewer shows: from disk, and never NTFS's own files.
//!
//! A viewer confirms first, then calls [`remove`] for each [`FileToDelete`], and takes each one
//! that succeeded off its tree with [`crate::FileTree::delete_file`], so the space freed is only
//! what actually left the disk. A window calls [`remove_counting`] on a thread of its own
//! instead, and shows the [`Tally`] it keeps: a folder of thousands of files takes seconds.

use ::std::ffi::OsStr;
use ::std::io;
use ::std::path::{Component, Path};
use ::std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::FileToDelete;
use crate::metafiles::is_metafile_path;

/// Check the selection and capture the identities that the confirmation will cover.
/// Both operations may wait for disk. Run on a worker and discard a cancelled batch.
pub fn prepare(files: &mut [FileToDelete], cancelled: impl Fn() -> bool) -> Result<bool, String> {
    for file in files {
        if cancelled() {
            return Ok(false);
        }
        if let Some(why) = refused(std::slice::from_ref(file)) {
            return Err(why);
        }
        file.try_capture_identity().map_err(|error| {
            format!("Could not confirm {}: {error}", file.full_path().display())
        })?;
    }
    Ok(!cancelled())
}

/// Why `files` must not be deleted, if one of them must not, naming the first such: one whose
/// path is not one of plain names below the scan's folder, an NTFS metadata file the Windows
/// walker added at a volume's root, or anything in a volume's local snapshots
/// ([`crate::snapshots::FOLDER`]) or in an archive, which is no path on disk. The filesystem
/// would refuse some and find nothing at others, but a viewer should refuse the whole request up
/// front — deleting the rest of a selection and quietly skipping one would leave it unclear
/// what happened.
#[must_use]
pub fn refused(files: &[FileToDelete]) -> Option<String> {
    let name = |file: &FileToDelete| {
        file.path_to_file
            .last()
            .map_or_default(|name| name.to_string_lossy().into_owned())
    };
    if let Some(why) = files.iter().find_map(misnamed) {
        return Some(why);
    }
    if let Some(file) = files
        .iter()
        .find(|file| is_metafile_path(&file.path_in_filesystem, &file.path_to_file))
    {
        return Some(format!(
            "NTFS metadata belongs to the filesystem and cannot be deleted: {}",
            name(file)
        ));
    }
    if let Some(file) = files.iter().find(|file| in_snapshot(file)) {
        return Some(format!(
            "{} is in a local snapshot, which is read-only: its space is freed by deleting the \
             snapshot (tmutil deletelocalsnapshots)",
            name(file)
        ));
    }
    // An archive's entry is no file on disk: the archive is one file, deleted whole or changed
    // with an archive tool.
    files.iter().find_map(|file| {
        if file.inside_archive {
            return Some(format!(
                "{} is inside an archive: delete the archive, or change it with an archive tool",
                name(file)
            ));
        }
        let (archive, _) = crate::archive::member_of(&file.full_path())?;
        Some(format!(
            "{} is inside {}, an archive: delete the archive, or change it with an archive tool",
            name(file),
            crate::archive::display_name(&archive)
        ))
    })
}

/// Why `file`'s path cannot be trusted to stay below the scan's folder, if it cannot: no names at
/// all, which is that folder itself, or a name that is not exactly one plain name. No listing of
/// the kernel's holds one, but the ext4 and NTFS readers take names from the disk, where a
/// crafted image can hold anything: joined on, `..` goes up, `/etc` starts again at the root and
/// `C:` at the drive.
fn misnamed(file: &FileToDelete) -> Option<String> {
    if file.path_to_file.is_empty() {
        return Some("The folder scanned is not deleted from inside it".to_string());
    }
    let name = file.path_to_file.iter().find(|name| !is_plain(name))?;
    Some(format!(
        "{name:?} is no name for a file, so what it would delete is not certain: check the disk"
    ))
}

/// Whether `name` is one plain name: a single [`Component::Normal`] and all of it (`a/` and
/// `a/.` have that component too), with no NUL and, on Windows, no `:`, which names a stream of
/// another file.
fn is_plain(name: &OsStr) -> bool {
    let mut parts = Path::new(name).components();
    matches!((parts.next(), parts.next()), (Some(Component::Normal(part)), None) if part == name)
        && !name.as_encoded_bytes().contains(&0)
        && !(cfg!(windows) && name.as_encoded_bytes().contains(&b':'))
}

/// A tree selection knows it is virtual. Keep the missing-path fallback for
/// direct callers that did not select from a tree.
fn in_snapshot(file: &FileToDelete) -> bool {
    file.inside_snapshot
        || file
            .path_to_file
            .first()
            .is_some_and(|name| name == crate::snapshots::FOLDER)
            && ::std::fs::symlink_metadata(file.full_path()).is_err()
}

/// What a delete under way has done, for whoever shows it, and a way to stop it: shared between
/// the thread removing and the window drawing, so the removal never waits on the window.
#[derive(Debug, Default)]
pub struct Tally {
    removed: AtomicU64,
    stop: AtomicBool,
}

impl Tally {
    /// Entries removed so far: files, links and folders, each one, as a folder's
    /// `num_descendants` counts them (and the folder itself).
    #[must_use]
    pub fn removed(&self) -> u64 {
        self.removed.load(Ordering::Relaxed)
    }

    /// Count `entries` removed by other means — moved to a Trash whole, say.
    pub fn add(&self, entries: u64) {
        self.removed.fetch_add(entries, Ordering::Relaxed);
    }

    /// Ask the removal to stop, after the entry it is on.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// Remove `file` from disk: a file, or a folder and everything in it. A symbolic link or junction
/// is removed itself, never what it points to, and a folder with a filesystem mounted in it is
/// refused whole ([`io::ErrorKind::CrossesDevices`], naming the mount; Linux and macOS). What
/// [`refused`] refuses is refused here too.
pub fn remove(file: &FileToDelete) -> io::Result<()> {
    remove_counting(file, &Tally::default())
}

/// [`remove`], counting each entry in `tally` as it goes and stopping, with
/// [`io::ErrorKind::Interrupted`], once [`Tally::stop`] is called. Stopped or failed part way, a
/// folder keeps what was not reached yet.
pub fn remove_counting(file: &FileToDelete, tally: &Tally) -> io::Result<()> {
    if let Some(why) = refused(::std::slice::from_ref(file)) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
    }
    if tally.stopped() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
    }
    platform::remove(file, tally)
}

#[cfg(unix)]
#[path = "delete/unix.rs"]
mod platform;

#[cfg(windows)]
#[path = "delete/windows.rs"]
mod platform;

#[cfg(not(any(unix, windows)))]
mod platform {
    use super::{FileToDelete, Tally, io};

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Identity;

    impl Identity {
        pub(super) fn inode(&self) -> u64 {
            0
        }
        pub(super) fn length(&self) -> Option<u64> {
            None
        }
        pub(super) fn is_folder(&self) -> bool {
            false
        }
    }

    pub(super) fn identity(_: &FileToDelete) -> io::Result<Identity> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn remove(_: &FileToDelete, _: &Tally) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

pub use platform::Identity;

/// Metadata retained before the asynchronous confirmation worker touches disk.
#[derive(Clone, Copy)]
pub struct ScannedFile {
    pub(crate) len: u64,
    pub(crate) archive: Option<crate::archive::Stamp>,
}

/// Identify a deletion target before asking for confirmation.
pub fn identity(file: &FileToDelete) -> io::Result<Identity> {
    if let Some(why) = misnamed(file) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
    }
    let current = platform::identity(file)?;
    #[cfg(unix)]
    if file.scanned_device != 0 && current.device() != file.scanned_device {
        return Err(changed());
    }
    if let Some(scanned) = file.scanned_file {
        if current.length().is_some_and(|len| len != scanned.len) {
            return Err(changed());
        }
        // An indexed archive can be rewritten in place without changing length.
        if let Some(expected) = scanned.archive {
            let opened = crate::os::open_archive(&file.full_path())?;
            check_archive(expected, &opened)?;
        }
    }
    // The scan may already be stale when the worker first reaches disk. A prompt
    // for a file can never authorize a recursive operation on its replacement.
    if current.is_folder() != (file.file_type == crate::tiles::FileType::Folder)
        || (file.scanned_inode != 0 && current.inode() != file.scanned_inode)
        // Even the same directory can gain contents after an empty scan.
        || (current.is_folder() && file.num_descendants == Some(0)
            && std::fs::read_dir(file.full_path())?.next().is_some())
    {
        return Err(changed());
    }
    Ok(current)
}

// Permanent deletion checks the indexed file through the handle it is removing
// (on Unix, opened relative to the verified parent). A pathname may have moved.
fn check_archive(expected: crate::archive::Stamp, opened: &std::fs::File) -> io::Result<()> {
    if crate::archive::Stamp::of(opened)? != expected {
        return Err(changed());
    }
    Ok(())
}

/// Revalidate a confirmation before handing its pathname to an operating system Trash API.
pub fn verify_target(file: &FileToDelete) -> io::Result<()> {
    if let Some(why) = refused(::std::slice::from_ref(file)) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
    }
    check_identity(file, &identity(file)?)
}

fn check_identity(file: &FileToDelete, current: &Identity) -> io::Result<()> {
    match &file.identity {
        Some(Ok(confirmed)) if confirmed != current => Err(changed()),
        Some(Err(kind)) => Err(io::Error::new(
            *kind,
            "could not identify the selected entry",
        )),
        _ => Ok(()),
    }
}

fn changed() -> io::Error {
    io::Error::other("the selected entry or its location changed; rescan and select it again")
}

#[cfg(test)]
mod tests {
    use ::std::ffi::OsString;
    use ::std::fs;
    use ::std::io;
    use ::std::path::PathBuf;

    use super::{Tally, refused, remove, remove_counting};
    use crate::FileToDelete;
    use crate::model::Sizes;
    use crate::tiles::FileType;

    fn to_delete(root: PathBuf, path: &[&str], file_type: FileType) -> FileToDelete {
        FileToDelete {
            inside_archive: false,
            inside_snapshot: false,
            scanned_file: None,
            scanned_inode: 0,
            scanned_device: 0,
            identity: None,
            path_in_filesystem: root,
            path_to_file: path.iter().map(OsString::from).collect(),
            file_type,
            num_descendants: None,
            size: 0,
            sizes: Sizes::ZERO,
        }
    }

    #[test]
    fn an_expanded_archive_is_confirmed_as_one_file_only() {
        let dir =
            ::std::env::temp_dir().join(format!("duscape-archive-kind-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let name = "app.zip";
        let path = dir.join(name);
        fs::write(
            &path,
            crate::archive::stored_zip(&[("inside", b"contents")]),
        )
        .unwrap();
        let mut tree = crate::FileTree::new(crate::Folder::new(&dir), &dir);
        tree.add_entry(
            crate::scan::EntryMeta {
                apparent: path.metadata().unwrap().len(),
                ..Default::default()
            },
            &tree.path_in_filesystem.join(name),
        );
        assert!(tree.expand_archive(
            name.as_ref(),
            &crate::archive::read_index(&path).unwrap().members
        ));
        let mut files = [FileToDelete::unconfirmed(&tree, &[name.into()]).unwrap()];
        assert_eq!(files[0].file_type, FileType::File);
        assert_eq!(files[0].num_descendants, None);
        assert_eq!(super::prepare(&mut files, || false), Ok(true));
        super::verify_target(&files[0]).unwrap();
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("keep"), "unrelated").unwrap();
        fs::write(path.join("inside"), "another real file").unwrap();
        tree.enter_folder(name.as_ref());
        let mut member = FileToDelete::unconfirmed(&tree, &["inside".into()]).unwrap();
        assert!(super::prepare(std::slice::from_mut(&mut member), || false).is_err());
        assert!(remove(&member).is_err());
        assert!(path.join("inside").exists());
        assert!(super::prepare(&mut files, || false).is_err());
        assert!(super::verify_target(&files[0]).is_err());
        assert!(remove(&files[0]).is_err());
        assert!(path.join("keep").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_replacement_after_confirmation_is_left_in_place() {
        let root =
            ::std::env::temp_dir().join(format!("duscape-replaced-entry-{}", ::std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("selected"), b"selected").unwrap();
        let mut target = to_delete(root.clone(), &["selected"], FileType::File);
        target.identity = Some(super::identity(&target).map_err(|error| error.kind()));
        assert!(target.identity.as_ref().unwrap().is_ok());
        fs::rename(root.join("selected"), root.join("original")).unwrap();
        fs::write(root.join("selected"), b"replacement").unwrap();

        let tally = Tally::default();
        assert!(remove_counting(&target, &tally).is_err());
        assert_eq!(tally.removed(), 0);
        assert_eq!(fs::read(root.join("selected")).unwrap(), b"replacement");

        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_replacing_an_intermediate_directory_is_refused() {
        let root = ::std::env::temp_dir()
            .join(format!("duscape-replaced-parent-{}", ::std::process::id()));
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::create_dir_all(root.join("other/b")).unwrap();
        fs::write(root.join("a/b/file"), b"selected").unwrap();
        fs::write(root.join("other/b/file"), b"keep").unwrap();
        let mut target = to_delete(root.clone(), &["a", "b", "file"], FileType::File);
        target.identity = Some(super::identity(&target).map_err(|error| error.kind()));
        assert!(target.identity.as_ref().unwrap().is_ok());
        fs::rename(root.join("a"), root.join("original")).unwrap();
        std::os::unix::fs::symlink(root.join("other"), root.join("a")).unwrap();

        assert!(remove(&target).is_err());
        assert_eq!(fs::read(root.join("other/b/file")).unwrap(), b"keep");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_file_and_a_folder_are_removed() {
        let dir = ::std::env::temp_dir().join("duscape_delete_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("folder").join("inner")).expect("create folders");
        fs::write(dir.join("folder").join("inner").join("file"), b"x").expect("write");
        fs::write(dir.join("loose"), b"x").expect("write");

        remove(&to_delete(dir.clone(), &["loose"], FileType::File)).expect("remove a file");
        remove(&to_delete(dir.clone(), &["folder"], FileType::Folder)).expect("remove a folder");
        assert!(!dir.join("loose").exists());
        assert!(!dir.join("folder").exists());
        assert!(remove(&to_delete(dir.clone(), &["loose"], FileType::File)).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    /// A path that is not one of plain names is refused before anything looks at the disk: it
    /// would leave the scan's folder, and here reach a file beside it.
    #[test]
    fn a_name_that_leaves_the_folder_is_refused() {
        let dir = ::std::env::temp_dir().join("duscape_delete_misnamed_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("scan").join("a")).expect("create folders");
        fs::write(dir.join("keep"), b"x").expect("write");
        let keep = dir.join("keep");
        let keep = keep.to_str().expect("a plain path");
        for path in [
            &["..", "keep"][..],
            &["../keep"],
            &["a", "../../keep"],
            &[keep],
            &["a", "."],
            &["a/"],
            &["a/."],
            &["a", ""],
            &["a\0b"],
            &[],
        ] {
            let file = to_delete(dir.join("scan"), path, FileType::File);
            assert!(refused(::std::slice::from_ref(&file)).is_some(), "{path:?}");
            let error = remove(&file).expect_err("refused");
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{path:?}");
        }
        if cfg!(windows) {
            for name in ["C:", "C:x", r"a\b", "file:stream"] {
                assert!(refused(&[to_delete(dir.join("scan"), &[name], FileType::File)]).is_some());
            }
        }
        assert!(dir.join("keep").exists() && dir.join("scan").join("a").exists());
        for name in ["a", "..a", "a..", "-rf", " ", "a b"] {
            let file = to_delete(dir.join("scan"), &[name], FileType::File);
            assert_eq!(refused(&[file]), None, "{name:?}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// Every entry is counted as it goes, the folder too — what a folder's `num_descendants`
    /// and itself make — and a read-only file is no bar, as it was none to `remove_dir_all`.
    #[test]
    fn a_folder_is_removed_counting_each_entry_read_only_ones_too() {
        let dir = ::std::env::temp_dir().join("duscape_delete_counting_test");
        let _ = fs::remove_dir_all(&dir);
        let inner = dir.join("folder").join("inner");
        fs::create_dir_all(inner.join("deeper")).expect("create folders");
        for name in ["a", "b", "c"] {
            fs::write(inner.join(name), b"x").expect("write");
        }
        let locked = inner.join("deeper").join("locked");
        fs::write(&locked, b"x").expect("write");
        let mut permissions = fs::metadata(&locked).expect("metadata").permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&locked, permissions).expect("read-only");

        let tally = Tally::default();
        remove_counting(
            &to_delete(dir.clone(), &["folder"], FileType::Folder),
            &tally,
        )
        .expect("removed");
        assert!(!dir.join("folder").exists());
        // folder, inner, deeper, a, b, c, locked.
        assert_eq!(tally.removed(), 7);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A read-only file deleted from one folder stays read-only where it is hard-linked from
    /// another: the attribute belongs to the file, and is never cleared to delete it.
    #[test]
    fn a_read_only_files_other_links_stay_read_only() {
        let dir = ::std::env::temp_dir().join("duscape_delete_link_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("clone")).expect("create");
        fs::create_dir_all(dir.join("original")).expect("create");
        let original = dir.join("original").join("object");
        fs::write(&original, b"x").expect("write");
        let mut permissions = fs::metadata(&original).expect("metadata").permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&original, permissions).expect("read-only");
        if fs::hard_link(&original, dir.join("clone").join("object")).is_err() {
            // A filesystem with no hard links has nothing to show here.
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        remove(&to_delete(dir.clone(), &["clone"], FileType::Folder)).expect("removed");
        assert!(!dir.join("clone").exists());
        assert!(
            fs::metadata(&original)
                .expect("still there")
                .permissions()
                .readonly(),
            "the original's attribute untouched"
        );
        let mut permissions = fs::metadata(&original).expect("metadata").permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        let _ = fs::set_permissions(&original, permissions);
        let _ = fs::remove_dir_all(&dir);
    }

    /// What is inside an archive is no file on disk: refused, before anything is touched; the
    /// archive itself is deleted like any file.
    #[test]
    fn what_is_inside_an_archive_is_refused_and_the_archive_is_not() {
        let dir = ::std::env::temp_dir().join("duscape_delete_archive_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create");
        fs::write(
            dir.join("lib.jar"),
            crate::archive::stored_zip(&[("a/b.class", b"x")]),
        )
        .expect("write");
        let inside = to_delete(dir.clone(), &["lib.jar", "a", "b.class"], FileType::File);
        let why = refused(::std::slice::from_ref(&inside)).expect("refused");
        assert!(why.starts_with("b.class is inside lib.jar"), "{why}");
        assert!(remove(&inside).is_err());
        let archive = to_delete(dir.clone(), &["lib.jar"], FileType::Folder);
        assert_eq!(refused(::std::slice::from_ref(&archive)), None);
        remove(&archive).expect("the archive deleted");
        assert!(!dir.join("lib.jar").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// Stopped, it ends at once and says so, leaving what it had not reached.
    #[test]
    fn a_stopped_removal_leaves_the_rest() {
        let dir = ::std::env::temp_dir().join("duscape_delete_stop_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("folder")).expect("create");
        fs::write(dir.join("folder").join("kept"), b"x").expect("write");
        let tally = Tally::default();
        tally.stop();
        let error = remove_counting(
            &to_delete(dir.clone(), &["folder"], FileType::Folder),
            &tally,
        )
        .expect_err("stopped");
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(dir.join("folder").join("kept").exists());
        assert_eq!(tally.removed(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A junction is removed itself: what it points to, and everything in that, stays.
    #[cfg(windows)]
    #[test]
    fn a_junction_is_removed_not_its_target() {
        let dir = ::std::env::temp_dir().join("duscape_delete_junction_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("target")).expect("create target");
        fs::write(dir.join("target").join("kept"), b"x").expect("write");
        let made = ::std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dir.join("link"))
            .arg(dir.join("target"))
            .output()
            .is_ok_and(|output| output.status.success());
        assert!(made, "mklink /J needs no privilege");

        remove(&to_delete(dir.clone(), &["link"], FileType::File)).expect("remove the junction");
        assert!(!dir.join("link").exists(), "the junction is gone");
        assert!(
            dir.join("target").join("kept").exists(),
            "its target is untouched"
        );

        // Inside a folder being removed, the walk takes the junction and does not go in.
        fs::create_dir_all(dir.join("holder")).expect("create holder");
        let made = ::std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dir.join("holder").join("link"))
            .arg(dir.join("target"))
            .output()
            .is_ok_and(|output| output.status.success());
        assert!(made, "mklink /J needs no privilege");
        remove(&to_delete(dir.clone(), &["holder"], FileType::Folder)).expect("remove holder");
        assert!(!dir.join("holder").exists());
        assert!(dir.join("target").join("kept").exists(), "not walked into");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Only a volume's root holds metadata files, and only on Windows are they added.
    #[test]
    fn ntfs_metadata_is_refused_at_a_volume_root_only() {
        let root = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" });
        let files = [
            to_delete(root.clone(), &["Windows"], FileType::Folder),
            to_delete(root.clone(), &["$MFT"], FileType::File),
        ];
        let refusal = refused(&files);
        assert_eq!(refusal.is_some(), cfg!(windows));
        assert!(refusal.is_none_or(|why| why.ends_with(": $MFT")));
        let below = to_delete(root.join("Users"), &["$MFT"], FileType::File);
        assert_eq!(refused(&[below]), None, "not at a volume's root");
    }

    /// The snapshots' folder is no path on disk: what is in it is refused, before a viewer asks,
    /// and by `remove` itself. A real folder of the name is not.
    #[test]
    fn what_is_in_a_local_snapshot_is_refused_unless_the_folder_is_real() {
        let dir = ::std::env::temp_dir().join("duscape_delete_snapshot_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create");
        let snapshot = crate::snapshots::FOLDER;
        let inside = to_delete(
            dir.clone(),
            &[snapshot, "a snapshot", "old.mov"],
            FileType::File,
        );
        let why = refused(&[
            to_delete(dir.clone(), &["kept"], FileType::File),
            inside.clone(),
        ])
        .expect("refused");
        assert!(why.starts_with("old.mov is in a local snapshot"), "{why}");
        assert_eq!(
            remove(&inside).map_err(|error| error.kind()),
            Err(io::ErrorKind::PermissionDenied)
        );

        fs::create_dir_all(dir.join(snapshot)).expect("a real folder of the name");
        let real = to_delete(dir.clone(), &[snapshot], FileType::Folder);
        assert_eq!(refused(::std::slice::from_ref(&real)), None);
        remove(&real).expect("removed");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn locked_directories_cannot_be_replaced_during_traversal() {
        let root = std::env::temp_dir().join(format!("duscape-delete-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("child")).unwrap();
        let held = super::platform::lock_directory(&root.join("child")).unwrap();
        assert!(fs::rename(root.join("child"), root.join("moved")).is_err());
        drop(held);
        fs::rename(root.join("child"), root.join("moved")).unwrap();
        if std::os::windows::fs::symlink_dir(root.join("moved"), root.join("child")).is_ok() {
            assert!(super::platform::lock_directory(&root.join("child")).is_err());
        } // Symlink creation needs Developer Mode or elevation; the locking assertion ran above.
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "creates and deletes 20,000 files twice on the local disk"]
    fn deletion_speed_on_disk() {
        let root =
            std::env::temp_dir().join(format!("duscape-delete-speed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for implementation in ["standard", "counting"] {
            for folder in 0..20 {
                let dir = root.join(implementation).join(folder.to_string());
                fs::create_dir_all(&dir).unwrap();
                for file in 0..1000 {
                    fs::write(dir.join(file.to_string()), b"x").unwrap();
                }
            }
            let now = std::time::Instant::now();
            if implementation == "standard" {
                fs::remove_dir_all(root.join(implementation)).unwrap();
            } else {
                let tally = Tally::default();
                remove_counting(
                    &to_delete(root.clone(), &[implementation], FileType::Folder),
                    &tally,
                )
                .unwrap();
                assert_eq!(tally.removed(), 20_021);
            }
            eprintln!("{implementation}: {:?}", now.elapsed());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
