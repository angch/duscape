//! The saved scan: every folder's listing written out as the walk ends, and read back at the
//! next start with only the folders the volume's change log names since then listed again.
//!
//! Where the metadata cannot be read off the device — APFS through a FileVault, which is every
//! Mac — a first scan costs the kernel's floor (`docs/scan-performance.md`, "macOS: what is
//! left"). Every scan after it need not: the volume keeps a log of which directories changed
//! (FSEvents on macOS), so the saved stream of [`DirEntries`] can be
//! replayed with the changed directories read afresh, the directories gone dropped with what
//! was under them, the directories new walked, and the ledger rebuilt by the tree as on any
//! scan. The save is a tee on whatever walker ran ([`Recorder`]); the replay is a walker of its
//! own ([`CachedScan`]), behind the same seam as the others, so every viewer gets it.
//!
//! The file: the magic, the version, the key it was made for and its stamp in the clear, so a
//! start can decide on the header alone; then one gzip member (`flate2`, the deflate a zip
//! reader would share — names deflate to a third) holding the stream in order, parent before
//! child as the walkers send it, one tagged, length-prefixed record a directory with its
//! entries as LEB128 varints, and last a footer record with the counts and a checksum.
//!
//! Two ways to read it. [`SavedStream`] inflates as it goes and yields the first directory
//! in milliseconds: what a viewer's first scan shows (`Cache::Saved`), current as of the
//! stamp, a catch-up owed. [`Saved::open`] reads the whole and checks the footer before a
//! byte is trusted: what the catch-up starts from (`Cache::CatchUp`, [`CachedScan`]), which
//! lists the directories the log names again first — on a pool, since each is a cold read —
//! so a hard-linked file's fresh size patches every saved copy, the ledger identifying a
//! file by its disk size. A change in who shares blocks requires a fresh walk, since a
//! surviving link or the original of a new clone can be in an unreported folder.
//!
//! What is not carried: `later` and `extent_space` (the Linux second pass's; no macOS walker
//! fills them) and a directory's issues (the failure count is). What is deliberately not
//! handled yet, and said so in the roadmap: a new subdirectory that is a mount point is walked
//! as a root, so `-x` does not apply to it; a whole-tree rescan (`R`) does not refresh the file,
//! only the catch-up does.
#![cfg_attr(
    target_os = "macos",
    doc = "\n\nThe log is read by [`crate::fsevents`]."
)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use libduscape::scan::{DirEntries, EntryMeta, ScanOptions, Unlisted};

const MAGIC: &[u8; 12] = b"DUSCAPE-SCAN";
/// Bumped when what a recorded stream means changes, so a file made before is walked afresh
/// rather than shown: 3 when the macOS walker began keying APFS clones (`shared_extent`) and
/// leaving a disk image's volume out where the scan counts its image — a version-2 file has
/// neither, and a catch-up re-lists only the folders that changed, so it would have kept both
/// overcounts until each folder did; 4 when the key took in who scanned; 5 when the stamp
/// started recording nested mount identities; 6 because an earlier replay could have saved
/// inconsistent sizes for hard links or entered an excluded snapshot folder; 7 because
/// version 6 could record stale totals after losing an alias or gaining a new clone;
/// 8 adds the directory's inode space and mount exclusions, and discards scans that
/// could have missed a child-only change or counted an excluded volume;
/// 9 discards stale parent rows recorded after child-only events, including
/// changes at the depth or snapshot boundary; 10 also checks retries of
/// failed listings, whose parents could have retained stale folder IDs,
/// and saves the opened directory's ID where a fill will need it.
const VERSION: u32 = 10;
const MAX_HEADER: usize = 64 * 1024;
/// A record's first byte: a directory, or the footer that ends the stream.
const DIRECTORY: u8 = 0;
const FOOTER: u8 = 1;

/// The note a saved scan's root carries (`Issues` kind), by which a tree knows a catch-up is
/// owed: the stream was read as it was.
pub const NOTE_OWED: &str = "saved scan";
/// The note of a scan brought up to date: the file was the start, the log the rest.
pub const NOTE_CAUGHT_UP: &str = "saved scan, brought up to date";

/// A saved scan is not brought up to date when the log names more directories than this
/// share of what it holds: listing them costs about what walking would, and the file is
/// then a day too old to be worth keeping.
pub const RELIST_AT_MOST: f64 = 0.25;

/// What a saved scan is keyed on: the root and the options that shape what a walk of it
/// reads. A file made for another key is not used, whatever its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub root: PathBuf,
    pub max_depth: Option<usize>,
    pub one_file_system: bool,
    pub snapshots: bool,
    /// Who scanned: what another user could not read is saved as unread, and `sudo` with the
    /// home folder kept would start from that.
    pub user: u32,
}

impl Key {
    #[must_use]
    pub fn new(root: &Path, options: ScanOptions) -> Self {
        Self {
            root: root.to_path_buf(),
            max_depth: options.max_depth,
            one_file_system: options.one_file_system,
            snapshots: options.snapshots,
            user: effective_user(),
        }
    }

    /// The file's name under the cache directory: a hash of the key, the key itself checked
    /// on reading.
    #[must_use]
    pub fn file_name(&self) -> String {
        let mut hash = Fnv::new();
        hash.update(self.root.as_os_str().as_encoded_bytes());
        hash.update(&self.max_depth.map_or(u64::MAX, |d| d as u64).to_le_bytes());
        hash.update(&[u8::from(self.one_file_system), u8::from(self.snapshots)]);
        hash.update(&self.user.to_le_bytes());
        format!("{:016x}.scan", hash.finish())
    }
}

/// The effective user's id, where there is one.
fn effective_user() -> u32 {
    #[cfg(unix)]
    {
        rustix::process::geteuid().as_raw()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// What the file says about when it was made: what it takes to know whether the change log
/// since then is the whole story.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Stamp {
    /// The change log's id at the moment the walk began — before it, so a change made while
    /// it ran is replayed next time.
    pub event_id: u64,
    /// The root's device, and the log's identity for it (`FSEventsCopyUUIDForDevice`): a
    /// device that shows another has had its log reset, and nothing since is known.
    pub device: u64,
    pub log_uuid: String,
    pub mounts: Vec<MountStamp>,
    /// The kernel's version: an OS update rewrites the sealed system volume with no events.
    pub system: String,
    /// Seconds since the epoch, for the note the next scan carries.
    pub saved_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MountStamp {
    pub path: PathBuf,
    pub source: PathBuf,
    pub kind: PathBuf,
    pub identity: Option<(u64, String)>,
}

impl Stamp {
    /// Reuse descendants only when the root and all mount boundaries still agree.
    #[must_use]
    pub fn same_volumes(&self, now: &Self) -> bool {
        self.device == now.device
            && self.log_uuid == now.log_uuid
            && self.system == now.system
            && self.mounts == now.mounts
    }
}

/// A mount reached below the scan root, including through a macOS firmlink.
/// The root itself is always entered, even when it is a mount point.
pub(crate) fn nested_mount<'a>(
    root: &Path,
    real_root: Option<&Path>,
    mount: &'a Path,
) -> Option<&'a Path> {
    if mount == root || real_root == Some(mount) {
        return None;
    }
    mount
        .strip_prefix(root)
        .ok()
        .or_else(|| mount.strip_prefix(real_root?).ok())
}

/// A saved scan's footer: what it was, and how much of it there is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub key: Key,
    pub stamp: Stamp,
    pub directories: u64,
    pub entries: u64,
}

// --- the varint encoding ---------------------------------------------------------------------

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// A cursor over saved bytes; every read is bounds-checked, so a truncated or damaged file
/// reads as `None` and is discarded, never trusted.
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = *self.bytes.get(self.pos)?;
            self.pos += 1;
            if shift >= 64 {
                return None;
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
            shift += 7;
        }
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.varint()?).ok()?;
        let slice = self.bytes.get(self.pos..self.pos.checked_add(len)?)?;
        self.pos += len;
        Some(slice)
    }

    fn string(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }

    /// A directory starts with the parent record index and name.
    fn directory_name(&mut self) -> Option<(u64, &'a OsStr)> {
        Some((self.varint()?, os_str(self.bytes()?)))
    }

    fn done(&self) -> bool {
        self.pos >= self.bytes.len()
    }
}

