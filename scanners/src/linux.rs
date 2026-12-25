//! Native Linux directory walk: `getdents64` for names, `statx` for sizes.
//!
//! Replaces the `dua-core` walk on Linux. The reason is not the syscalls — measured, no portable
//! change to *what* is asked per entry makes it cheaper (see `docs/scan-performance.md`) — but the
//! thread model. `dua-core`'s walk peaks at six workers on a 32-core machine and is three times
//! slower by sixteen, while sixteen independent walker processes over the same tree scale
//! linearly. The kernel is not the limit, so a walker that keeps its workers busy is worth having.
//!
//! The shape is deliberately plain: one shared queue of directories behind one mutex, N workers,
//! results to the consumer over a bounded channel. A directory is read by exactly one worker and
//! leaves as exactly one [`DirEntries`], so the tree builder resolves each parent once. Within a
//! directory the names are listed first and the stats made after, in inode order, and a directory
//! of thousands has its stats shared over helper threads: both for the cold cache, where a stat
//! of an inode not in core is a disk read (see `docs/scan-performance.md`, "Cold cache").

use ::std::collections::HashMap;
use ::std::ffi::OsStr;
use ::std::mem::MaybeUninit;
use ::std::os::fd::{AsFd, BorrowedFd};
use ::std::os::unix::ffi::OsStrExt;
use ::std::path::{Path, PathBuf};
use ::std::sync::atomic::Ordering;
use ::std::sync::{Arc, Mutex};

use ::rustix::fs::{AtFlags, FileType, Mode, OFlags, RawDir, StatxFlags, openat};

use super::{DirEntries, EntryMeta, ScanOptions};
use crate::focus::Focus;
use crate::queue::{BatchWalk, Outbox, Place};

pub(crate) mod btrfs;
mod crossing;
mod dirblocks;
mod environment;
pub(crate) mod filesystem;
pub(crate) mod mounts;
mod reflink;
pub(crate) mod stat;

pub use crossing::walk_would_enter;
use crossing::{is_directory, loops_back, same_filesystem};
pub use environment::environment;
pub(crate) use mounts::mount_of;
pub(crate) use stat::statx;
use stat::{NO_STATX, device_of};

/// One directory waiting to be read.
pub(crate) struct Job {
    path: Arc<Path>,
    /// Depth below the scan root, which is depth 0.
    depth: usize,
    on: Mounted,
}

/// What a directory's mount says of everything under it, decided once where the walk entered it
/// and handed down from folder to folder.
#[derive(Clone)]
struct Mounted {
    /// The filesystem this directory lives on. An entry inside it reporting a different device is
    /// a mount point, which is the only place the walk has to decide whether to cross.
    device: u64,
    /// Whether *this* filesystem can share extents between files. Not a property of the scan
    /// root: on btrfs every subvolume and snapshot is its own `st_dev`, and they are precisely
    /// where the sharing is.
    reflinks: bool,
    btrfs: bool,
    skip_single_links: bool,
    /// What this filesystem's physical extent offsets are offsets *into*, for telling apart the
    /// same offset on two filesystems. The device, except on btrfs: there every subvolume and
    /// snapshot has a device of its own over one shared address space, and a snapshot's files
    /// are the live ones' extents under another `st_dev`.
    extent_space: u64,
    /// Whether this filesystem will say what a file's extents occupy after compression: btrfs,
    /// to a caller with `CAP_SYS_ADMIN`. See [`btrfs::extents`].
    compressed_sizes: filesystem::Compressed,
    /// The block device under this filesystem, open for reading, where the caller may (root):
    /// the directories' blocks are read ahead through it. See [`dirblocks`].
    dirblocks: Option<Arc<dirblocks::Device>>,
    /// The folders of this mount an earlier one shows already, to be left empty
    /// ([`mounts::shown_already`]); `None` for nearly every mount.
    shown_already: Option<Arc<HashMap<PathBuf, PathBuf>>>,
}

