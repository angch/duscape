//! ext4 read from the device: the walk's answers taken from the inode tables and directory
//! blocks in large ordered reads, instead of asked of the kernel one entry at a time. Root, or
//! the `disk` group, since it opens the block device.
//!
//! `docs/scan-roadmap.md` steps 1 and 2. The survey (step 1) reads the superblock, the group
//! descriptors and the used part of every group's inode table, and sums every live inode's
//! size: the floor. The walk (step 2) keeps the inodes it read, then goes down from the scan
//! root's directory a generation at a time: the frontier's directory blocks are gathered, sorted
//! by where they are on the device and read in a few large sweeps, parsed for names
//! (`ext4_dir_entry_2`, which htree leaves use as well; index blocks and checksum tails carry
//! inode 0 and drop out), and every directory is handed on as one [`DirEntries`] exactly as the
//! kernel walk would hand it, so the tree, the ledger and the viewers see no difference. A
//! mount point inside the tree is another filesystem: it goes to the kernel walker.
//!
//! The layout, and the checks on what the disk says, are `ext4_layout`'s. What is read is the device's page cache, which
//! is the buffer cache ext4 reads its own metadata through, so it is as current as the disk:
//! delayed allocation and an uncheckpointed journal mean the last seconds of writes are not in
//! it yet. A filesystem this cannot follow — META_BG, a device that will not open — makes it
//! decline before it has said anything, and the kernel walk takes over; a directory of a shape
//! it does not read (an inline directory spilling into an xattr, a triply indirect one, an
//! encrypted one), or whose blocks are damaged or do not read, goes to the kernel walker whole,
//! like a mount point.

use ::std::ffi::OsStr;
use ::std::fs::File;
use ::std::io::{Seek, SeekFrom};
use ::std::os::unix::ffi::OsStrExt;
use ::std::os::unix::fs::{FileExt, MetadataExt};
use ::std::path::{Path, PathBuf};
use ::std::sync::Arc;
#[cfg(not(feature = "shuttle"))]
use ::std::sync::mpsc::SyncSender;
use ::std::thread::JoinHandle;
use ::std::time::{Duration, Instant};
use libduscape::model::files::hash::{FastMap, FastSet};
#[cfg(feature = "shuttle")]
use shuttle::sync::mpsc::SyncSender;

use super::{DirEntries, EntryMeta, ScanOptions};
use crate::ext4_layout::{
    Blocks, Damaged, DirInode, DirShape, Geometry, Meta, dir_entries, parse_inode,
};
use crate::focus::Focus;
use crate::queue::{Batches, ConsumerGone, Outbox};

/// One `pread` at most this long when sweeping directory blocks.
const SWEEP_READ: u64 = 8 << 20;
/// The block device the filesystem holding `path` is on: `/dev/sdb`, by the file's `st_dev`.
pub fn device_for(path: &Path) -> Result<PathBuf, String> {
    let dev = ::std::fs::metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .dev();
    #[allow(clippy::cast_possible_truncation)]
    let (major, minor) = (
        libc::major(dev as libc::dev_t),
        libc::minor(dev as libc::dev_t),
    );
    let link = ::std::fs::read_link(format!("/sys/dev/block/{major}:{minor}"))
        .map_err(|_| format!("{} is not on a block device this can name", path.display()))?;
    let name = link
        .file_name()
        .ok_or_else(|| "unnamed block device".to_string())?
        .to_string_lossy()
        .to_string();
    Ok(PathBuf::from(format!("/dev/{name}")))
}

/// An ext4 filesystem open on its device: the superblock's geometry and the group descriptors.
struct Fs {
    file: File,
    device: PathBuf,
    geometry: Geometry,
    /// Per group: the inode table's first block and how many inodes of it are in use, or
    /// `None` for a group with no inodes yet.
    tables: Vec<Option<(u64, u32)>>,
    bytes_read: u64,
}