/// FNV-1a, 64-bit: the checksum over the body, and the file name's hash.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

// --- one directory's record --------------------------------------------------------------------

const IS_DIR: u8 = 1;
const APPARENT_DIFFERS: u8 = 2;
const LINKED: u8 = 4;
const SHARED: u8 = 8;

// Flags for the directory itself, separate from the flags of each entry above.
const HAS_DEVICE: u64 = 1;
const OMITTED_IMAGE: u64 = 2;
const OMITTED_SNAPSHOT: u64 = 4;
const RETRY: u64 = 8;
const OMITTED_MOUNT: u64 = OMITTED_IMAGE | OMITTED_SNAPSHOT;

/// Files smaller than this, with one name and no shared blocks, are not saved one by one: a
/// folder's are summed as its [`Unlisted`] and put back by a fill pass. Folders, hard-linked
/// files and shared-extent files are always kept, since the tree cannot be right without
/// them. On an 11M-entry disk this keeps about one entry in fifty and the file under 30 MB.
pub const KEEP_FROM: u64 = 1 << 20;

/// Whether a saved scan lists `meta` one by one.
fn kept(meta: &EntryMeta) -> bool {
    meta.is_dir || meta.links != 1 || meta.shared_extent != 0 || meta.size >= KEEP_FROM
}

/// Encode one directory: its parent's record index (plus one; zero for the root, whose name
/// is then its whole path from the root, normally empty), its name, flags, any mount
/// exclusion, failure count, sums, optional device and the entries kept.
fn encode_directory(out: &mut Vec<u8>, parent: Option<u64>, name: &[u8], directory: &DirEntries) {
    let mut record = Vec::with_capacity(32 + directory.len() * 24);
    put_varint(&mut record, parent.map_or(0, |index| index + 1));
    put_bytes(&mut record, name);
    // An empty mount with an exclusion note must stay empty through subsequent
    // recordings. A NAS exclusion names a child instead of this directory.
    let omitted = directory.issues.examples.iter().find(|issue| {
        issue.path == *directory.path && matches!(issue.action, "image" | "left out")
    });
    let mut flags = if directory.inode_space.is_some() {
        HAS_DEVICE
    } else {
        0
    };
    if let Some(issue) = omitted {
        flags |= if issue.action == "image" {
            OMITTED_IMAGE
        } else {
            OMITTED_SNAPSHOT
        };
    } else if directory.failed != 0 {
        flags |= RETRY;
    }
    put_varint(&mut record, flags);
    if flags & (OMITTED_MOUNT | RETRY) != 0 {
        // These rare records need paths when planning catch-up, before
        // relisting anything. Avoid reconstructing the whole tree then.
        put_bytes(&mut record, directory.path.as_os_str().as_encoded_bytes());
    }
    if let Some(issue) = omitted {
        put_bytes(&mut record, issue.error.as_bytes());
    }
    put_varint(&mut record, directory.failed);
    let mut unlisted = directory.unlisted;
    let kept_count = directory
        .iter()
        .filter(|(_, meta)| {
            let keep = kept(meta);
            if !keep {
                unlisted.add(meta);
            }
            keep
        })
        .count();
    put_varint(&mut record, unlisted.size);
    put_varint(&mut record, unlisted.apparent);
    put_varint(&mut record, unlisted.count);
    put_varint(&mut record, kept_count as u64);
    if let Some(device) = directory.inode_space {
        put_varint(&mut record, device);
    }
    // A scan root has no parent row. A mount's parent can describe the
    // directory it covers. Fill needs the identity that supplied the sum.
    if !unlisted.is_zero() {
        put_varint(&mut record, directory.directory_inode);
    }
    for (name, meta) in directory.iter().filter(|(_, meta)| kept(meta)) {
        put_bytes(&mut record, name.as_encoded_bytes());
        let mut flags = 0u8;
        if meta.is_dir {
            flags |= IS_DIR;
        }
        if meta.apparent != meta.size {
            flags |= APPARENT_DIFFERS;
        }
        if meta.links != 1 {
            flags |= LINKED;
        }
        if meta.shared_extent != 0 {
            flags |= SHARED;
        }
        record.push(flags);
        put_varint(&mut record, meta.size);
        if flags & APPARENT_DIFFERS != 0 {
            put_varint(&mut record, meta.apparent);
        }
        put_varint(&mut record, meta.inode);
        if flags & LINKED != 0 {
            put_varint(&mut record, meta.links);
        }
        if flags & SHARED != 0 {
            put_varint(&mut record, meta.shared_extent);
        }
    }
    out.push(DIRECTORY);
    put_bytes(out, &record);
}

/// Decode one directory's record into a listing under `root`, its path made from its parent's
/// in `paths` (the records read before it, in order) and added there for its children.
fn decode_directory(record: &[u8], root: &Path, paths: &mut Vec<Arc<Path>>) -> Option<DirEntries> {
    let mut cursor = Cursor {
        bytes: record,
        pos: 0,
    };
    let (_, path) = decode_path(&mut cursor, root, paths)?;
    decode_listing(path, cursor)
}

fn decode_path(
    cursor: &mut Cursor<'_>,
    root: &Path,
    paths: &mut Vec<Arc<Path>>,
) -> Option<(Option<usize>, Arc<Path>)> {
    let (parent, name) = cursor.directory_name()?;
    let (parent, path): (Option<usize>, Arc<Path>) = if parent == 0 {
        (
            None,
            Arc::from(join_relative(root, Path::new(name)).as_path()),
        )
    } else {
        let index = usize::try_from(parent - 1).ok()?;
        (
            Some(index),
            Arc::from(paths.get(index)?.join(name).as_path()),
        )
    };
    paths.push(Arc::clone(&path));
    Some((parent, path))
}

fn listing_counts(cursor: &mut Cursor<'_>) -> Option<(u64, Unlisted, usize)> {
    let failed = cursor.varint()?;
    let unlisted = Unlisted {
        size: cursor.varint()?,
        apparent: cursor.varint()?,
        count: cursor.varint()?,
    };
    let count = usize::try_from(cursor.varint()?).ok()?;
    Some((failed, unlisted, count))
}

fn decode_listing(path: Arc<Path>, mut cursor: Cursor<'_>) -> Option<DirEntries> {
    let flags = cursor.varint()?;
    if flags & (OMITTED_MOUNT | RETRY) != 0 && Path::new(os_str(cursor.bytes()?)) != &*path {
        return None;
    }
    let omitted = if flags & OMITTED_MOUNT != 0 {
        let action = if flags & OMITTED_IMAGE != 0 {
            "image"
        } else {
            "left out"
        };
        Some((action, cursor.string()?))
    } else {
        None
    };
    let (failed, unlisted, count) = listing_counts(&mut cursor)?;
    let mut directory = DirEntries::with_capacity(path, count.min(1 << 20), 0);
    if flags & HAS_DEVICE != 0 {
        directory.inode_space = Some(cursor.varint()?);
    }
    if !unlisted.is_zero() {
        directory.directory_inode = cursor.varint()?;
    }
    if let Some((action, why)) = omitted {
        directory.note(action, None, why);
    }
    directory.failed = failed;
    directory.unlisted = unlisted;
    for _ in 0..count {
        let name = os_str(cursor.bytes()?);
        let flags = *cursor.bytes.get(cursor.pos)?;
        cursor.pos += 1;
        let size = cursor.varint()?;
        let apparent = if flags & APPARENT_DIFFERS != 0 {
            cursor.varint()?
        } else {
            size
        };
        let inode = cursor.varint()?;
        let links = if flags & LINKED != 0 {
            cursor.varint()?
        } else {
            1
        };
        let shared_extent = if flags & SHARED != 0 {
            cursor.varint()?
        } else {
            0
        };
        directory.push(
            name,
            EntryMeta {
                size,
                apparent,
                inode,
                links,
                is_dir: flags & IS_DIR != 0,
                shared_extent,
            },
        );
    }
    cursor.done().then_some(directory)
}