impl Mounted {
    /// On `device`, a filesystem of `kind`.
    fn on(device: u64, kind: &filesystem::Kind, shared: &Shared) -> Self {
        Self {
            device,
            reflinks: kind.reflinks,
            btrfs: kind.btrfs,
            skip_single_links: false,
            extent_space: kind.extent_space.unwrap_or(device),
            compressed_sizes: kind.compressed_sizes,
            dirblocks: kind.ext.then(|| shared.device_for(device)).flatten(),
            shown_already: None,
        }
    }
}

impl Place for Job {
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Job {
    /// This directory again, skipping probes of singly linked files. See
    /// [`libduscape::nas::snapshots_left_out_among`]. Its children inherit it.
    fn unprobed(&self) -> Self {
        Self {
            path: Arc::clone(&self.path),
            depth: self.depth,
            on: Mounted {
                skip_single_links: true,
                ..self.on.clone()
            },
        }
    }
}

/// What a directory notes when its files are not probed for shared extents.
const NOT_PROBED: &str = "shared extents not probed for singly linked files under this folder: its snapshots are left \
    out, and every extent is shared with them (--snapshots walks and probes them); a reflink \
    inside it is counted once each";

struct Shared {
    /// The scan root, for deciding whether a bind mount's source is inside the scan.
    root: Arc<Path>,
    /// How many workers the walk was given: the most helpers one directory's stats are shared
    /// over, so that a huge directory does not fan out past what the machine was asked to give.
    threads: usize,
    /// The mount table, read the first time the walk meets a mount root, which most walks of a
    /// home directory never do.
    mounts: ::std::sync::OnceLock<Vec<mounts::Mount>>,
    /// What the scan root's extents index: on btrfs its filesystem's UUID, shared by every
    /// subvolume of it; the root's device elsewhere. For `-x`: see [`same_filesystem`].
    root_space: u64,
    /// Each mount point in the table and the id of what shows there, built from it the first
    /// time a kernel that cannot say (before 5.8) leaves the walk to ask; see [`Shared::mounted_at`].
    points: ::std::sync::OnceLock<HashMap<PathBuf, u64>>,
    /// The block devices opened for [`dirblocks`], by `st_dev`; `None` where one could not be.
    devices: Mutex<HashMap<u64, Option<Arc<dirblocks::Device>>>>,
    /// A snapshot folder left out beside an ancestor of the scan root, if there is one: the
    /// root is under a share with snapshots, and nothing in the scan is probed for shared
    /// extents ([`libduscape::nas::snapshots_left_out_above`]).
    unprobed_above: Option<PathBuf>,
}

impl Shared {
    /// The mount table, read once per walk, the first time it is needed.
    fn mount_table(&self) -> &[mounts::Mount] {
        self.mounts
            .get_or_init(|| mounts::read().unwrap_or_default())
    }

    /// The mount shown at `path`, by id, if `path` is a mount point: what `statx` says itself
    /// from Linux 5.8 (`STATX_ATTR_MOUNT_ROOT`, `stx_mnt_id`), found in the mount table before
    /// then. The last mount at a point is the one that shows there.
    fn mounted_at(&self, path: &Path) -> Option<u64> {
        self.points
            .get_or_init(|| mounts::points(self.mount_table()))
            .get(path)
            .copied()
    }

    /// [`mounts::shown_already`] of the mount `id` at `at`, `None` when there is nothing.
    fn shown_already(&self, id: u64, at: &Path) -> Option<Arc<HashMap<PathBuf, PathBuf>>> {
        let shown = mounts::shown_already(self.mount_table(), id, at, &self.root);
        (!shown.is_empty()).then(|| Arc::new(shown))
    }