impl Fs {
    fn open(device: &Path) -> Result<Self, String> {
        let mut file =
            File::open(device).map_err(|e| format!("cannot open {}: {e}", device.display()))?;
        let length = file
            .seek(SeekFrom::End(0))
            .map_err(|e| format!("the length of {}: {e}", device.display()))?;
        let mut sb = [0u8; Geometry::SUPERBLOCK_LEN];
        file.read_exact_at(&mut sb, Geometry::SUPERBLOCK_OFFSET)
            .map_err(|e| format!("superblock: {e}"))?;
        let geometry =
            Geometry::parse(&sb, length).map_err(|why| format!("{}: {why}", device.display()))?;
        let (at, length) = geometry.descriptors();
        let length = usize::try_from(length).map_err(|_| "too many groups".to_string())?;
        let mut descriptors = vec![0u8; length];
        file.read_exact_at(&mut descriptors, at)
            .map_err(|e| format!("group descriptors: {e}"))?;
        Ok(Self {
            file,
            device: device.to_path_buf(),
            geometry,
            tables: descriptors
                .chunks_exact(usize::from(geometry.desc_size))
                .map(|descriptor| geometry.table(descriptor))
                .collect(),
            bytes_read: (sb.len() + length) as u64,
        })
    }

    fn block_size(&self) -> u64 {
        u64::from(self.geometry.block_size)
    }

    fn read_block(&mut self, block: u64) -> Result<Vec<u8>, NotRead> {
        let mut buf = vec![0u8; self.geometry.block_size as usize];
        self.file
            .read_exact_at(&mut buf, block * self.block_size())
            .map_err(|_| NotRead)?;
        self.bytes_read += buf.len() as u64;
        Ok(buf)
    }

    /// The inode `ino` of `bytes`, which start with it.
    fn parse_inode(&self, ino: u64, bytes: &[u8]) -> Option<(Meta, Option<DirInode>)> {
        parse_inode(&self.geometry, ino, bytes.first_chunk()?)
    }
}

/// A directory this could not read from the device, damaged or on a bad sector: the kernel is
/// asked for it, and says what is wrong if it cannot either.
struct NotRead;

impl From<Damaged> for NotRead {
    fn from(_: Damaged) -> Self {
        Self
    }
}

/// Ranges of the device, `(offset, length)`, from sorted block numbers: adjacent blocks in one
/// range, and blocks within `gap` blocks of each other too — a little read for nothing is
/// cheaper than another request — up to [`SWEEP_READ`] each.
fn runs_of(blocks: &[u64], block_size: u64, gap: u64) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for &block in blocks {
        if let Some(last) = out.last_mut() {
            let end_block = (last.0 + last.1) / block_size;
            if block >= end_block
                && block - end_block <= gap
                && (block + 1) * block_size - last.0 <= SWEEP_READ
            {
                last.1 = (block + 1) * block_size - last.0;
                continue;
            }
            if block < end_block {
                continue; // a duplicate
            }
        }
        out.push((block * block_size, block_size));
    }
    out
}

/// Read every range, on `threads` threads, after telling the kernel about all of them, so that
/// the device has the whole sorted list in its queue rather than one request at a time. Each
/// range's bytes go to `each`, whose results come back in range order, with `None` for a range
/// that would not read: one bad sector is a few directories' trouble, not the scan's.
fn sweep<T: Send>(
    fs: &Fs,
    runs: &[(u64, u64)],
    threads: usize,
    each: impl Fn(u64, &[u8]) -> T + Sync,
) -> Vec<Option<T>> {
    use ::std::os::unix::io::AsRawFd;
    for &(offset, len) in runs {
        // SAFETY: an advisory call on an open descriptor with plain integer arguments.
        #[allow(clippy::cast_possible_wrap)]
        unsafe {
            libc::posix_fadvise(
                fs.file.as_raw_fd(),
                offset as libc::off_t,
                len as libc::off_t,
                libc::POSIX_FADV_WILLNEED,
            );
        }
    }
    let next = ::std::sync::atomic::AtomicUsize::new(0);
    let results: ::std::sync::Mutex<Vec<Option<T>>> =
        ::std::sync::Mutex::new((0..runs.len()).map(|_| None).collect());
    let threads = threads.clamp(1, runs.len().max(1));
    ::std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                let mut buffer = Vec::new();
                loop {
                    let i = next.fetch_add(1, ::std::sync::atomic::Ordering::Relaxed);
                    let Some(&(offset, len)) = runs.get(i) else {
                        break;
                    };
                    buffer.resize(len as usize, 0);
                    if fs.file.read_exact_at(&mut buffer, offset).is_ok() {
                        let result = each(offset, &buffer);
                        results.lock().expect("sweep")[i] = Some(result);
                    }
                }
            });
        }
    });
    results.into_inner().expect("sweep")
}