fn os_str(bytes: &[u8]) -> &OsStr {
    // SAFETY: the bytes were written from `OsStr::as_encoded_bytes` by `encode_directory`,
    // and a file that was not written so is one whose names are read as this platform's
    // encoding permits — a damaged name, not undefined behaviour, on Unix where every byte
    // string is an `OsStr`. The cache is written and read on the same machine.
    unsafe { OsStr::from_encoded_bytes_unchecked(bytes) }
}

/// The root itself is saved as the empty relative path.
fn join_relative(root: &Path, relative: &Path) -> PathBuf {
    if relative.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(relative)
    }
}

// --- the footer ---------------------------------------------------------------------------

/// The clear part: the magic, the version, the key and the stamp, length-prefixed as one.
fn encode_clear(key: &Key, stamp: &Stamp) -> Vec<u8> {
    let mut fields = Vec::new();
    put_bytes(&mut fields, key.root.as_os_str().as_encoded_bytes());
    put_varint(&mut fields, key.max_depth.map_or(u64::MAX, |d| d as u64));
    fields.push(u8::from(key.one_file_system));
    fields.push(u8::from(key.snapshots));
    put_varint(&mut fields, u64::from(key.user));
    put_varint(&mut fields, stamp.event_id);
    put_varint(&mut fields, stamp.device);
    put_bytes(&mut fields, stamp.log_uuid.as_bytes());
    put_bytes(&mut fields, stamp.system.as_bytes());
    put_varint(&mut fields, stamp.saved_at);
    put_varint(&mut fields, stamp.mounts.len() as u64);
    for mount in &stamp.mounts {
        put_bytes(&mut fields, mount.path.as_os_str().as_encoded_bytes());
        put_bytes(&mut fields, mount.source.as_os_str().as_encoded_bytes());
        put_bytes(&mut fields, mount.kind.as_os_str().as_encoded_bytes());
        fields.push(u8::from(mount.identity.is_some()));
        if let Some((device, uuid)) = &mount.identity {
            put_varint(&mut fields, *device);
            put_bytes(&mut fields, uuid.as_bytes());
        }
    }
    let mut out = Vec::with_capacity(MAGIC.len() + 8 + fields.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    put_bytes(&mut out, &fields);
    out
}

fn version(bytes: &[u8]) -> Option<u32> {
    let field = bytes.strip_prefix(MAGIC)?.first_chunk()?;
    Some(u32::from_le_bytes(*field))
}

/// The key and stamp from the front of a file, and where the gzip member begins.
fn decode_clear(bytes: &[u8]) -> Option<(Key, Stamp, usize)> {
    if version(bytes)? != VERSION {
        return None;
    }
    let mut outer = Cursor {
        bytes: &bytes[..bytes.len().min(MAX_HEADER)],
        pos: MAGIC.len() + 4,
    };
    let fields = outer.bytes()?;
    let mut cursor = Cursor {
        bytes: fields,
        pos: 0,
    };
    let root = PathBuf::from(os_str(cursor.bytes()?));
    let max_depth = match cursor.varint()? {
        u64::MAX => None,
        depth => Some(usize::try_from(depth).ok()?),
    };
    let one_file_system = *fields.get(cursor.pos)? != 0;
    let snapshots = *fields.get(cursor.pos + 1)? != 0;
    cursor.pos += 2;
    let user = u32::try_from(cursor.varint()?).ok()?;
    let event_id = cursor.varint()?;
    let device = cursor.varint()?;
    let log_uuid = cursor.string()?;
    let system = cursor.string()?;
    let saved_at = cursor.varint()?;
    let count = cursor.varint()?;
    let mut mounts = Vec::new();
    for _ in 0..count {
        let path = PathBuf::from(os_str(cursor.bytes()?));
        let source = PathBuf::from(os_str(cursor.bytes()?));
        let kind = PathBuf::from(os_str(cursor.bytes()?));
        let has_identity = *fields.get(cursor.pos)? != 0;
        cursor.pos += 1;
        let identity = if has_identity {
            Some((cursor.varint()?, cursor.string()?))
        } else {
            None
        };
        mounts.push(MountStamp {
            path,
            source,
            kind,
            identity,
        });
    }
    Some((
        Key {
            root,
            max_depth,
            one_file_system,
            snapshots,
            user,
        },
        Stamp {
            event_id,
            device,
            log_uuid,
            mounts,
            system,
            saved_at,
        },
        outer.pos,
    ))
}

/// The footer record: the counts and the checksum over every directory record before it.
fn encode_footer(directories: u64, entries: u64, checksum: u64) -> Vec<u8> {
    let mut fields = Vec::new();
    put_varint(&mut fields, directories);
    put_varint(&mut fields, entries);
    fields.extend_from_slice(&checksum.to_le_bytes());
    let mut out = vec![FOOTER];
    put_bytes(&mut out, &fields);
    out
}

fn decode_footer(fields: &[u8]) -> Option<(u64, u64, u64)> {
    let mut cursor = Cursor {
        bytes: fields,
        pos: 0,
    };
    let directories = cursor.varint()?;
    let entries = cursor.varint()?;
    let checksum = u64::from_le_bytes(fields.get(cursor.pos..cursor.pos + 8)?.try_into().ok()?);
    Some((directories, entries, checksum))
}

/// The stamp of the saved scan for `key` in `dir`, from its clear header alone: enough to
/// decide whether to start from it, before a byte of the body is read.
#[must_use]
pub fn peek(dir: &Path, key: &Key) -> Option<Stamp> {
    let mut file = File::open(dir.join(key.file_name())).ok()?;
    let (saved_key, stamp) = read_header(&mut file).ok()?;
    (saved_key == *key).then_some(stamp)
}

/// The sweep can discard a damaged scan but must leave newer formats and I/O failures alone.
enum HeaderError {
    NotAScan,
    OtherVersion(u32),
    Damaged,
    Unreadable,
}

impl From<io::Error> for HeaderError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::UnexpectedEof => Self::Damaged,
            _ => Self::Unreadable,
        }
    }
}

/// Read exactly the clear header, leaving the file at the start of the gzip member.
fn read_header(file: &mut File) -> Result<(Key, Stamp), HeaderError> {
    use io::Read;
    let mut head = vec![0; MAGIC.len() + 4];
    if let Err(error) = file.read_exact(&mut head) {
        return Err(match error.kind() {
            io::ErrorKind::UnexpectedEof => HeaderError::NotAScan,
            _ => HeaderError::Unreadable,
        });
    }
    let version = version(&head).ok_or(HeaderError::NotAScan)?;
    if version != VERSION {
        return Err(HeaderError::OtherVersion(version));
    }
    let mut length = 0u64;
    for shift in (0..64).step_by(7) {
        let mut byte = [0u8];
        file.read_exact(&mut byte)?;
        head.push(byte[0]);
        let value = u64::from(byte[0] & 0x7f);
        if shift == 63 && value > 1 {
            break;
        }
        length |= value << shift;
        if byte[0] & 0x80 == 0 {
            let length = usize::try_from(length).map_err(|_| HeaderError::Damaged)?;
            let header = head.len();
            if length > MAX_HEADER - header {
                break;
            }
            head.resize(header + length, 0);
            file.read_exact(&mut head[header..])?;
            let (key, stamp, _) = decode_clear(&head).ok_or(HeaderError::Damaged)?;
            return Ok((key, stamp));
        }
    }
    Err(HeaderError::Damaged)
}

// --- writing -------------------------------------------------------------------------------

