//! Walk through open directories, never through queued paths: another process can rename a
//! child and put a symlink in its place between discovery and deletion.
//!
//! And never across a mount. What is mounted inside a folder — a disk, a share, another folder
//! bound there — is not the folder's, and until 2026-12-23 its files were deleted with it: on
//! Linux `unlinkat` answers `EISDIR` for a mount point as for any directory, so the walk went
//! down. Two checks keep it out:
//! - [`refuse_mounts`], before anything is removed, by the mount table: a folder with a mount in
//!   it, or that is one, is refused whole, its other entries untouched.
//! - [`open_directory`], for each directory as it is opened: what was mounted since, or is not in
//!   the table, is not entered.
//!
//! By mount and not by `st_dev`, which a folder bound inside another on the same filesystem
//! shares with it, and which differs on a btrfs subvolume that is no mount and is deleted with
//! its folder.
use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::path::{Path, PathBuf};

use rustix::fd::{AsFd, BorrowedFd, OwnedFd};
use rustix::fs::{self, AtFlags, Dir, Mode, OFlags};
use rustix::io::Errno;

use super::{FileToDelete, Tally, changed, check_identity};

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[cfg(target_os = "linux")]
const ANCESTOR: OFlags = DIRECTORY.difference(OFlags::RDONLY).union(OFlags::PATH);
#[cfg(not(target_os = "linux"))]
const ANCESTOR: OFlags = DIRECTORY;

/// A directory being emptied. One descriptor, the listing's own, which entries are removed
/// through too: with a second beside it a tree half as deep ran out of them (macOS allows a
/// process 256 unless told otherwise).
struct Frame {
    entries: Dir,
    name: CString,
}

fn open(parent: BorrowedFd<'_>, name: &CStr) -> rustix::io::Result<Frame> {
    Ok(Frame {
        entries: Dir::new(open_directory(parent, name)?)?,
        name: name.to_owned(),
    })
}

/// The directory `name` in `parent`, on the mount `parent` is on: `EXDEV` where another is
/// mounted there.
fn open_directory(parent: BorrowedFd<'_>, name: &CStr) -> rustix::io::Result<OwnedFd> {
    // The kernel's own refusal, from Linux 5.6. An older one says ENOSYS, and a container's
    // seccomp filter that does not know the call EPERM, which opening a directory to read it
    // never does.
    #[cfg(target_os = "linux")]
    match fs::openat2(
        parent,
        name,
        DIRECTORY,
        Mode::empty(),
        fs::ResolveFlags::NO_XDEV,
    ) {
        Err(Errno::NOSYS | Errno::PERM) => {}
        answer => return answer,
    }
    open_and_compare(parent, name)
}

/// [`open_directory`] without `openat2`: opened, and then compared with `parent`. The descriptor
/// compared is the one the walk goes on with, so nothing can be mounted in between.
fn open_and_compare(parent: BorrowedFd<'_>, name: &CStr) -> rustix::io::Result<OwnedFd> {
    let child = fs::openat(parent, name, DIRECTORY, Mode::empty())?;
    if mount_of(child.as_fd())? == mount_of(parent)? {
        Ok(child)
    } else {
        Err(Errno::XDEV)
    }
}

/// The mount `fd` was opened on: the `mnt_id` the kernel gives for a descriptor since Linux 3.15,
/// `mountinfo`'s own ids. `statx` gives them from 5.8 alone, when `openat2` is there already.
/// An error where it is not said (no `/proc`), and then nothing is deleted.
#[cfg(target_os = "linux")]
fn mount_of(fd: BorrowedFd<'_>) -> rustix::io::Result<u64> {
    use std::os::fd::AsRawFd;
    std::fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd()))
        .ok()
        .and_then(|info| {
            let id = info.lines().find_map(|line| line.strip_prefix("mnt_id:"))?;
            id.trim().parse().ok()
        })
        .ok_or(Errno::OPNOTSUPP)
}

/// The filesystem `fd` is on. Elsewhere than on Linux every mount has a device of its own.
#[cfg(not(target_os = "linux"))]
fn mount_of(fd: BorrowedFd<'_>) -> rustix::io::Result<fs::Dev> {
    fs::fstat(fd).map(|stat| stat.st_dev)
}