/// The inodes the walk has read so far.
#[derive(Default)]
struct Inodes {
    metas: FastMap<u64, Meta>,
    dirs: FastMap<u64, DirInode>,
}

impl Inodes {
    /// Read the inodes `wanted` names that are not here yet: their table blocks, gathered,
    /// sorted and swept. One that will not read stays missing.
    fn fetch(&mut self, fs: &mut Fs, wanted: &mut Vec<u64>, threads: usize) {
        wanted.sort_unstable();
        wanted.dedup();
        wanted.retain(|ino| *ino != 0 && !self.metas.contains_key(ino));
        if wanted.is_empty() {
            return;
        }
        let block_size = fs.block_size();
        let inode_size = u64::from(fs.geometry.inode_size);
        let per_group = u64::from(fs.geometry.inodes_per_group);
        // Each inode's byte offset on the device, if its group has a table.
        let offset_of = |ino: u64| -> Option<u64> {
            let index = ino - 1;
            let group = usize::try_from(index / per_group).ok()?;
            let (table, _used) = (*fs.tables.get(group)?)?;
            Some(table * block_size + (index % per_group) * inode_size)
        };
        let mut blocks: Vec<u64> = wanted
            .iter()
            .filter_map(|&ino| offset_of(ino).map(|o| o / block_size))
            .collect();
        blocks.sort_unstable();
        blocks.dedup();
        let runs = runs_of(&blocks, block_size, 4);
        let bytes: u64 = runs.iter().map(|r| r.1).sum();
        // Which inodes fall in each run, in order: both lists are sorted.
        let mut offsets: Vec<(u64, u64)> = wanted
            .iter()
            .filter_map(|&ino| offset_of(ino).map(|o| (o, ino)))
            .collect();
        offsets.sort_unstable();
        let mut at = 0usize;
        let mut per_run: Vec<Vec<(u64, u64)>> = Vec::with_capacity(runs.len());
        for &(start, len) in &runs {
            let mut mine = Vec::new();
            while at < offsets.len() && offsets[at].0 < start + len {
                if offsets[at].0 >= start {
                    mine.push(offsets[at]);
                }
                at += 1;
            }
            per_run.push(mine);
        }
        let fs_ref: &Fs = fs;
        let parsed = sweep(fs_ref, &runs, threads, |start, bytes| {
            let i = runs.partition_point(|r| r.0 < start);
            let mut out = Vec::with_capacity(per_run[i].len());
            for &(offset, ino) in &per_run[i] {
                let from = (offset - start) as usize;
                if let Some(bytes) = bytes.get(from..)
                    && let Some(parsed) = fs_ref.parse_inode(ino, bytes)
                {
                    out.push((ino, parsed));
                }
            }
            out
        });
        fs.bytes_read += bytes;
        for (ino, (meta, dir)) in parsed.into_iter().flatten().flatten() {
            self.metas.insert(ino, meta);
            if let Some(dir) = dir {
                self.dirs.insert(ino, dir);
            }
        }
    }
}