/// The scan being written as it streams: a tee on the walker, into a file beside the final
/// one that is renamed into place only when the stream ends. Dropped before that, the file is
/// removed: a stopped scan saves nothing.
pub struct Recorder<I> {
    inner: I,
    writer: Option<Writing>,
}

struct Writing {
    /// Encoded records go to the writer thread, which deflates and writes them, and on the
    /// footer finishes the file and renames it into place by itself: the scan is the walk's
    /// time and no more, one record's encoding is all it pays here, and its end does not
    /// wait for the deflate to catch up. The channel closing without a footer — a stopped
    /// scan — makes the thread remove the part file instead.
    records: Option<std::sync::mpsc::SyncSender<Message>>,
    root: PathBuf,
    header: Header,
    checksum: Fnv,
    /// Each directory recorded, by path, to its record's index: what its children name as
    /// their parent. The paths are the stream's own `Arc`s, so this costs no copies.
    indices: HashMap<Arc<Path>, u64>,
}

impl<I: Iterator<Item = DirEntries>> Recorder<I> {
    /// Tee `inner` into `dir/<key's file name>`, stamped with `stamp`. A directory that cannot
    /// be made, or a file that cannot be opened, means no recording, silently: the scan is
    /// not held up by its cache.
    pub fn new(inner: I, dir: &Path, key: Key, stamp: Stamp) -> Self {
        let writer = Self::open(dir, key, stamp);
        Self { inner, writer }
    }

    fn open(dir: &Path, key: Key, stamp: Stamp) -> Option<Writing> {
        // Numbered within the process too: a window can start the same folder again while its
        // last recording is still ending, and the one would remove the other's file. The
        // process comes last, where the sweep reads it.
        static PARTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let header = encode_clear(&key, &stamp);
        if header.len() > MAX_HEADER {
            return None;
        }
        fs::create_dir_all(dir).ok()?;
        let final_path = dir.join(key.file_name());
        let part = PARTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temp = dir.join(format!(
            "{}.{part}.{}.part",
            key.file_name(),
            std::process::id()
        ));
        let mut file = open_private(&temp).ok()?;
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Message>(1024);
        let recording = Recording::start();
        let cleanup = temp.clone();
        let (sweep_dir, sweep_stamp, sweep_keep) =
            (dir.to_path_buf(), stamp.clone(), key.file_name());
        std::thread::Builder::new()
            .name("scan_recorder".to_string())
            .spawn(move || {
                let _recording = recording;
                // Leave the signature even on a short recording that never fills a buffer.
                // The sweep ignores files it cannot positively identify.
                if file.write_all(&header).is_err() {
                    let _ = fs::remove_file(&cleanup);
                    return;
                }
                // The default level saves a sixth over the fastest on a whole disk.
                let plain = BufWriter::with_capacity(1 << 20, file);
                let mut file = GzEncoder::new(plain, Compression::default());
                // First, while the walk runs and its records queue: a process that ends with
                // its scan (`--benchmark`) is gone before the sweep after the save gets to run.
                sweep(&sweep_dir, &sweep_stamp, &sweep_keep, ROOM);
                let mut finished = false;
                while let Ok(message) = receiver.recv() {
                    match message {
                        Message::Record(record) => {
                            if file.write_all(&record).is_err() {
                                break;
                            }
                        }
                        Message::Footer(footer) => {
                            finished = file
                                .write_all(&footer)
                                .and_then(|()| file.finish())
                                .and_then(|mut plain| plain.flush())
                                .and_then(|()| publish(&temp, &final_path))
                                .is_ok();
                            break;
                        }
                    }
                }
                if finished {
                    // Again after the save, the new file's size counted in the room.
                    sweep(&sweep_dir, &sweep_stamp, &sweep_keep, ROOM);
                } else {
                    let _ = fs::remove_file(&cleanup);
                }
            })
            .ok()?;
        let root = key.root.clone();
        Some(Writing {
            records: Some(sender),
            root,
            header: Header {
                key,
                stamp,
                directories: 0,
                entries: 0,
            },
            checksum: Fnv::new(),
            indices: HashMap::new(),
        })
    }

    /// The same iterator, recording nothing: for a scan that is not to be saved.
    #[must_use]
    pub fn plain(inner: I) -> Self {
        Self {
            inner,
            writer: None,
        }
    }

    fn record(&mut self, directory: &DirEntries) {
        let Some(writing) = self.writer.as_mut() else {
            return;
        };
        let Ok(relative) = directory.path.strip_prefix(&writing.root) else {
            // A directory from outside the root has no place in the tree either.
            return;
        };
        // Under its parent's record where that came first, as the walkers send them; else by
        // its whole path from the root.
        let (parent, name) = match directory
            .path
            .parent()
            .filter(|_| !relative.as_os_str().is_empty())
            .and_then(|parent| writing.indices.get(parent))
        {
            Some(&index) => (
                Some(index),
                directory
                    .path
                    .file_name()
                    .map_or(&[][..], |n| n.as_encoded_bytes()),
            ),
            None => (None, relative.as_os_str().as_encoded_bytes()),
        };
        let mut record = Vec::with_capacity(32 + directory.len() * 24);
        encode_directory(&mut record, parent, name, directory);
        writing
            .indices
            .insert(Arc::clone(&directory.path), writing.header.directories);
        writing.checksum.update(&record[1..]);
        writing.header.directories += 1;
        writing.header.entries += directory.iter().filter(|(_, meta)| kept(meta)).count() as u64;
        let sent = writing
            .records
            .as_ref()
            .is_some_and(|records| records.send(Message::Record(record)).is_ok());
        if !sent {
            self.abandon();
        }
    }

    fn finish(&mut self) {
        let Some(mut writing) = self.writer.take() else {
            return;
        };
        if writing.header.directories == 0 {
            return;
        }
        let footer = encode_footer(
            writing.header.directories,
            writing.header.entries,
            writing.checksum.finish(),
        );
        if let Some(records) = writing.records.take() {
            let _ = records.send(Message::Footer(footer));
        }
    }

    /// Stop recording; the writer thread removes the part file when the channel closes.
    fn abandon(&mut self) {
        self.writer = None;
    }
}

/// Recordings whose writer thread has not ended, and the signal that one has.
static RECORDINGS: (std::sync::Mutex<usize>, std::sync::Condvar) =
    (std::sync::Mutex::new(0), std::sync::Condvar::new());

/// One recording counted in [`RECORDINGS`] while its writer thread runs, however it ends.
struct Recording;

impl Recording {
    fn start() -> Self {
        if let Ok(mut count) = RECORDINGS.0.lock() {
            *count += 1;
        }
        Self
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if let Ok(mut count) = RECORDINGS.0.lock() {
            *count = count.saturating_sub(1);
        }
        RECORDINGS.1.notify_all();
    }
}

/// Wait, at most `limit`, for the saves under way to be written and swept: what a process that
/// ends with its scan calls before it does (the terminal viewer, `--benchmark`). The writer is
/// a thread of its own so that the scan does not wait for the deflate; a process gone before
/// it ends left a part file and no save — every `--bench-stage cached` of a small tree did.
/// A window, which outlives its scans, need not call it.
pub fn wait_for_saves(limit: std::time::Duration) {
    let deadline = std::time::Instant::now() + limit;
    let Ok(mut count) = RECORDINGS.0.lock() else {
        return;
    };
    while *count > 0 {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return;
        }
        match RECORDINGS.1.wait_timeout(count, left) {
            Ok((next, _)) => count = next,
            Err(_) => return,
        }
    }
}

/// What the recorder sends its writer thread.
enum Message {
    Record(Vec<u8>),
    Footer(Vec<u8>),
}

impl<I: Iterator<Item = DirEntries>> Iterator for Recorder<I> {
    type Item = DirEntries;
    fn next(&mut self) -> Option<DirEntries> {
        match self.inner.next() {
            Some(directory) => {
                self.record(&directory);
                Some(directory)
            }
            None => {
                self.finish();
                None
            }
        }
    }
}