    /// The block device under `device`, opened the first time it is asked for.
    fn device_for(&self, device: u64) -> Option<Arc<dirblocks::Device>> {
        self.devices
            .lock()
            .expect("device table poisoned")
            .entry(device)
            .or_insert_with(|| dirblocks::Device::open(device).map(Arc::new))
            .clone()
    }
}

/// Attributes worth asking `statx` for. Asking for less does not make XFS or ext4 do less, but
/// asking for more would oblige some filesystems to, so the set is the model's needs exactly.
const WANTED: StatxFlags = StatxFlags::TYPE
    .union(StatxFlags::MODE)
    .union(StatxFlags::INO)
    .union(StatxFlags::NLINK)
    .union(StatxFlags::SIZE)
    .union(StatxFlags::BLOCKS)
    // Free with the rest, and only looked at on a mount root: see `mounts`.
    .union(StatxFlags::MNT_ID);

/// What one entry came to.
struct Inspected {
    meta: EntryMeta,
    descent: Descent,
    later: bool,
}

/// Whether the walk goes into a directory.
enum Descent {
    Into(Job),
    /// Not: a bind mount's duplicate, a snapshot left out, a pseudo or network filesystem, or
    /// `-x`'s boundary.
    LeaveOut,
    /// Not: a mount of this ancestor of its own inside itself.
    Loop(PathBuf),
}

/// Whether the walk goes down into the directory `name` of `job`, and the job that walks it:
/// the one decision the walk makes at a mount point.
fn descend_into(
    dir: BorrowedFd<'_>,
    name: &::std::ffi::CStr,
    job: &Job,
    options: &ScanOptions,
    scan_device: u64,
    shared: &Shared,
    stat: &::rustix::fs::Statx,
) -> Descent {
    let device = device_of(stat);
    let inode = stat.stx_ino;
    let path = job.path.join(OsStr::from_bytes(name.to_bytes()));
    if let Some(there) = job
        .on
        .shown_already
        .as_ref()
        .and_then(|shown| shown.get(&path))
        && is_directory(there, device, inode)
    {
        return Descent::LeaveOut;
    }
    // Everything below a mount point is on one filesystem, already judged, so what follows
    // costs a `statfs` a mount rather than one a directory.
    let (mount_root, mount_id) = mount_of(stat, || shared.mounted_at(&path));
    let crossing = device != job.on.device;
    let mut on = job.on.clone();
    if crossing {
        let kind = filesystem::classify_with(&path, shared.mount_table());
        let stays = !options.one_file_system
            || same_filesystem(device, &kind, scan_device, shared.root_space);
        let snapshot = btrfs::snapshot_left_out(options.snapshots, kind.btrfs, inode, || {
            btrfs::subvolume::is_read_only(dir, name)
        });
        if !stays || kind.pseudo || kind.network || snapshot {
            return Descent::LeaveOut;
        }
        on = Mounted {
            shown_already: on.shown_already,
            ..Mounted::on(device, &kind, shared)
        };
    }
    if mount_root {
        let table = shared.mount_table();
        // A mount root showing a directory the walk reaches anyway — a bind mount of a folder
        // inside the scan, or a second mount of a filesystem already in it — is left empty:
        // same `st_dev`, often, so nothing below would notice the files were seen already.
        if mounts::reached_elsewhere(table, mount_id, &path, &shared.root, |there| {
            is_directory(there, device, inode)
        }) {
            return Descent::LeaveOut;
        }
        on.shown_already = shared.shown_already(mount_id, &path);
    }
    // A mount of a directory inside itself, or of one above the scan: walked, it would hold
    // itself again, and again. Only a mount can do this — Linux has no directory hard links —
    // so the ancestors are asked only at a mount root or a crossing, which is rare.
    if (mount_root || crossing)
        && let Some(ancestor) = loops_back(&path, device, inode)
    {
        return Descent::Loop(ancestor);
    }
    Descent::Into(Job {
        path: Arc::from(path.as_path()),
        depth: job.depth + 1,
        on,
    })
}

/// One entry of a listing: `statx` and everything decided from it.
fn inspect(
    dir: BorrowedFd<'_>,
    name: &::std::ffi::CStr,
    job: &Job,
    options: &ScanOptions,
    scan_device: u64,
    shared: &Shared,
    descend: bool,
) -> Result<Inspected, ::rustix::io::Errno> {
    // NO_AUTOMOUNT matters as much as SYMLINK_NOFOLLOW here. `stat`, `lstat` and `fstatat` all
    // behave as though it were set; bare `statx` does not, and the man page names this exact
    // case: "can be used in tools that scan directories to prevent mass-automounting of a
    // directory of automount points". Without it, merely *looking at* an autofs placeholder
    // mounts it, so a directory of NFS home maps would be mounted wholesale and one dead
    // server would hang the scan. This fires before the descent decision, so the care taken
    // over autofs in `filesystem` would not have covered it.
    let stat = statx(
        dir,
        name,
        AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT,
        WANTED,
    )?;

    let kind = FileType::from_raw_mode(u32::from(stat.stx_mode));
    let is_dir = kind == FileType::Directory;
    let allocated = stat.stx_blocks.saturating_mul(512);
    // `stx_blocks` on btrfs is the size before compression. Where the extents can be read,
    // what they occupy is the size on disk. A single block cannot be made smaller, so a file
    // of one block (or an inline one) is not asked about.
    let compressed = match job.on.compressed_sizes {
        filesystem::Compressed::Never => false,
        filesystem::Compressed::Marked => stat
            .stx_attributes
            .contains(::rustix::fs::StatxAttributes::COMPRESSED),
        filesystem::Compressed::Maybe => true,
    };
    let on_disk = if compressed && kind == FileType::RegularFile && allocated > 4096 {
        btrfs::extents::on_disk(dir, stat.stx_ino).unwrap_or(allocated)
    } else {
        allocated
    };

    let device = device_of(&stat);
    // Only where the filesystem this directory sits on was found to support sharing at all —
    // not merely where it is the scan root's. Probing means *opening* the file, so an NFS, SMB
    // or FUSE mount reached part-way through a scan must not be probed: those are excluded by
    // magic number rather than by device, which also lets btrfs subvolumes and a second XFS
    // volume be probed, and they are exactly where the sharing lives.
    // Even under a snapshot exclusion a hard link may have a second
    // name outside it. Ask about both so a third, cloned file is reconciled
    // whichever name was charged first.
    let may_share = job.on.reflinks
        && (!job.on.skip_single_links || stat.stx_nlink > 1)
        && device == job.on.device
        && kind == FileType::RegularFile;
    // An inode charge cannot later be reconciled with an extent charge for its
    // clone. Probe multiply linked candidates before choosing the ledger key.
    let small = may_share
        && (super::refine::REFINE_ABOVE_BYTES..reflink::PROBE_ABOVE_BYTES).contains(&allocated)
        // The inline-data shortcut is specific to btrfs. On XFS even a
        // one-byte file can have a whole shared block.
        && (!job.on.btrfs || stat.stx_size > 2048);
    let shared_extent = if (may_share && allocated >= reflink::PROBE_ABOVE_BYTES)
        || (small && stat.stx_nlink > 1)
    {
        reflink::shared_identity(dir, name, job.on.extent_space, None).unwrap_or(0)
    } else {
        0
    };
    let later = small && stat.stx_nlink == 1;

    let descent = if is_dir && descend {
        descend_into(dir, name, job, options, scan_device, shared, &stat)
    } else {
        Descent::LeaveOut
    };

    Ok(Inspected {
        meta: EntryMeta {
            size: on_disk,
            apparent: stat.stx_size,
            inode: stat.stx_ino,
            links: u64::from(stat.stx_nlink),
            is_dir,
            shared_extent,
        },
        descent,
        later,
    })
}

/// A listed name, before it is looked at: where it sits in the arena, and its inode.
#[derive(Clone, Copy)]
struct Listed {
    ino: u64,
    offset: u32,
    len: u32,
}

/// What a worker keeps from one directory to the next.
#[derive(Default)]
struct Kept {
    prefetch: dirblocks::Prefetcher,
    /// The listing's two buffers. Grown afresh for every directory, a name at a time from
    /// nothing, they had every worker in glibc's `realloc` for chunks last freed by another
    /// thread, and so in that thread's arena behind its lock: 0.4 s for a walk of 0.07, once
    /// something unrelated (`docs/scan-performance.md`, "The listing's buffers") had put
    /// chunks of that size in the way.
    names: Vec<u8>,
    listed: Vec<Listed>,
}

/// A directory with at least this many entries has its `statx` calls shared out over helper
/// threads, `STAT_CHUNK` each, rather than made one after another by the worker that listed it.
///
/// On a cold cache every `statx` of an inode not yet in core is a disk read the worker sits
/// through, and one directory of 43,000 entries took 0.40s alone while the rest of the walk's
/// workers had nothing left to do; shared out it took 0.15s. Warm, the calls are a few
/// microseconds each and the threads are not worth spawning below a few thousand of them.
const STAT_SHARED_ABOVE: usize = 2048;
const STAT_CHUNK: usize = 1024;
/// Bytes of names a worker keeps room for between directories.
const NAMES_KEPT: usize = 256 * 1024;

/// Read one directory, returning its entries and the subdirectories to descend into.
fn read_directory(
    job: &Job,
    options: &ScanOptions,
    scan_device: u64,
    shared: &Shared,
    kept: &mut Kept,
) -> (DirEntries, Vec<Job>) {
    let mut directory = DirEntries::new(Arc::clone(&job.path));
    directory.extent_space = job.on.extent_space;
    directory.inode_space = Some(job.on.device);
    let mut children = Vec::new();

    let dir = match openat(
        rustix::fs::CWD,
        job.path.as_os_str(),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(dir) => dir,
        Err(error) => {
            directory.fail("open", None, ::std::io::Error::from(error));
            return (directory, children);
        }
    };

    // Before this directory's blocks are read: ask where they are, and read the run they are in
    // through the device, so that the next directories' blocks are in core when they are opened.
    if let Some(device) = &job.on.dirblocks
        && let Some(at) = reflink::first_extent(dir.as_fd())
    {
        kept.prefetch.ahead(device, at);
    }

    let descend = options.max_depth.is_none_or(|max| job.depth + 1 < max);
    list(dir.as_fd(), &mut directory, kept);
    let Kept { names, listed, .. } = &*kept;
    // Every entry is one of these and its name without its NUL: room for them all at once.
    directory.reserve(listed.len(), names.len() - listed.len());

    let name_of = |l: &Listed| -> &::std::ffi::CStr {
        let start = l.offset as usize;
        ::std::ffi::CStr::from_bytes_with_nul(&names[start..start + l.len as usize])
            .expect("stored with its NUL")
    };

    // A share whose snapshots are listed here and left out: only its hard-linked files and its
    // subfolders' hard-linked files are probed for shared extents — every extent is shared with the snapshots,
    // which are not counted, and on a NAS's kernel the probe is most of the walk. Decided
    // from the names before any file is looked at, so the share's own files are spared too.
    let unprobed_job;
    let job = if job.on.reflinks
        && !job.on.skip_single_links
        && !options.snapshots
        && let Some(known) = listed.iter().find_map(|entry| {
            let name = name_of(entry);
            let known = libduscape::nas::left_out(OsStr::from_bytes(name.to_bytes()), false)?;
            // Only the few matching names need a type check. Directory entries
            // can report DT_UNKNOWN, and a link must not change probing policy.
            let mode = statx(
                &dir,
                name,
                AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT,
                StatxFlags::TYPE,
            )
            .ok()?
            .stx_mode;
            (FileType::from_raw_mode(mode.into()) == FileType::Directory).then_some(known)
        }) {
        directory.note(
            "not probed",
            None,
            format!("{NOT_PROBED} ({} here)", known.name),
        );
        unprobed_job = job.unprobed();
        &unprobed_job
    } else {
        if job.depth == 0
            && let Some(above) = &shared.unprobed_above
        {
            directory.note(
                "not probed",
                None,
                format!("{NOT_PROBED} ({} above)", above.display()),
            );
        }
        job
    };
    let look = |l: &Listed| {
        inspect(
            dir.as_fd(),
            name_of(l),
            job,
            options,
            scan_device,
            shared,
            descend,
        )
    };
    let mut keep = |directory: &mut DirEntries, l: &Listed, found| {
        let name = OsStr::from_bytes(name_of(l).to_bytes());
        keep(directory, &mut children, name, found, options.snapshots);
    };

    let helpers = (listed.len() / STAT_CHUNK).min(shared.threads);
    if listed.len() >= STAT_SHARED_ABOVE && helpers > 1 {
        for (l, found) in listed.iter().zip(inspect_shared(listed, helpers, look)) {
            keep(&mut directory, l, found);
        }
    } else {
        for l in listed {
            keep(&mut directory, l, look(l));
        }
    }

    directory.shrink();
    (directory, children)
}

/// The whole listing of `dir`, before any entry is looked at, in inode order. ext4 and XFS
/// hand back a directory in name-hash order, which is uncorrelated with where the inodes sit
/// on disk; sorted by `d_ino` — which `getdents64` returns for free — the inode table is read
/// forwards, so the kernel's inode readahead (32 blocks on ext4) is used rather than wasted.
/// Warm it changes nothing; cold it was 8% of a scan of 375k entries on an SSD, and a spinning
/// disk has far more to gain from a seek order than that. The names are copied into one arena
/// with their NULs, since `RawDir` reuses its buffer; a listing error is counted in
/// `directory` and ends the listing.
fn list(dir: BorrowedFd<'_>, directory: &mut DirEntries, kept: &mut Kept) {
    let mut buffer = [MaybeUninit::<u8>::uninit(); 64 * 1024];
    let mut reader = RawDir::new(dir, &mut buffer);
    let Kept { names, listed, .. } = kept;
    names.clear();
    listed.clear();
    // One directory of a million entries is not to cost every worker its room for good.
    names.shrink_to(NAMES_KEPT);
    listed.shrink_to(NAMES_KEPT / 16);
    while let Some(entry) = reader.next() {
        let entry = match entry {
            Ok(entry) => entry,
            // A signal arriving mid-call is the one readdir error that is not about the directory.
            // It matters here: the TUI resizes on `SIGWINCH` while a scan is running, and treating
            // that as a dead directory would silently drop the rest of it and its whole subtree.
            Err(::rustix::io::Errno::INTR) => continue,
            Err(error) => {
                // Otherwise stop reading this directory rather than asking again. A `getdents64`
                // error is a property of the descriptor, not of one entry, so it is still there on
                // the next call: `/proc/<pid>/net` for a process that has since died returns
                // `EINVAL` every time, and retrying it is an infinite loop. `std`'s `ReadDir` ends
                // on the first error too.
                directory.fail("list", None, ::std::io::Error::from(error));
                break;
            }
        };
        let name = entry.file_name();
        if name == c"." || name == c".." {
            continue;
        }
        let bytes = name.to_bytes_with_nul();
        listed.push(Listed {
            ino: entry.ino(),
            offset: u32::try_from(names.len()).expect("a directory's names fit in 4 GiB"),
            len: u32::try_from(bytes.len()).expect("a name fits in 4 GiB"),
        });
        names.extend_from_slice(bytes);
    }
    listed.sort_unstable_by_key(|l| l.ino);
}

/// What `inspect` found of the entry `name`, put into `directory`: its metadata, the job for
/// it among `children` if it is a folder the walk goes into, and a note of why it does not.
fn keep(
    directory: &mut DirEntries,
    children: &mut Vec<Job>,
    name: &OsStr,
    found: Result<Inspected, ::rustix::io::Errno>,
    snapshots: bool,
) {
    let found = match found {
        Ok(found) => found,
        Err(error) => {
            // A file that vanished between the readdir and the stat, or one whose parent we
            // may list but not interrogate. Counted, not guessed at.
            directory.fail("stat", Some(name), ::std::io::Error::from(error));
            return;
        }
    };
    match found.descent {
        // A share's snapshots, seen over the network: listed, not entered.
        Descent::Into(_) if directory.leave_out(name, true, snapshots) => {}
        Descent::Into(child) => children.push(child),
        Descent::LeaveOut => {}
        Descent::Loop(ancestor) => directory.note(
            "loop",
            Some(name),
            format!(
                "a mount of {} inside itself; not walked again",
                ancestor.display()
            ),
        ),
    }
    if found.later {
        directory
            .later
            .push(u32::try_from(directory.len()).unwrap_or(u32::MAX));
    }
    directory.push(name, found.meta);
}

/// `look` at every listed entry on `helpers` threads: this worker takes the first chunk
/// itself and the helpers the rest, and the findings come back in listing order, so the packed
/// directory comes out the same as looked at one by one.
fn inspect_shared<'a, T: Send>(
    listed: &'a [Listed],
    helpers: usize,
    look: impl Fn(&'a Listed) -> T + Sync,
) -> impl Iterator<Item = T> {
    let chunk = listed.len().div_ceil(helpers);
    let found: Vec<Vec<T>> = ::std::thread::scope(|scope| {
        let mut chunks = listed.chunks(chunk);
        let first = chunks.next().unwrap_or(&[]);
        let handles: Vec<_> = chunks
            .map(|part| scope.spawn(|| part.iter().map(&look).collect::<Vec<_>>()))
            .collect();
        let mut all = vec![first.iter().map(&look).collect::<Vec<_>>()];
        all.extend(handles.into_iter().map(|handle| {
            handle
                .join()
                .unwrap_or_else(|panic| ::std::panic::resume_unwind(panic))
        }));
        all
    });
    found.into_iter().flatten()
}

pub(crate) use reflink::shared_identity;

/// Walk `root` with `threads` workers, yielding one [`DirEntries`] per directory.
pub(crate) fn walk_linux(
    root: &Path,
    threads: usize,
    options: ScanOptions,
    focus: &Focus,
) -> BatchWalk<Job> {
    let root: PathBuf = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    walk_within(&root, &root, threads, options, focus)
}

/// [`walk_linux`] of `root`, a folder of a scan of `scan_root` whose other part is read another
/// way (`crate::ext4`): what the rest of the scan reaches is left out here, as it would be had
/// one walk read it all. Both canonical.
pub(crate) fn walk_within(
    scan_root: &Path,
    root: &Path,
    threads: usize,
    options: ScanOptions,
    focus: &Focus,
) -> BatchWalk<Job> {
    if ::std::env::var_os("DUSCAPE_NO_STATX").is_some() {
        NO_STATX.store(true, Ordering::Relaxed);
    }
    let root: Arc<Path> = Arc::from(root);

    let scan_device = statx(
        rustix::fs::CWD,
        root.as_os_str(),
        AtFlags::NO_AUTOMOUNT,
        StatxFlags::BASIC_STATS,
    )
    .map_or_default(|stat| device_of(&stat));

    let threads = threads.max(1);
    let root_kind = filesystem::classify(&root);
    let unprobed_above = if root_kind.reflinks {
        libduscape::nas::snapshots_left_out_above(&root, options.snapshots)
    } else {
        None
    };
    let shared = Arc::new(Shared {
        root: Arc::from(scan_root),
        threads,
        mounts: ::std::sync::OnceLock::new(),
        root_space: root_kind.extent_space.unwrap_or(scan_device),
        points: ::std::sync::OnceLock::new(),
        devices: Mutex::new(HashMap::new()),
        unprobed_above,
    });
    let first = Job {
        path: Arc::clone(&root),
        depth: 0,
        on: Mounted {
            skip_single_links: shared.unprobed_above.is_some(),
            // Asked of a part of a scan alone: the scan's own root is shown by no mount before
            // it that is inside it.
            shown_already: (scan_root != &*root)
                .then(|| mounts::holding(shared.mount_table(), &root))
                .flatten()
                .and_then(|mount| shared.shown_already(mount.id, &mount.point)),
            ..Mounted::on(scan_device, &root_kind, &shared)
        },
    };
    BatchWalk::start(
        first,
        threads,
        || focus.watch_under(&root),
        move || {
            let shared = Arc::clone(&shared);
            let mut kept = Kept::default();
            move |job: &Job, outbox: &mut Outbox<'_>| {
                let (directory, mut children) =
                    read_directory(job, &options, scan_device, &shared, &mut kept);
                outbox.push(directory);
                // The children come in inode order and the last is read next, so they go on
                // reversed: the smallest inode is read next. On ext4 a directory's blocks are
                // allocated in its inode's block group, so this walks the disk forwards through
                // each subtree — the directory blocks of a 31k-directory tree fall into 6k
                // contiguous runs this way against 25k in readdir order, and a single-threaded
                // cold walk took 6.2s against 7.3s. (Serving the whole queue in inode order,
                // not just each directory's children, halves the runs again but cost 6% warm in
                // sorting; see `docs/scan-performance.md`, "Cold cache".)
                children.reverse();
                children
            }
        },
    )
}