/// What the inode tables held (step 1's survey).
#[derive(Debug, Default)]
pub struct Survey {
    pub inodes: u64,
    pub files: u64,
    pub directories: u64,
    /// `i_blocks` summed, in bytes: what a disk-usage scan reports.
    pub bytes_on_disk: u64,
    /// `i_size` of the regular files summed: the apparent total.
    pub apparent: u64,
    pub groups: u32,
    pub groups_read: u32,
    pub bytes_read: u64,
    pub elapsed: Duration,
    pub device: PathBuf,
    pub block_size: u32,
    pub inode_size: u16,
}

/// Survey the ext4 filesystem holding `path`.
pub fn survey_for(path: &Path) -> Result<Survey, String> {
    survey(&device_for(path)?)
}

/// Read the inode tables of the ext4 filesystem on `device` and sum what they hold.
pub fn survey(device: &Path) -> Result<Survey, String> {
    let started = Instant::now();
    let mut fs = Fs::open(device)?;
    let block_size = fs.block_size();
    let inode_size = u64::from(fs.geometry.inode_size);
    // Every group's used prefix, one range each, swept.
    let mut runs: Vec<(u64, u64, u64)> = Vec::new(); // (offset, len, first inode)
    for (group, table) in fs.tables.iter().enumerate() {
        if let Some((block, used)) = table {
            runs.push((
                block * block_size,
                u64::from(*used) * inode_size,
                group as u64 * u64::from(fs.geometry.inodes_per_group) + 1,
            ));
        }
    }
    let ranges: Vec<(u64, u64)> = runs.iter().map(|r| (r.0, r.1)).collect();
    let fs_ref: &Fs = &fs;
    let sums = sweep(fs_ref, &ranges, 8, |start, bytes| {
        let first = runs[runs.partition_point(|r| r.0 < start)].2;
        let mut sum = Survey::default();
        for (i, inode) in bytes.chunks_exact(inode_size as usize).enumerate() {
            if let Some((meta, dir)) = fs_ref.parse_inode(first + i as u64, inode) {
                sum.inodes += 1;
                sum.bytes_on_disk += meta.on_disk;
                if dir.is_some() {
                    sum.directories += 1;
                } else if meta.is_file() {
                    sum.files += 1;
                    sum.apparent += meta.size;
                }
            }
        }
        sum
    });
    let mut out = Survey {
        groups: fs.tables.len() as u32,
        groups_read: runs.len() as u32,
        device: fs.device.clone(),
        block_size: fs.geometry.block_size,
        inode_size: fs.geometry.inode_size,
        ..Survey::default()
    };
    for sum in sums {
        let sum = sum.ok_or("part of an inode table would not read")?;
        out.inodes += sum.inodes;
        out.files += sum.files;
        out.directories += sum.directories;
        out.bytes_on_disk += sum.bytes_on_disk;
        out.apparent += sum.apparent;
    }
    fs.bytes_read += ranges.iter().map(|r| r.1).sum::<u64>();
    out.bytes_read = fs.bytes_read;
    out.elapsed = started.elapsed();
    Ok(out)
}

// ---- directories ----

/// The device blocks a directory's entries are in, or `None` when they are in its inode.
fn dir_blocks(fs: &mut Fs, dir: &DirInode) -> Result<Option<Vec<u64>>, NotRead> {
    let geometry = fs.geometry;
    let mut read = |block| fs.read_block(block);
    let blocks = match dir.shape(&geometry) {
        DirShape::Unread => return Err(NotRead),
        DirShape::Inline => return Ok(None),
        DirShape::Extents(count) => {
            let mut blocks = Blocks::new(&geometry, count);
            blocks.extents(&dir.block, &mut read)?;
            blocks
        }
        DirShape::Mapped(count) => {
            let mut blocks = Blocks::new(&geometry, count);
            blocks.mapped(&dir.block, &mut read)?;
            blocks
        }
    };
    Ok(Some(blocks.found))
}