impl<I> Drop for Recorder<I> {
    fn drop(&mut self) {
        // Dropped before the stream ended — a stopped scan — the channel closes without a
        // footer and the writer thread removes the part file.
        self.writer = None;
    }
}

/// The file holds every name on the disk: readable by its owner alone.
fn open_private(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

// The cache directory can be shared. Even a collision with the generated name
// must not cause an ordinary save to replace another application's file.
fn publish(temp: &Path, path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && sweep::has_magic(path) => {}
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    fs::rename(temp, path)
}

// --- reading -------------------------------------------------------------------------------

/// A saved scan read whole and checked: the footer's counts and checksum against the body.
pub struct Saved {
    /// The inflated records, the footer's included.
    bytes: Vec<u8>,
    /// Relative paths of previously unreadable directories, including partial failures.
    unread: Vec<PathBuf>,
    /// Mounts left empty by the original walk, relative to the scan root.
    omitted: Vec<PathBuf>,
    pub header: Header,
}

/// Why a saved scan was not used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unusable {
    /// No file for this key.
    None,
    /// Not a saved scan, not this version, damaged, or made for another key.
    Invalid,
}

impl Saved {
    /// The change log can name descendants that a walk from this root never
    /// reads. Filter them before deciding how much work a replay would take.
    pub(crate) fn includes(&self, path: &Path) -> bool {
        let key = &self.header.key;
        key.max_depth
            .is_none_or(|max| path.components().count() < max)
            && (key.snapshots
                || path
                    .iter()
                    .all(|name| libduscape::nas::left_out(name, false).is_none()))
            && !self.omitted.iter().any(|mount| path.starts_with(mount))
    }

    /// A folder outside the walk can still have changed the row its parent
    /// shows. List the last included parent once, without entering that folder.
    /// Omitted mounts have a checked mount stamp and stay untouched.
    pub(crate) fn changes(&self, events: &Changes) -> Changes {
        let mut listed = HashSet::new();
        let mut walked = HashSet::new();
        for (paths, whole) in [(&events.listed, false), (&events.walked, true)] {
            for path in paths {
                if self.omitted.iter().any(|mount| path.starts_with(mount)) {
                    continue;
                }
                if let Some(inside) = path.ancestors().find(|p| self.includes(p)) {
                    if whole && inside == path {
                        walked.insert(path.clone());
                    } else {
                        listed.insert(inside.to_path_buf());
                    }
                }
            }
        }
        // A retry without an event needs exactly the branch checks of a
        // subtree event, before the first saved parent is handed to the viewer.
        for path in &self.unread {
            if !listed.contains(path) && self.includes(path) {
                walked.insert(path.clone());
            }
        }
        Changes {
            listed: listed.into_iter().collect(),
            walked: walked.into_iter().collect(),
            events: events.events,
        }
    }

    /// Read `dir/<key's file>`, checking it is a whole saved scan for `key`.
    pub fn open(dir: &Path, key: &Key) -> Result<Self, Unusable> {
        let path = dir.join(key.file_name());
        let packed = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(Unusable::None),
            Err(_) => return Err(Unusable::Invalid),
        };
        Self::parse(&packed, key).ok_or(Unusable::Invalid)
    }

    /// The whole file: the clear header, then the gzip member holding the records and the
    /// footer, checked against it.
    fn parse(packed: &[u8], key: &Key) -> Option<Self> {
        let (saved_key, stamp, body) = decode_clear(packed)?;
        if saved_key != *key {
            return None;
        }
        let mut bytes = Vec::with_capacity(packed.len() * 3);
        io::Read::read_to_end(&mut GzDecoder::new(&packed[body..]), &mut bytes).ok()?;
        // The footer is the last record; every directory record before it is checksummed.
        let mut pos = 0usize;
        let mut hash = Fnv::new();
        let mut counted = 0u64;
        let mut unread = Vec::new();
        let mut omitted = Vec::new();
        let footer = loop {
            let tag = *bytes.get(pos)?;
            let mut cursor = Cursor {
                bytes: &bytes,
                pos: pos + 1,
            };
            let record = cursor.bytes()?;
            let start = pos + 1;
            pos = cursor.pos;
            match tag {
                DIRECTORY => {
                    hash.update(&bytes[start..pos]);
                    let mut fields = Cursor {
                        bytes: record,
                        pos: 0,
                    };
                    fields.directory_name()?;
                    let flags = fields.varint()?;
                    if flags & (OMITTED_MOUNT | RETRY) != 0 {
                        let path = Path::new(os_str(fields.bytes()?));
                        let relative = path.strip_prefix(&saved_key.root).ok()?.to_path_buf();
                        if flags & OMITTED_MOUNT != 0 {
                            omitted.push(relative);
                        } else {
                            unread.push(relative);
                        }
                    }
                    counted += 1;
                }
                FOOTER => break decode_footer(record)?,
                _ => return None,
            }
        };
        let (directories, entries, checksum) = footer;
        if counted == 0 || counted != directories || hash.finish() != checksum || pos != bytes.len()
        {
            return None;
        }
        Some(Self {
            bytes,
            unread,
            omitted,
            header: Header {
                key: saved_key,
                stamp,
                directories,
                entries,
            },
        })
    }

    /// The next saved directory, moving `pos` past the record. The footer ends the stream.
    fn record_at<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
        if *bytes.get(*pos)? != DIRECTORY {
            return None;
        }
        let mut cursor = Cursor {
            bytes,
            pos: *pos + 1,
        };
        let record = cursor.bytes()?;
        *pos = cursor.pos;
        Some(record)
    }

    /// Every saved directory in order, decoded under `root`.
    #[cfg(test)]
    fn directories<'a>(&'a self, root: &'a Path) -> impl Iterator<Item = DirEntries> + 'a {
        let mut pos = 0;
        let mut paths = Vec::new();
        std::iter::from_fn(move || {
            decode_directory(Self::record_at(&self.bytes, &mut pos)?, root, &mut paths)
        })
    }
}

/// A saved scan read as it is, inflating as it goes: the first directory comes in the time
/// it takes to read one record. Not checked until the end — the gzip member's own check ends
/// a damaged file early — so it is for what is shown first and replaced by a catch-up.
pub struct SavedStream {
    records: Records<GzDecoder<io::BufReader<File>>>,
    root: PathBuf,
    paths: Vec<Arc<Path>>,
    pub stamp: Stamp,
    first: Option<DirEntries>,
}

impl SavedStream {
    /// Open `dir/<key's file>` for streaming, when its clear header is for `key`. `note` goes
    /// on the root directory, kind [`NOTE_OWED`].
    pub fn open(dir: &Path, key: &Key, note: String) -> Result<Self, Unusable> {
        let path = dir.join(key.file_name());
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(Unusable::None),
            Err(_) => return Err(Unusable::Invalid),
        };
        let (saved_key, stamp) = read_header(&mut file).map_err(|_| Unusable::Invalid)?;
        if saved_key != *key {
            return Err(Unusable::Invalid);
        }
        let reader = GzDecoder::new(io::BufReader::with_capacity(1 << 20, file));
        let mut stream = Self {
            records: Records { reader },
            root: key.root.clone(),
            paths: Vec::new(),
            stamp,
            first: None,
        };
        // The viewer only requests a catch-up after seeing this note. If the
        // file ends before its first directory, force a fresh scan immediately.
        let mut first = stream
            .next()
            .filter(|listing| *listing.path == key.root)
            .ok_or(Unusable::Invalid)?;
        first.note(NOTE_OWED, None, note);
        stream.first = Some(first);
        Ok(stream)
    }
}

impl Iterator for SavedStream {
    type Item = DirEntries;
    fn next(&mut self) -> Option<DirEntries> {
        if let Some(first) = self.first.take() {
            return Some(first);
        }
        let (tag, record) = self.records.next()?;
        if tag != DIRECTORY {
            return None;
        }
        decode_directory(&record, &self.root, &mut self.paths)
    }
}

/// Tagged, length-prefixed records off a reader.
struct Records<R> {
    reader: R,
}