/// An error naming the mount at `at`, which keeps a folder from being deleted.
fn mounted_at(at: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::CrossesDevices,
        format!(
            "a filesystem is mounted at {}: unmount it first, or what is on it would be deleted too",
            at.display()
        ),
    )
}

/// An error if one of `points` is `root` or inside it. `root` is canonical, as they are.
fn refuse_mounts(root: &Path, points: &[PathBuf]) -> io::Result<()> {
    let root = without_firmlink(root);
    points
        .iter()
        .find(|point| without_firmlink(point).starts_with(&root))
        .map_or(Ok(()), |point| Err(mounted_at(point)))
}

/// macOS has two paths for what is on the data volume, `/Users` and `/System/Volumes/Data/Users`,
/// and its mount table uses either: compared by the first.
fn without_firmlink(path: &Path) -> PathBuf {
    match path.strip_prefix("/System/Volumes/Data") {
        Ok(below) if cfg!(target_os = "macos") => Path::new("/").join(below),
        _ => path.to_path_buf(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    root: PathBuf,
    root_id: Location,
    parent_id: Location,
    entry: Entry,
}

impl Identity {
    #[allow(clippy::unnecessary_cast)] // Unix dev_t has different widths.
    pub(super) fn device(&self) -> u64 {
        self.entry.location.device as u64
    }

    pub(super) fn inode(&self) -> u64 {
        self.entry.location.inode
    }

    pub(super) fn length(&self) -> Option<u64> {
        self.entry.length
    }

    pub(super) fn is_folder(&self) -> bool {
        self.entry.kind == fs::FileType::Directory
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Location {
    device: fs::Dev,
    inode: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    location: Location,
    kind: fs::FileType,
    length: Option<u64>,
    generation: Option<(i64, u32)>,
}

#[allow(clippy::unnecessary_cast)] // stat field widths differ between Unix targets.
fn location(stat: &fs::Stat) -> Location {
    Location {
        device: stat.st_dev,
        inode: stat.st_ino as u64,
    }
}

#[allow(clippy::unnecessary_cast)]
fn entry(stat: &fs::Stat, dir: BorrowedFd<'_>, name: &OsStr) -> Entry {
    let kind = fs::FileType::from_raw_mode(stat.st_mode as _);
    Entry {
        location: location(stat),
        kind,
        length: (kind == fs::FileType::RegularFile).then_some(stat.st_size as u64),
        generation: generation(stat, dir, name),
    }
}

#[cfg(target_os = "linux")]
fn generation(_: &fs::Stat, dir: BorrowedFd<'_>, name: &OsStr) -> Option<(i64, u32)> {
    use fs::StatxFlags;
    let stat = fs::statx(
        dir,
        name,
        AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT,
        StatxFlags::BTIME,
    )
    .ok()?;
    (stat.stx_mask & StatxFlags::BTIME.bits() != 0)
        .then_some((stat.stx_btime.tv_sec, stat.stx_btime.tv_nsec))
}

#[cfg(target_os = "macos")]
fn generation(stat: &fs::Stat, _: BorrowedFd<'_>, _: &OsStr) -> Option<(i64, u32)> {
    let time = (stat.st_birthtime, stat.st_birthtime_nsec as u32);
    (time != (0, 0)).then_some(time)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn generation(_: &fs::Stat, _: BorrowedFd<'_>, _: &OsStr) -> Option<(i64, u32)> {
    None
}

fn open_root(path: &Path) -> rustix::io::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    match fs::openat2(
        fs::CWD,
        path,
        ANCESTOR,
        Mode::empty(),
        fs::ResolveFlags::NO_SYMLINKS,
    ) {
        Err(Errno::NOSYS | Errno::PERM) => {}
        opened => return opened,
    }
    let mut directory = fs::open("/", ANCESTOR, Mode::empty())?;
    for component in path.components().skip(1) {
        directory = fs::openat(&directory, component.as_os_str(), ANCESTOR, Mode::empty())?;
    }
    Ok(directory)
}

fn target(file: &FileToDelete) -> io::Result<(Identity, OwnedFd, &OsStr)> {
    let (name, parents) = file.path_to_file.split_last().ok_or_else(changed)?;
    let root = file.path_in_filesystem.canonicalize()?;
    let mut parent = open_root(&root)?;
    let root_id = location(&fs::fstat(&parent)?);
    for name in parents {
        parent = fs::openat(&parent, name.as_os_str(), ANCESTOR, Mode::empty())?;
    }
    let parent_id = location(&fs::fstat(&parent)?);
    let entry = entry(
        &fs::statat(&parent, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW)?,
        parent.as_fd(),
        name,
    );
    Ok((
        Identity {
            root,
            root_id,
            parent_id,
            entry,
        },
        parent,
        name,
    ))
}

pub(super) fn identity(file: &FileToDelete) -> io::Result<Identity> {
    target(file).map(|(identity, _, _)| identity)
}

pub(super) fn remove(file: &FileToDelete, tally: &Tally) -> io::Result<()> {
    let (current, parent, name) = target(file)?;
    check_identity(file, &current)?;
    if current.is_folder() {
        let path = current
            .root
            .join(file.path_to_file.iter().collect::<PathBuf>());
        if let Ok(points) = crate::os::mounts::points() {
            refuse_mounts(&path, &points)?;
        }
        // rmdir fails atomically if new contents arrived after the empty listing.
        if file.num_descendants == Some(0) {
            fs::unlinkat(&parent, name, AtFlags::REMOVEDIR)?;
            tally.add(1);
            return Ok(());
        }
        walk(&parent, &path, tally, Some(&current.entry), &mut || {})
    } else {
        if let Some(expected) = file.scanned_file.and_then(|scan| scan.archive) {
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
            let opened = fs::openat(&parent, name, flags, Mode::empty())?;
            super::check_archive(expected, &opened.into())?;
        }
        fs::unlinkat(&parent, name, AtFlags::empty())?;
        tally.add(1);
        Ok(())
    }
}

#[cfg(test)]
fn remove_tree(root: &Path, tally: &Tally) -> io::Result<()> {
    let above = root
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file = FileToDelete {
        path_in_filesystem: above.to_path_buf(),
        path_to_file: vec![root.file_name().unwrap_or_default().to_os_string()],
        inside_archive: false,
        inside_snapshot: false,
        scanned_file: None,
        scanned_inode: 0,
        scanned_device: 0,
        identity: None,
        file_type: crate::tiles::FileType::Folder,
        num_descendants: None,
        size: 0,
        sizes: crate::model::Sizes::ZERO,
    };
    remove(&file, tally)
}

/// Remove the folder at `root`, which is in `parent`, and everything in it.
fn walk(
    parent: &OwnedFd,
    root: &Path,
    tally: &Tally,
    expected: Option<&Entry>,
    before_open: &mut impl FnMut(),
) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let name = CString::new(root.file_name().unwrap_or_default().as_bytes())?;
    let first = open(parent.as_fd(), &name).map_err(|error| explained(error, root, &[]))?;
    if let Some(expected) = expected
        && entry(
            &fs::fstat(first.entries.fd()?)?,
            first.entries.fd()?,
            OsStr::new("."),
        ) != *expected
    {
        return Err(changed());
    }
    let mut stack = vec![first];
    while let Some(frame) = stack.last_mut() {
        if tally.stopped() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        if let Some(entry) = frame.entries.next() {
            let entry = entry?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            let folder = frame.entries.fd()?;
            // unlinkat never follows a symlink. Try it first, avoiding a separate stat and
            // its race; only a directory requires opening and descending.
            match fs::unlinkat(folder, name, AtFlags::empty()) {
                Ok(()) => tally.add(1),
                Err(refused @ (Errno::ISDIR | Errno::PERM)) => {
                    before_open();
                    match open(folder, name) {
                        Ok(child) => stack.push(child),
                        // Not a directory after all (macOS says EPERM for one): a file that
                        // may not be deleted, immutable or another's in a sticky folder. That
                        // is what to say, not that it is no directory.
                        Err(Errno::NOTDIR | Errno::LOOP) => return Err(refused.into()),
                        Err(error) => {
                            let names: Vec<_> =
                                stack[1..].iter().map(|frame| &*frame.name).collect();
                            return Err(explained(error, root, &[&names[..], &[name]].concat()));
                        }
                    }
                }
                Err(error) => return Err(error.into()),
            }
        } else {
            let done = stack.pop().expect("a frame is in hand");
            let above = match stack.last() {
                Some(frame) => frame.entries.fd()?,
                None => parent.as_fd(),
            };
            let held = fs::fstat(done.entries.fd()?)?;
            let named = fs::statat(above, done.name.as_c_str(), AtFlags::SYMLINK_NOFOLLOW)?;
            if location(&held) != location(&named) {
                return Err(changed());
            }
            fs::unlinkat(above, &done.name, AtFlags::REMOVEDIR)?;
            tally.add(1);
        }
    }
    Ok(())
}

/// `error` from opening the folder `below` `root`, naming the folder where it is a mount.
fn explained(error: Errno, root: &Path, below: &[&CStr]) -> io::Error {
    use std::os::unix::ffi::OsStrExt;
    if error != Errno::XDEV {
        return error.into();
    }
    let mut at = root.to_path_buf();
    at.extend(
        below
            .iter()
            .map(|name| std::ffi::OsStr::from_bytes(name.to_bytes())),
    );
    mounted_at(&at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("duscape-delete-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root.canonicalize().unwrap()
    }

    #[test]
    fn a_directory_replaced_by_a_symlink_is_not_followed() {
        let root = temp("race");
        std::fs::create_dir_all(root.join("selected/child")).unwrap();
        std::fs::create_dir(root.join("outside")).unwrap();
        std::fs::write(root.join("outside/keep"), b"keep").unwrap();
        let parent = fs::open(&root, DIRECTORY, Mode::empty()).unwrap();
        let result = walk(
            &parent,
            &root.join("selected"),
            &Tally::default(),
            None,
            &mut || {
                std::fs::rename(root.join("selected/child"), root.join("moved")).unwrap();
                std::os::unix::fs::symlink(root.join("outside"), root.join("selected/child"))
                    .unwrap();
            },
        );
        assert!(result.is_err());
        assert_eq!(std::fs::read(root.join("outside/keep")).unwrap(), b"keep");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_bare_relative_directory_uses_the_current_directory() {
        let root = PathBuf::from(format!(".duscape-delete-relative-{}", std::process::id()));
        std::fs::create_dir_all(root.join("child")).unwrap();
        std::fs::write(root.join("child/file"), b"x").unwrap();
        let tally = Tally::default();
        remove_tree(&root, &tally).unwrap();
        assert_eq!(tally.removed(), 3);
        assert!(!root.exists());
    }

    /// A mount in the folder, however deep, or at it, refuses the delete and is named; one
    /// beside it, above it or sharing the start of its name does not.
    #[test]
    fn a_folder_with_a_mount_in_it_is_refused() {
        let points = [
            "/",
            "/home",
            "/home/me/old/deep/disk",
            "/home/me/older",
            "/mnt",
        ]
        .map(PathBuf::from);
        for folder in ["/home/me/old", "/home/me/old/deep/disk", "/home/me"] {
            let error = refuse_mounts(Path::new(folder), &points).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::CrossesDevices);
            assert!(
                error.to_string().contains("/home/me/old/deep/disk"),
                "{error}"
            );
        }
        for folder in [
            "/home/me/ol",
            "/home/me/old/deep/disk/in",
            "/home/you",
            "/mnt/a",
        ] {
            assert!(
                refuse_mounts(Path::new(folder), &points).is_ok(),
                "{folder}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_mount_is_found_by_either_path_of_the_data_volume() {
        let data = PathBuf::from("/System/Volumes/Data/Users/me/old/disk");
        let short = PathBuf::from("/Users/me/old/disk");
        for point in [&data, &short] {
            for folder in [data.parent().unwrap(), short.parent().unwrap()] {
                assert!(refuse_mounts(folder, ::std::slice::from_ref(point)).is_err());
            }
        }
    }

    /// The check on each directory, against a mount every system has: `/proc`, or `/dev`. Only
    /// opened here, nothing is removed. Both ways of asking, a kernel without `openat2` having
    /// the second alone.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_mounted_directory_is_not_opened_and_another_is() {
        let mounted = if cfg!(target_os = "linux") {
            c"proc"
        } else {
            c"dev"
        };
        let top = fs::open("/", DIRECTORY, Mode::empty()).unwrap();
        for open in [open_directory, open_and_compare] {
            assert_eq!(open(top.as_fd(), mounted).unwrap_err(), Errno::XDEV);
        }
        let root = temp("same-mount");
        std::fs::create_dir(root.join("child")).unwrap();
        let parent = fs::open(&root, DIRECTORY, Mode::empty()).unwrap();
        for open in [open_directory, open_and_compare] {
            assert!(open(parent.as_fd(), c"child").is_ok());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The whole of it on real mounts, a tmpfs and a folder of the same filesystem bound: there
    /// before the delete, and arriving during it. Needs root, and a mount namespace of its own:
    /// `unshare --mount cargo test -p libduscape --lib -- --ignored real_mounts`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "mounts filesystems: root, in a mount namespace of its own"]
    fn nothing_is_deleted_across_real_mounts() {
        fn run(program: &str, args: &[&str]) {
            let status = std::process::Command::new(program).args(args).status();
            assert!(status.unwrap().success(), "{program} {args:?}");
        }
        for bound in [false, true] {
            let root = temp("real-mounts");
            let (folder, at) = (root.join("folder"), root.join("folder/child"));
            std::fs::create_dir_all(&at).unwrap();
            std::fs::create_dir(root.join("source")).unwrap();
            std::fs::write(folder.join("sibling"), b"x").unwrap();
            let (source, target) = (root.join("source"), at.to_str().unwrap());
            let mount = || {
                if bound {
                    run("mount", &["--bind", source.to_str().unwrap(), target]);
                } else {
                    run("mount", &["-t", "tmpfs", "tmpfs", target]);
                }
                std::fs::write(at.join("keep"), b"keep").unwrap();
            };

            mount();
            for target in [&folder, &at] {
                let error = remove_tree(target, &Tally::default()).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::CrossesDevices, "{error}");
            }
            assert!(
                folder.join("sibling").exists(),
                "refused before its siblings"
            );
            assert!(at.join("keep").exists());
            run("umount", &[target]);

            let parent = fs::open(&root, DIRECTORY, Mode::empty()).unwrap();
            let error =
                walk(&parent, &folder, &Tally::default(), None, &mut || mount()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::CrossesDevices, "{error}");
            assert!(error.to_string().contains(target), "{error}");
            assert!(at.join("keep").exists());
            run("umount", &[target]);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    /// A file the system will not let go is said to be that, not "not a directory".
    #[cfg(target_os = "macos")]
    #[test]
    fn an_immutable_file_is_refused_for_what_it_is() {
        let root = temp("immutable");
        let locked = root.join("folder/locked");
        std::fs::create_dir(root.join("folder")).unwrap();
        std::fs::write(&locked, b"x").unwrap();
        let flag = |flag| {
            let status = std::process::Command::new("chflags")
                .arg(flag)
                .arg(&locked)
                .status();
            assert!(status.unwrap().success());
        };
        flag("uchg");
        let error = remove_tree(&root.join("folder"), &Tally::default()).unwrap_err();
        flag("nouchg");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }

    const DEEP: usize = 70;

    /// One descriptor a level: a tree [`DEEP`] deep is deleted with 100 to be had, which two a
    /// level overran. The limit is the process's, so a process of its own does it.
    #[test]
    fn a_deep_folder_takes_one_descriptor_a_level() {
        let (_, module) = module_path!().split_once("::").unwrap();
        let output = std::process::Command::new("sh")
            .args(["-c", "ulimit -n 100 && exec \"$0\" \"$@\""])
            .arg(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact"])
            .arg(format!("{module}::deep_folder"))
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && said.contains("1 passed"),
            "{said}"
        );
    }

    #[test]
    #[ignore = "run by a_deep_folder_takes_one_descriptor_a_level, under its limit"]
    fn deep_folder() {
        let root = temp("deep");
        let folder = root.join("folder");
        std::fs::create_dir_all(folder.join(["d"; DEEP - 1].join("/"))).unwrap();
        let tally = Tally::default();
        remove_tree(&folder, &tally).unwrap();
        assert_eq!(tally.removed(), DEEP as u64);
        std::fs::remove_dir_all(root).unwrap();
    }
}