/// The entries in one directory block (or the inline data), copied out of it.
fn parse_dir_entries(block: &[u8], block_size: u32) -> Result<Entries, NotRead> {
    dir_entries(block, block_size)
        .map(|entry| {
            let (ino, name) = entry?;
            Ok((ino, name.to_vec()))
        })
        .collect()
}

// ---- the walk ----

/// Whether the filesystem holding `root` can be walked from its device by this process.
/// Cheap to say no: a `statfs`, then one `open` that fails without the right.
fn device_fs(root: &Path) -> Option<Fs> {
    let stat = ::rustix::fs::statfs(root).ok()?;
    if super::linux::filesystem::magic_of(&stat) != 0xEF53 {
        return None;
    }
    let device = device_for(root).ok()?;
    Fs::open(&device).ok()
}

/// A directory's entries as parsed: `(inode, name)`.
type Entries = Vec<(u64, Vec<u8>)>;

/// Whether a scan of `root` by this process would read the device: ext4, and the device
/// opens. For the benchmark's report.
#[must_use]
pub fn would_read_device(root: &Path) -> bool {
    device_fs(root).is_some()
}

/// A directory the walk has reached but not yet read.
struct Pending {
    ino: u64,
    path: Arc<Path>,
    depth: usize,
}

/// The walk of an ext4 filesystem from its device, one [`DirEntries`] per directory.
pub struct Ext4Walk {
    /// Taken to close the channel, which the reader sees.
    batches: Option<Batches>,
    reader: Option<JoinHandle<()>>,
}

impl Iterator for Ext4Walk {
    type Item = DirEntries;
    fn next(&mut self) -> Option<DirEntries> {
        self.batches.as_mut()?.next()
    }
}