impl<R: io::Read> Records<R> {
    /// The next record's tag and body; `None` at the end or at anything unreadable.
    fn next(&mut self) -> Option<(u8, Vec<u8>)> {
        let mut tag = [0u8; 1];
        self.reader.read_exact(&mut tag).ok()?;
        let mut len = 0u64;
        let mut shift = 0u32;
        loop {
            let mut byte = [0u8; 1];
            self.reader.read_exact(&mut byte).ok()?;
            if shift >= 64 {
                return None;
            }
            len |= u64::from(byte[0] & 0x7f) << shift;
            if byte[0] & 0x80 == 0 {
                break;
            }
            shift += 7;
        }
        let len = usize::try_from(len).ok()?;
        if len > 1 << 30 {
            return None;
        }
        let mut record = vec![0u8; len];
        self.reader.read_exact(&mut record).ok()?;
        Some((tag[0], record))
    }
}

// --- what the log said ---------------------------------------------------------------------

/// The directories the volume's change log names since a saved scan's stamp, relative to the
/// scan root.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Changes {
    /// To be listed again, one level.
    pub listed: Vec<PathBuf>,
    /// To be walked again whole (`MustScanSubDirs`): the log lost events under them.
    pub walked: Vec<PathBuf>,
    /// How many events the replay saw, for the note.
    pub events: u64,
}

// --- the cached scan -----------------------------------------------------------------------

/// Lists one directory afresh, as the walker would: `(path, depth)` to its entries, `depth`
/// counted from the scan root so the depth cap applies. `NotFound` means the directory is
/// gone, with everything under it. Called from several threads at once.
pub type Lister<'a> = &'a (dyn Fn(&Path, usize) -> io::Result<DirEntries> + Sync);
/// Walks a subtree afresh, as the walker would from that root at that depth.
pub type Walker<'a> =
    Box<dyn FnMut(&Path, usize) -> Box<dyn Iterator<Item = DirEntries> + 'a> + 'a>;

/// Keep the saved listings in their existing buffer until every changed subtree has
/// reported its links. Only the fresh listings need room of their own.
enum Pending {
    Saved(Arc<Path>, std::ops::Range<usize>),
    Fresh(Box<DirEntries>),
}

/// A subtree can cover nearly the whole scan. Switch back to a streaming walk of the
/// root if the extra listings for the catch-up would take more than this much room.
const WALK_ROOM: usize = 64 << 20;

/// Compare ownership independently of listing order and sizes. A write through a
/// hard link can be patched from another name. Losing that name after the write
/// hides the new size, and a new link or clone can have a trimmed source for
/// which the saved listing has no inode. In either case start over from disk.
#[derive(Default, PartialEq)]
struct Sharing(Vec<(u64, u64, u64)>, Option<u64>);

impl Sharing {
    fn of(listing: &DirEntries) -> Self {
        let mut shared: Vec<_> = listing
            .iter()
            .filter(|(_, meta)| !meta.is_dir && (meta.links > 1 || meta.shared_extent != 0))
            .map(|(_, meta)| (meta.inode, meta.links, meta.shared_extent))
            .collect();
        shared.sort_unstable();
        let device = if shared.is_empty() {
            None
        } else {
            listing.inode_space
        };
        Self(shared, device)
    }
}

/// The rows leading to changed directories. A child-only event may name
/// another directory now at the same path. Check each ancestor only once,
/// before listing through it, then compare its file number with the saved
/// parent row before publishing any part of the replay.
#[derive(Default)]
struct Branches(HashMap<PathBuf, HashMap<OsString, u64>>);

impl Branches {
    fn check(&mut self, root: &Path, relative: &Path) -> Option<()> {
        let mut parent = PathBuf::new();
        for part in relative.components() {
            let std::path::Component::Normal(name) = part else {
                return None;
            };
            let entries = self.0.entry(parent.clone()).or_default();
            parent.push(name);
            if !entries.contains_key(name) {
                let meta = root.join(&parent).symlink_metadata().ok()?;
                if !meta.is_dir() {
                    return None;
                }
                #[cfg(unix)]
                let id = std::os::unix::fs::MetadataExt::ino(&meta);
                #[cfg(not(unix))]
                let id = 0;
                entries.insert(name.to_os_string(), id);
            }
        }
        Some(())
    }
}

/// The saved stream replayed with the changes applied: a walker like any other.
pub struct CachedScan<'a> {
    saved: Saved,
    pos: usize,
    paths: Vec<Arc<Path>>,
    /// Whether each saved record so far is under a folder gone or walked afresh: a record's
    /// flag is its parent's, or its own if the log named it — one lookup a directory, where
    /// a hash lookup per ancestor cost more than the catch-up's reads on a whole disk.
    skip: Vec<bool>,
    root: PathBuf,
    /// Mounts relative to the original scan root. A new subtree walk can
    /// change which volumes are counted, so walk from the root in that case.
    mounts: Vec<PathBuf>,
    branches: Branches,
    /// Fresh listings of the directories the log named, by relative path; taken as the saved
    /// stream reaches each.
    fresh: HashMap<PathBuf, DirEntries>,
    /// The subtrees to walk again whole, and the ones already walked or gone, whose saved
    /// directories are skipped.
    walk_whole: HashSet<PathBuf>,
    dropped: HashSet<PathBuf>,
    /// The hard-linked files as listed afresh: patched into every saved directory that still
    /// names one.
    linked: Linked,
    /// Shared files encountered in a subtree walk, by directory. Compare them
    /// with the corresponding saved records before emitting any part of the tree.
    walked_sharing: HashMap<Arc<Path>, Sharing>,
    walker: Walker<'a>,
    walking: Option<Box<dyn Iterator<Item = DirEntries> + 'a>>,
    pending: VecDeque<Pending>,
    room: usize,
    note: Option<String>,
    relisted: u64,
}

impl<'a> CachedScan<'a> {
    /// Replay `saved` under `root` with `changes` applied: the named directories listed now
    /// with `list` on `threads` threads (each is a cold read; one at a time, a day's changes
    /// on a home folder took five seconds), the subtrees walked now with `walk`. `note` goes
    /// on the root directory, for `--issues`.
    pub fn new(
        saved: Saved,
        root: &Path,
        changes: &Changes,
        list: Lister<'_>,
        threads: usize,
        walk: Walker<'a>,
        note: String,
    ) -> Self {
        let changes = saved.changes(changes);
        Self::planned(saved, root, changes, list, threads, walk, note)
    }

    pub(crate) fn planned(
        saved: Saved,
        root: &Path,
        changes: Changes,
        list: Lister<'_>,
        threads: usize,
        walk: Walker<'a>,
        note: String,
    ) -> Self {
        let mut fresh = HashMap::new();
        let mut relisted = 0;
        #[cfg(target_os = "macos")]
        let real_root = crate::disk_image::real_path(root);
        #[cfg(not(target_os = "macos"))]
        let real_root: Option<PathBuf> = None;
        let mounts: Vec<_> = saved
            .header
            .stamp
            .mounts
            .iter()
            .filter_map(|mount| nested_mount(root, real_root.as_deref(), &mount.path))
            .map(Path::to_path_buf)
            .collect();
        let listed: Vec<_> = changes.listed.iter().map(PathBuf::as_path).collect();
        let walk_whole: HashSet<_> = changes.walked.into_iter().collect();
        // A direct listing bypasses the mount checks of the original walk.
        let mut branches = Branches::default();
        let mut restart = changes.listed.iter().chain(&walk_whole).any(|path| {
            mounts.iter().any(|mount| path.starts_with(mount))
                || branches.check(root, path).is_none()
        });
        if !restart {
            for (relative, listed) in relist_all(root, &listed, list, threads) {
                let Ok(listing) = listed else {
                    // A child alone cannot establish whether its parent should
                    // now show a file, a folder or no row at all.
                    restart = true;
                    break;
                };
                relisted += 1;
                fresh.insert(relative, listing);
            }
        }
        let mut scan = Self {
            saved,
            pos: 0,
            paths: Vec::new(),
            skip: Vec::new(),
            root: root.to_path_buf(),
            mounts,
            branches,
            fresh,
            walk_whole,
            dropped: HashSet::new(),
            linked: Linked::default(),
            walked_sharing: HashMap::new(),
            walker: walk,
            walking: None,
            pending: VecDeque::new(),
            room: WALK_ROOM,
            note: Some(note),
            relisted,
        };
        if restart {
            scan.start_over();
        }
        scan
    }

    /// How many directories were listed again rather than read from the file.
    #[must_use]
    pub fn relisted(&self) -> u64 {
        self.relisted
    }

    /// What the file said about itself.
    #[must_use]
    pub fn header(&self) -> &Header {
        &self.saved.header
    }

    /// Take one record forward. A saved listing stays encoded until the walks have
    /// finished since the last subtree may change a link in the first directory.
    fn advance(&mut self) -> Option<()> {
        let record = Saved::record_at(&self.saved.bytes, &mut self.pos)?;
        let mut fields = Cursor {
            bytes: record,
            pos: 0,
        };
        let (parent, path) = decode_path(&mut fields, &self.root, &mut self.paths)?;
        let skipped = parent.is_some_and(|index| self.skip[index]);
        self.skip.push(skipped);
        if skipped {
            return self.compare_walk(&decode_listing(path, fields)?);
        }

        let start = self.pos - record.len() + fields.pos;
        if self.dropped.is_empty() && self.walk_whole.is_empty() && self.fresh.is_empty() {
            self.pending
                .push_back(Pending::Saved(path, start..self.pos));
            return Some(());
        }

        let relative = path.strip_prefix(&self.root).ok()?;
        if self.dropped.contains(relative) {
            *self.skip.last_mut()? = true;
            return self.compare_walk(&decode_listing(path, fields)?);
        }
        let depth = relative.components().count();
        let fresh = self.fresh.remove(relative);
        if self.walk_whole.remove(relative) {
            *self.skip.last_mut()? = true;
            self.dropped.insert(relative.to_path_buf());
            let saved = decode_listing(Arc::clone(&path), fields)?;
            self.queue_walk(&path, depth)?;
            return self.compare_walk(&saved);
        }
        if let Some(fresh) = fresh {
            let saved = decode_listing(Arc::clone(&path), fields)?;
            if Sharing::of(&saved) != Sharing::of(&fresh) {
                return None;
            }
            self.linked.note(&fresh);
            let new = self.reconcile(relative, &saved, &fresh);
            self.pending.push_back(Pending::Fresh(Box::new(fresh)));
            for sub in new {
                self.queue_walk(&self.root.join(sub), depth + 1)?;
            }
        } else {
            // A relisted or rewalked parent already replaced its own rows.
            // A parent reused from the cache must still name the same children.
            if let Some(mut expected) = self.branches.0.remove(relative) {
                let directory = decode_listing(Arc::clone(&path), fields)?;
                for (name, meta) in directory.iter() {
                    if let Some(id) = expected.remove(name)
                        && (!meta.is_dir || id != meta.inode)
                    {
                        return None;
                    }
                }
                if !expected.is_empty() {
                    return None;
                }
            }
            self.pending
                .push_back(Pending::Saved(path, start..self.pos));
        }
        Some(())
    }

    /// A dropped folder has no replacement. Its old links still matter if their
    /// other names survive somewhere in the saved part of the tree.
    fn compare_walk(&mut self, saved: &DirEntries) -> Option<()> {
        let now = self.walked_sharing.remove(&saved.path).unwrap_or_default();
        (Sharing::of(saved) == now).then_some(())
    }

    /// Read each changed subtree once, keeping its place after its parent.
    fn queue_walk(&mut self, path: &Path, depth: usize) -> Option<()> {
        let relative = path.strip_prefix(&self.root).ok()?;
        if !self.saved.includes(relative) {
            return Some(());
        }
        if self
            .mounts
            .iter()
            .any(|mount| relative.starts_with(mount) || mount.starts_with(relative))
        {
            return None;
        }
        let mut walk = (self.walker)(path, depth);
        // A missing or unreadable subtree root needs a fresh parent listing too.
        let first = walk.next()?;
        if &*first.path != path || first.failed != 0 && first.is_empty() {
            return None;
        }
        for listing in std::iter::once(first).chain(walk) {
            let cost = size_of::<DirEntries>()
                + listing.path.as_os_str().len()
                + size_of_val(listing.entries())
                + listing.entries().last().map_or(0, |e| e.name_range().end);
            self.room = self.room.checked_sub(cost)?;
            let shared = Sharing::of(&listing);
            if !shared.0.is_empty() {
                self.room = self.room.checked_sub(size_of_val(shared.0.as_slice()))?;
                self.walked_sharing
                    .insert(Arc::clone(&listing.path), shared);
            }
            self.linked.note(&listing);
            self.pending.push_back(Pending::Fresh(Box::new(listing)));
        }
        Some(())
    }

    /// A directory listed afresh against its saved listing: subfolders gone are dropped with
    /// what was under them; subfolders new are returned, to be walked. A subfolder of the same
    /// name with another inode is both: `mv App App.old && mv App.new App` changes the parent
    /// alone, so the log never names what is inside, and by name `App` was the old one still.
    fn reconcile(
        &mut self,
        relative: &Path,
        saved: &DirEntries,
        fresh: &DirEntries,
    ) -> Vec<PathBuf> {
        let folders = |listing: &DirEntries| -> HashSet<(OsString, u64)> {
            listing
                .iter()
                .filter(|(_, meta)| meta.is_dir)
                .map(|(name, meta)| (name.to_os_string(), meta.inode))
                .collect()
        };
        let (before, now) = (folders(saved), folders(fresh));
        self.dropped
            .extend(before.difference(&now).map(|(name, _)| relative.join(name)));
        let mut new: Vec<PathBuf> = now
            .difference(&before)
            // An excluded folder remains an entry of the listing. Starting a new walk
            // there would treat it as an explicitly requested scan root.
            .filter(|(name, _)| {
                libduscape::nas::left_out(name, self.saved.header.key.snapshots).is_none()
            })
            .map(|(name, _)| relative.join(name))
            .collect();
        // A new subfolder that the log also says to walk whole is walked once, here.
        for sub in &new {
            self.walk_whole.remove(sub);
            self.dropped.insert(sub.clone());
        }
        new.sort();
        new
    }
}

/// List every one of `relatives` under `root` with `list`, on `threads` threads: the results
/// in no particular order, each with the path it was asked for.
fn relist_all(
    root: &Path,
    relatives: &[&Path],
    list: Lister<'_>,
    threads: usize,
) -> Vec<(PathBuf, io::Result<DirEntries>)> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(Vec::with_capacity(relatives.len()));
    std::thread::scope(|scope| {
        for _ in 0..threads.clamp(1, 64).min(relatives.len().max(1)) {
            scope.spawn(|| {
                let mut mine = Vec::new();
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(&relative) = relatives.get(index) else {
                        break;
                    };
                    let depth = relative.components().count();
                    mine.push((
                        relative.to_path_buf(),
                        list(&join_relative(root, relative), depth),
                    ));
                }
                results.lock().expect("no panic").extend(mine);
            });
        }
    });
    results.into_inner().expect("no panic")
}

/// Hard-linked files as listed now: their sizes and link counts, by inode and then by the
/// device the inode is on, since a scan of `/` covers several volumes and an inode number
/// names a file on one of them alone.
#[derive(Default)]
struct Linked(HashMap<u64, HashMap<u64, LinkedFile>>);

#[derive(Clone, Copy)]
struct LinkedFile {
    size: u64,
    apparent: u64,
    links: u64,
}