impl Drop for Ext4Walk {
    fn drop(&mut self) {
        // Let the reader see the channel close, then wait for it.
        drop(self.batches.take());
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Walk `root` from its device, if it is on ext4 and the device opens; `None` means the kernel
/// walk should be used instead, and nothing has been read that matters.
pub fn walk_ext4(root: &Path, options: ScanOptions, focus: &Focus) -> Option<Ext4Walk> {
    let root: PathBuf = root.canonicalize().ok()?;
    let mut fs = device_fs(&root)?;
    let root_ino = ::std::fs::metadata(&root).ok()?.ino();
    let mut inodes = Inodes::default();
    inodes.fetch(&mut fs, &mut vec![root_ino], 1);
    let root_dir = inodes.dirs.get(&root_ino)?;
    if matches!(root_dir.shape(&fs.geometry), DirShape::Unread) {
        return None;
    }
    let root: Arc<Path> = Arc::from(root.as_path());
    let (sender, batches) = Batches::channel();
    let focus = focus.clone();
    let reader = ::std::thread::Builder::new()
        .name("ext4_reader".to_string())
        .spawn(move || {
            // Ends early only when the consumer has gone: the viewer quit, and nothing is wrong.
            let _ = read_tree(fs, inodes, &root, root_ino, &options, &focus, &sender);
        })
        .ok()?;
    Some(Ext4Walk {
        batches: Some(batches),
        reader: Some(reader),
    })
}

/// Read the directories under `root` a generation at a time and send each as it is parsed.
fn read_tree(
    mut fs: Fs,
    mut inodes: Inodes,
    root: &Arc<Path>,
    root_ino: u64,
    options: &ScanOptions,
    focus: &Focus,
    sender: &SyncSender<Vec<DirEntries>>,
) -> Result<(), ConsumerGone> {
    // Mount points strictly inside the scan root are other filesystems: the kernel walk's.
    let mounts: Vec<PathBuf> = super::linux::mounts::read()
        .unwrap_or_default()
        .into_iter()
        .map(|m| m.point)
        .filter(|point| point.starts_with(&**root) && point.as_path() != &**root)
        .collect();
    let inode_space = root.metadata().ok().map(|meta| meta.dev());
    let threads = super::thread_count(*options).clamp(1, 16);
    // Printed under `--benchmark --bench-profile`, with the build profile.
    let trace = libduscape::model::files::profile::enabled();
    let mut generation = 0u32;

    let mut frontier = vec![Pending {
        ino: root_ino,
        path: Arc::clone(root),
        depth: 0,
    }];
    let mut outbox = Outbox::new(sender);
    // The directories read or about to be: on a damaged disk one can be its own descendant.
    let mut reached = FastSet::default();
    reached.insert(root_ino);

    while !frontier.is_empty() {
        let started = Instant::now();
        let read = read_generation(&mut fs, &inodes, &frontier, threads);
        let dirs_done = Instant::now();

        // The inodes those names point at, in one sweep.
        let mut children: Vec<u64> = read
            .entries_of
            .iter()
            .flatten()
            .flatten()
            .map(|(ino, _)| *ino)
            .collect();
        let names = children.len();
        let before = fs.bytes_read;
        inodes.fetch(&mut fs, &mut children, threads);
        if trace {
            eprintln!(
                "  ext4 generation {generation}: {} dirs, {} blocks in {} runs ({} MiB) {:.3}s; {} names, {} inodes fetched ({} MiB) {:.3}s",
                frontier.len(),
                read.blocks,
                read.runs,
                read.bytes >> 20,
                dirs_done.duration_since(started).as_secs_f64(),
                names,
                children.len(),
                (fs.bytes_read - before) >> 20,
                dirs_done.elapsed().as_secs_f64(),
            );
        }
        generation += 1;

        let emit_started = Instant::now();
        let built = build_batches(
            read.entries_of,
            &frontier,
            &inodes,
            &mounts,
            options,
            threads,
        );
        let mut next = Vec::new();
        let mut handed_over = read.handed_over;
        for (directories, more, mounted) in built {
            for mut directory in directories {
                directory.inode_space = inode_space;
                outbox.push(directory);
                outbox.flush_if_full()?;
            }
            for pending in more {
                if reached.insert(pending.ino) {
                    next.push(pending);
                } else {
                    handed_over.push(pending.path.to_path_buf());
                }
            }
            for path in mounted.into_iter().chain(handed_over.drain(..)) {
                hand_to_kernel(&path, root, options, focus, &mut outbox)?;
            }
        }
        if trace {
            eprintln!(
                "  ext4 generation {}: emitted in {:.3}s",
                generation - 1,
                emit_started.elapsed().as_secs_f64()
            );
        }
        // What the finished generation's directories held is no longer needed.
        for pending in &frontier {
            inodes.dirs.remove(&pending.ino);
        }
        frontier = next;
    }
    outbox.flush()
}

/// One generation's directory blocks, read and parsed: the entries of each directory in
/// `frontier`, by its index there.
struct Generation {
    entries_of: Vec<Option<Entries>>,
    /// The directories with none there: [`NotRead`], and handed to the kernel walker whole, like
    /// a mount point; their own entry was already given by the parent's listing.
    handed_over: Vec<PathBuf>,
    /// For the trace: the blocks wanted, the runs they were read in, and the bytes those took.
    blocks: usize,
    runs: usize,
    bytes: u64,
}

/// Where every directory of `frontier` keeps its blocks, then one sweep of the device over
/// them in `threads`, each block parsed for its directory as it lands.
fn read_generation(
    fs: &mut Fs,
    inodes: &Inodes,
    frontier: &[Pending],
    threads: usize,
) -> Generation {
    let block_size = fs.block_size();
    let in_block = fs.geometry.block_size;
    // Where this generation's directories keep their blocks: `(block, frontier index)`.
    let mut wanted: Vec<(u64, usize)> = Vec::new();
    let mut entries_of: Vec<Option<Entries>> = Vec::with_capacity(frontier.len());
    for (index, pending) in frontier.iter().enumerate() {
        let entries =
            inodes
                .dirs
                .get(&pending.ino)
                .ok_or(NotRead)
                .and_then(|dir| match dir_blocks(fs, dir)? {
                    None => parse_dir_entries(dir.inline_entries(), in_block),
                    Some(blocks) => {
                        wanted.extend(blocks.into_iter().map(|block| (block, index)));
                        Ok(Vec::new())
                    }
                });
        entries_of.push(entries.ok());
    }
    wanted.sort_unstable();
    let blocks: Vec<u64> = wanted.iter().map(|w| w.0).collect();
    let runs = runs_of(&blocks, block_size, 8);
    let bytes: u64 = runs.iter().map(|r| r.1).sum();
    // The wanted blocks inside the run at `start`, `len` long.
    let inside = |start: u64, len: u64| {
        let from = wanted.partition_point(|w| w.0 < start / block_size);
        let to = wanted.partition_point(|w| w.0 < (start + len) / block_size);
        &wanted[from..to]
    };
    let parsed = sweep(fs, &runs, threads, |start, buffer| {
        inside(start, buffer.len() as u64)
            .iter()
            .map(|&(block, index)| {
                let at = (block * block_size - start) as usize;
                let block = &buffer[at..at + block_size as usize];
                (index, parse_dir_entries(block, in_block))
            })
            .collect::<Vec<_>>()
    });
    for (&(start, len), parsed) in runs.iter().zip(parsed) {
        let Some(parsed) = parsed else {
            for &(_, index) in inside(start, len) {
                entries_of[index] = None;
            }
            continue;
        };
        for (index, entries) in parsed {
            match entries {
                Ok(entries) => {
                    if let Some(all) = &mut entries_of[index] {
                        all.extend(entries);
                    }
                }
                Err(NotRead) => entries_of[index] = None,
            }
        }
    }
    fs.bytes_read += bytes;
    let handed_over = frontier
        .iter()
        .zip(&entries_of)
        .filter(|(_, entries)| entries.is_none())
        .map(|(pending, _)| pending.path.to_path_buf())
        .collect();
    Generation {
        entries_of,
        handed_over,
        blocks: blocks.len(),
        runs: runs.len(),
        bytes,
    }
}

/// Each directory of the generation as the `DirEntries` the builders take, with the next
/// generation and the mount points met: built on `threads`, a slice of the generation each,
/// since this is where the names are copied and the entries looked up, and a generation can
/// be sixty thousand directories.
fn build_batches(
    entries_of: Vec<Option<Entries>>,
    frontier: &[Pending],
    inodes: &Inodes,
    mounts: &[PathBuf],
    options: &ScanOptions,
    threads: usize,
) -> Vec<(Vec<DirEntries>, Vec<Pending>, Vec<PathBuf>)> {
    let jobs: Vec<(usize, Entries)> = entries_of
        .into_iter()
        .enumerate()
        .filter_map(|(index, entries)| Some((index, entries?)))
        .collect();
    let per_thread = jobs.len().div_ceil(threads).max(1);
    ::std::thread::scope(|scope| {
        let handles: Vec<_> = jobs
            .chunks(per_thread)
            .map(|chunk| {
                scope.spawn(move || {
                    let mut directories = Vec::with_capacity(chunk.len());
                    let mut next = Vec::new();
                    let mut mounted = Vec::new();
                    for (index, entries) in chunk {
                        let pending = &frontier[*index];
                        let mut directory = DirEntries::with_capacity(
                            Arc::clone(&pending.path),
                            entries.len(),
                            entries.iter().map(|(_, name)| name.len()).sum(),
                        );
                        let descend = options.max_depth.is_none_or(|max| pending.depth + 1 < max);
                        for (ino, name) in entries {
                            let name = OsStr::from_bytes(name);
                            let Some(meta) = inodes.metas.get(ino).copied() else {
                                directory.fail(
                                    "stat",
                                    Some(name),
                                    "its inode is not in the table read from the device",
                                );
                                continue;
                            };
                            let is_dir = meta.is_dir();
                            directory.push(
                                name,
                                EntryMeta {
                                    size: meta.on_disk,
                                    apparent: meta.size,
                                    inode: *ino,
                                    links: u64::from(meta.links),
                                    is_dir,
                                    shared_extent: 0,
                                },
                            );
                            // A share's snapshots, seen by name: listed, not entered.
                            let left_out =
                                is_dir && directory.leave_out(name, descend, options.snapshots);
                            if is_dir && descend && !left_out {
                                let path = pending.path.join(name);
                                if mounts.iter().any(|m| m.as_path() == path.as_path()) {
                                    mounted.push(path);
                                    continue;
                                }
                                next.push(Pending {
                                    ino: *ino,
                                    path: Arc::from(path.as_path()),
                                    depth: pending.depth + 1,
                                });
                            }
                        }
                        directory.shrink();
                        directories.push(directory);
                    }
                    (directories, next, mounted)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|panic| ::std::panic::resume_unwind(panic))
            })
            .collect()
    })
}

/// Another filesystem is mounted at `path`, or it is a directory this does not read: what is
/// under it is the kernel walk's to read, if the scan would enter it at all.
fn hand_to_kernel(
    path: &Path,
    root: &Arc<Path>,
    options: &ScanOptions,
    focus: &Focus,
    outbox: &mut Outbox<'_>,
) -> Result<(), ConsumerGone> {
    if !super::linux::walk_would_enter(root, path, *options) {
        return Ok(());
    }
    let depth = path
        .strip_prefix(root.as_ref())
        .map_or(0, |p| p.components().count());
    let mut below = *options;
    below.max_depth = options.max_depth.map(|max| max.saturating_sub(depth));
    for sub in super::linux::walk_within(root, path, super::thread_count(*options), below, focus) {
        outbox.push(sub);
        outbox.flush_if_full()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As root on ext4, the device walk and the kernel walk must agree on a tree, entry for
    /// entry. Elsewhere this passes without looking.
    #[test]
    fn device_walk_agrees_with_kernel_walk() {
        type Seen = Vec<(PathBuf, Vec<(String, u64, u64, bool)>)>;
        let dir = std::env::temp_dir().join("duscape_ext4_device_walk");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/b/c")).expect("mkdir");
        std::fs::write(dir.join("a/one"), vec![1u8; 10_000]).expect("write");
        std::fs::write(dir.join("a/b/two"), vec![2u8; 70_000]).expect("write");
        std::fs::write(dir.join("a/b/c/three"), b"3").expect("write");
        std::fs::hard_link(dir.join("a/one"), dir.join("a/b/c/one-again")).expect("link");
        // On disk before the device is read: what the kernel has not written yet is not there.
        for name in ["a/one", "a/b/two", "a/b/c/three"] {
            File::open(dir.join(name))
                .expect("open")
                .sync_all()
                .expect("sync");
        }
        let Some(device) = walk_ext4(&dir, ScanOptions::default(), &Focus::default()) else {
            eprintln!("not root on ext4: skipped");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        let mut from_device: Seen = device
            .map(|d| {
                let mut entries: Vec<(String, u64, u64, bool)> = d
                    .entries()
                    .iter()
                    .map(|e| {
                        (
                            d.name(e).to_string_lossy().to_string(),
                            e.meta.size,
                            e.meta.inode,
                            e.meta.is_dir,
                        )
                    })
                    .collect();
                entries.sort();
                (d.path.to_path_buf(), entries)
            })
            .collect();
        from_device.sort();
        let mut from_kernel: Seen =
            super::super::linux::walk_linux(&dir, 2, ScanOptions::default(), &Focus::default())
                .map(|d| {
                    let mut entries: Vec<(String, u64, u64, bool)> = d
                        .entries()
                        .iter()
                        .map(|e| {
                            (
                                d.name(e).to_string_lossy().to_string(),
                                e.meta.size,
                                e.meta.inode,
                                e.meta.is_dir,
                            )
                        })
                        .collect();
                    entries.sort();
                    (d.path.to_path_buf(), entries)
                })
                .collect();
        from_kernel.sort();
        assert_eq!(from_device, from_kernel);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