impl Linked {
    /// Remember every hard-linked file of `listing`. The device is asked for only when there
    /// is one, which few directories have.
    fn note(&mut self, listing: &DirEntries) {
        let mut device = listing.inode_space;
        for (_, meta) in listing.iter() {
            if meta.links > 1 && !meta.is_dir {
                let device = *device.get_or_insert_with(|| device_of(&listing.path));
                self.0.entry(meta.inode).or_default().insert(
                    device,
                    LinkedFile {
                        size: meta.size,
                        apparent: meta.apparent,
                        links: meta.links,
                    },
                );
            }
        }
    }

    /// Refresh sizes and link counts of saved aliases before rebuilding the ledger.
    fn patch(&self, saved: DirEntries) -> DirEntries {
        let named = |meta: &EntryMeta| (!meta.is_dir).then(|| self.0.get(&meta.inode)).flatten();
        if self.0.is_empty() || !saved.iter().any(|(_, meta)| named(meta).is_some()) {
            return saved;
        }
        let device = saved.inode_space.unwrap_or_else(|| device_of(&saved.path));
        let mut patched = DirEntries::with_capacity(Arc::clone(&saved.path), saved.len(), 0);
        patched.inode_space = saved.inode_space;
        patched.directory_inode = saved.directory_inode;
        patched.failed = saved.failed;
        patched.unlisted = saved.unlisted;
        for (name, meta) in saved.iter() {
            let mut meta = *meta;
            if let Some(now) = named(&meta).and_then(|by_device| by_device.get(&device)) {
                meta.size = now.size;
                meta.apparent = now.apparent;
                meta.links = now.links;
            }
            patched.push(name, meta);
        }
        patched.issues = saved.issues;
        patched
    }
}

/// The device of the folder at `path`; 0 where it cannot be asked.
fn device_of(path: &Path) -> u64 {
    libduscape::os::volume_id(path).unwrap_or(0)
}

impl Iterator for CachedScan<'_> {
    type Item = DirEntries;
    fn next(&mut self) -> Option<DirEntries> {
        if let Some(walking) = self.walking.as_mut() {
            return walking.next();
        }
        // Read ahead only while there can still be a subtree to walk. With no changes
        // each call decodes just the next saved directory.
        while self.saved.bytes.get(self.pos) == Some(&DIRECTORY)
            && (self.pending.is_empty()
                || !self.walk_whole.is_empty()
                || !self.fresh.is_empty()
                // Dropped descendants can occur anywhere later in the saved stream.
                || !self.dropped.is_empty())
        {
            if self.advance().is_none() {
                return self.restart();
            }
        }
        // An unmatched event may be a newly created directory or a file turned
        // into one. Its parent would still show the old kind or no row at all.
        // A fresh ancestor walk or removal already resolves all its descendants.
        if !self.walked_sharing.is_empty()
            || (self.note.is_some()
                && self
                    .fresh
                    .keys()
                    .chain(&self.walk_whole)
                    .any(|path| !path.ancestors().any(|p| self.dropped.contains(p))))
        {
            return self.restart();
        }
        let mut directory = match self.pending.pop_front()? {
            Pending::Fresh(listing) => *listing,
            Pending::Saved(path, range) => {
                let fields = Cursor {
                    bytes: &self.saved.bytes[range],
                    pos: 0,
                };
                self.linked.patch(decode_listing(path, fields)?)
            }
        };
        if let Some(note) = self.note.take() {
            directory.note(NOTE_CAUGHT_UP, None, note);
        }
        Some(directory)
    }
}

impl CachedScan<'_> {
    /// No directory has gone out while the walks were outstanding. Start a
    /// streaming scan when ownership is uncertain or a subtree outgrew the buffer.
    fn restart(&mut self) -> Option<DirEntries> {
        self.note.as_ref()?;
        self.start_over();
        self.walking.as_mut()?.next()
    }

    fn start_over(&mut self) {
        self.note = None;
        self.pending = VecDeque::new();
        self.saved.bytes = Vec::new();
        self.paths = Vec::new();
        self.branches = Branches::default();
        self.fresh = HashMap::new();
        self.walk_whole = HashSet::new();
        self.dropped = HashSet::new();
        self.linked = Linked::default();
        self.walked_sharing = HashMap::new();
        self.walking = Some((self.walker)(&self.root, 0));
    }
}

// --- where the files live ------------------------------------------------------------------

/// The cache directory: `~/Library/Caches/duscape` on macOS, `$XDG_CACHE_HOME/duscape` or
/// `~/.cache/duscape` elsewhere; `DUSCAPE_CACHE_DIR` overrides (the tests use it).
#[must_use]
pub fn directory() -> Option<PathBuf> {
    // A retained HOME or override can point at a directory writable by the invoking user.
    // Privileged scans do not need to trust that directory for either reading or writing.
    #[cfg(target_os = "macos")]
    if !cache_allowed(effective_user()) {
        return None;
    }
    if let Some(dir) = std::env::var_os("DUSCAPE_CACHE_DIR") {
        return Some(PathBuf::from(dir));
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Caches/duscape"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(dir) = std::env::var_os("XDG_CACHE_HOME") {
            return Some(PathBuf::from(dir).join("duscape"));
        }
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache/duscape"))
    }
}

#[cfg(any(target_os = "macos", test))]
fn cache_allowed(effective_user: u32) -> bool {
    effective_user != 0
}

/// Whether the log names too much of the saved scan for it to be worth bringing up to date.
#[must_use]
pub fn too_stale(changes: &Changes, header: &Header) -> bool {
    let named = (changes.listed.len() + changes.walked.len()) as f64;
    let root_whole = changes
        .walked
        .iter()
        .any(|path| path.as_os_str().is_empty());
    root_whole || named > (header.directories as f64 * RELIST_AT_MOST).max(64.0)
}

/// The note the root directory carries: where the tree came from.
#[must_use]
pub fn note(header: &Header, changes: &Changes, relisted: u64) -> String {
    let age = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |now| now.as_secs().saturating_sub(header.stamp.saved_at));
    format!(
        "read from the scan saved {} ago ({} folders); {relisted} listed again and {} walked again after {} events",
        age_words(age),
        header.directories,
        changes.walked.len(),
        changes.events,
    )
}

/// How long ago `saved_at` (seconds since the epoch) was, in words.
#[must_use]
pub fn age_words_ago(saved_at: u64) -> String {
    let age = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |now| now.as_secs().saturating_sub(saved_at));
    format!("{} ago", age_words(age))
}

fn age_words(seconds: u64) -> String {
    match seconds {
        s if s < 120 => format!("{s} s"),
        s if s < 7200 => format!("{} min", s / 60),
        s if s < 172_800 => format!("{} h", s / 3600),
        s => format!("{} days", s / 86400),
    }
}

mod sweep;
pub use sweep::{ROOM, Removed, clear, sweep};

#[cfg(test)]
mod tests;

/// Proofs run by the Kani model checker (`make verify`): over every input, not a sample.
#[cfg(kani)]
mod proofs {
    use super::*;

    /// Every number written reads back, and nothing after it is read.
    #[kani::proof]
    #[kani::unwind(12)]
    fn a_number_written_reads_back() {
        let value: u64 = kani::any();
        let mut out = Vec::with_capacity(11);
        put_varint(&mut out, value);
        let written = out.len();
        out.push(kani::any());
        let mut cursor = Cursor {
            bytes: &out,
            pos: 0,
        };
        assert_eq!(cursor.varint(), Some(value));
        assert_eq!(cursor.pos, written);
    }

    /// A damaged file's fields are refused, never read past their end: every 12 bytes, as the
    /// length and bytes a name is, and as a footer.
    #[kani::proof]
    #[kani::unwind(14)]
    fn no_damaged_field_is_read_past_its_end() {
        let fields: [u8; 12] = kani::any();
        let mut cursor = Cursor {
            bytes: &fields,
            pos: 0,
        };
        if let Some(bytes) = cursor.bytes() {
            assert!(bytes.len() < cursor.pos);
        }
        assert!(cursor.pos <= fields.len());
        let _ = decode_footer(&fields);
    }
}
