//! Zip archives seen as folders: `.zip` and the formats built on it — `.jar`, `.war`, `.apk`,
//! `.whl`, `.nupkg`… — whose index (the central directory) is at the end of the file, so one
//! read near the end lists every entry with its sizes, and no entry has to be unpacked to be
//! counted.
//!
//! The walk notes archives by name as it builds the tree ([`is_archive_name`]); after the tree
//! is on screen an idle pass reads their indexes ([`read_index`]) and each archive becomes a
//! folder of its entries (`FileTree::expand_archive`). A preview of an entry unpacks it in
//! memory on the previewer's thread ([`read_member`]), within limits. Nothing in an archive is
//! a path on disk: [`member_of`] finds the archive a path is inside, for a delete to refuse, a
//! rescan to go to the folder holding it, and Open to open the archive.
//!
//! Read here rather than with the `zip` crate: listing is the central directory and nothing
//! else, and unpacking for a preview is stored or deflated data, which `flate2` reads.

use ::std::ffi::{OsStr, OsString};
use ::std::fs::File;
use ::std::io::{self, BufReader, Read, Seek, SeekFrom};
use ::std::path::{Path, PathBuf};

/// The extensions of the archives shown as folders: zip and the package formats built on it.
/// Office documents and e-books are zips too, and left as the files people think of them as.
pub const EXTENSIONS: [&str; 17] = [
    "zip", "jar", "war", "ear", "aar", "apk", "apks", "xapk", "aab", "whl", "egg", "nupkg",
    "snupkg", "vsix", "xpi", "appx", "msix",
];

/// An index larger than this is not read. The directory streams in record order, and
/// separate name and component budgets bound what is retained.
const MAX_DIRECTORY: u64 = 256 * 1024 * 1024;
/// At most this many entries of one archive are listed; the rest are left out of its folder.
pub const MAX_MEMBERS: usize = 1_000_000;
/// An entry with more names than this in its path is left out, and [`Index::truncated`] says so.
/// A name in a zip may be 65,535 bytes, so 32,767 folders one in the other, and each entry's
/// path is walked from the archive's folder: 500 entries 2,000 deep took 9.7 s to expand on the
/// window's thread (2026-12-23). No archive meant to be unpacked comes near it: Linux takes no
/// path over 4096 bytes, which is 256 names of 15.
pub const MAX_DEPTH: usize = 256;
// Each component can become a distinct tree node. Charge shared prefixes too, so the
// budget is enforceable before building a tree or deduplicating names.
pub const MAX_COMPONENTS: usize = 128 * 1024;
const MAX_NAME_BYTES: usize = 16 * 1024 * 1024;

const END: u32 = 0x0605_4b50;
const ZIP64_LOCATOR: u32 = 0x0706_4b50;
const ZIP64_END: u32 = 0x0606_4b50;
/// When a prepended launcher shifted the locator's pointer, search up to 64 KiB of
/// extensible data before the locator, independently of the classic comment length.
const MAX_ZIP64_EXTENSION: usize = 64 * 1024;
const CENTRAL: u32 = 0x0201_4b50;
const LOCAL: u32 = 0x0403_4b50;

/// Whether a file of this name is an archive shown as a folder: by its extension
/// ([`EXTENSIONS`]), any case. Asked of every file the walk finds, so on the name's bytes.
#[must_use]
pub fn is_archive_name(name: &[u8]) -> bool {
    let Some(dot) = name.iter().rposition(|&byte| byte == b'.') else {
        return false;
    };
    let extension = &name[dot + 1..];
    if extension.is_empty() || extension.len() > 6 || dot == 0 {
        return false;
    }
    EXTENSIONS
        .iter()
        .any(|known| known.as_bytes().eq_ignore_ascii_case(extension))
}

/// One entry of an archive: its path inside it, its sizes, and how to unpack it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    /// Its path inside the archive, a name a component: `["META-INF", "MANIFEST.MF"]`.
    pub path: Vec<String>,
    /// Bytes it takes in the archive, and unpacked.
    pub compressed: u64,
    pub uncompressed: u64,
    /// 0 stored, 8 deflated; other methods are listed but not unpacked.
    pub method: u16,
    pub encrypted: bool,
    pub is_dir: bool,
    /// Where its local header is, from the start of the file.
    header: u64,
}

impl Member {
    /// A member as an index would list it, for tests elsewhere.
    #[doc(hidden)]
    #[must_use]
    pub fn for_test(path: &[&str], compressed: u64, is_dir: bool) -> Self {
        Self {
            path: path.iter().map(|name| (*name).to_string()).collect(),
            compressed,
            uncompressed: compressed,
            method: 0,
            encrypted: false,
            is_dir,
            header: 0,
        }
    }

    /// How it is kept, for a preview's description: `stored`, `deflated`, or the method.
    #[must_use]
    pub fn how(&self) -> String {
        match self.method {
            0 => "stored".to_string(),
            8 => "deflated".to_string(),
            9 => "deflate64".to_string(),
            12 => "bzip2".to_string(),
            14 => "LZMA".to_string(),
            93 => "zstd".to_string(),
            95 => "xz".to_string(),
            other => format!("method {other}"),
        }
    }
}

/// Compare the backing file at use with the handle that supplied the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub(crate) id: (u64, u64),
    pub(crate) len: u64,
    pub(crate) allocated: Option<u64>,
    modified: Option<std::time::SystemTime>,
}

impl Stamp {
    pub(crate) fn of(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        };
        #[cfg(windows)]
        let id = crate::os::open_file_id(file)?;
        // The Linux ext4 and XFS walkers use the file's allocated block count.
        // Other walkers may use logical bytes or filesystem-specific accounting.
        #[cfg(target_os = "linux")]
        let allocated = rustix::fs::fstatfs(file)
            .ok()
            .filter(|fs| matches!(fs.f_type, 0xef53 | 0x5846_5342))
            .map(|_| crate::os::size_on_disk_fast(&metadata));
        #[cfg(not(target_os = "linux"))]
        let allocated = None;
        Ok(Self {
            id,
            len: metadata.len(),
            allocated,
            modified: metadata.modified().ok(),
        })
    }
}

/// What a failed index read tells the viewer about the old listing.
#[derive(Clone, Copy, Debug)]
pub enum FailedRead {
    /// The path disappeared, became a directory, or changed during the read.
    Changed,
    /// An ordinary file with a bad or unsupported index. Compare with the scan.
    Invalid(Stamp),
    /// No reliable comparison is available. Repeating the scan could loop forever.
    Unavailable,
}

/// An archive's entries, as its index lists them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Index {
    pub members: Vec<Member>,
    /// Some entries were omitted due to the count, depth, or total name budgets.
    pub truncated: bool,
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

fn invalid(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.to_string())
}

fn read_at(file: &mut File, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![0; len];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Where the central directory is and how many entries it holds, from the end of the file —
/// the end record, or Zip64's for an archive past 4 GiB or 65,535 entries — and how far the
/// offsets it gives are off: data before the archive (a self-extracting stub) shifts it all.
fn directory(file: &mut File, len: u64) -> io::Result<(u64, u64, u64, u64)> {
    const END_SIZE: u64 = 22;
    const LOCATOR: usize = 20;
    if len < END_SIZE {
        return Err(invalid("too short for a zip"));
    }
    // Keep the preceding Zip64 locator in the same read even with a maximum-length
    // comment. The classic end record must still be within the original search window.
    let tail_len = len.min(LOCATOR as u64 + END_SIZE + u64::from(u16::MAX));
    let tail_start = len - tail_len;
    let tail = read_at(file, tail_start, tail_len as usize)?;
    let at = (0..=tail.len() - END_SIZE as usize)
        .rev()
        .take(usize::from(u16::MAX) + 1)
        .find(|&at| {
            u32_at(&tail, at) == Some(END)
                && u16_at(&tail, at + 20)
                    .is_some_and(|comment| at + END_SIZE as usize + comment as usize <= tail.len())
        })
        .ok_or_else(|| invalid("no zip index at its end"))?;
    let end_offset = tail_start + at as u64;
    let mut entries = u64::from(u16_at(&tail, at + 10).unwrap_or(0));
    let mut size = u64::from(u32_at(&tail, at + 12).unwrap_or(0));
    let mut offset = u64::from(u32_at(&tail, at + 16).unwrap_or(0));
    let mut directory_end = end_offset;
    // A streaming writer can use Zip64 before it knows that the classic counts
    // will fit. Only trust a locator whose record ends exactly where it begins,
    // since an ordinary entry's comment can also end in locator-like bytes.
    if let Some(locator) = at.checked_sub(LOCATOR)
        && u32_at(&tail, locator) == Some(ZIP64_LOCATOR)
        && let Some(record_offset) = u64_at(&tail, locator + 8)
        && let Some(span) = (tail_start + locator as u64).checked_sub(record_offset)
        && span >= 56
    {
        let locator_offset = tail_start + locator as u64;
        let valid = |record: &[u8], at: u64| {
            u32_at(record, 0) == Some(ZIP64_END)
                && u64_at(record, 4) == Some(locator_offset - at - 12)
        };
        let record = read_at(file, record_offset, 56)?;
        let found = if valid(&record, record_offset) {
            Some((record_offset, record))
        } else {
            // A launcher prepended after writing the ZIP shifts even the locator's
            // pointer. Reuse the tail when it covers the search. A long comment
            // can leave the whole Zip64 record before the start of that read.
            let window = span.min((56 + MAX_ZIP64_EXTENSION) as u64) as usize;
            let start = locator_offset - window as u64;
            let earlier;
            let bytes = if locator >= window {
                &tail[locator - window..locator]
            } else {
                earlier = read_at(file, start, window)?;
                &earlier[..]
            };
            // Require the directory and the locator to imply exactly the same shift.
            bytes
                .windows(56)
                .enumerate()
                .rev()
                .find_map(|(index, record)| {
                    let at = start + index as u64;
                    (valid(record, at)
                        && u64_at(record, 40).and_then(|len| len.checked_add(u64_at(record, 48)?))
                            == Some(record_offset))
                    .then(|| (at, record.to_vec()))
                })
        };
        if let Some((physical, record)) = found {
            entries = u64_at(&record, 32).unwrap_or(entries);
            size = u64_at(&record, 40).unwrap_or(size);
            offset = u64_at(&record, 48).unwrap_or(offset);
            directory_end = physical;
        }
    }
    // The directory ends where the end records begin; where it says it starts plus its size
    // falls short of that, everything was shifted by what came before the archive.
    let shift = directory_end.saturating_sub(offset.saturating_add(size));
    if offset.saturating_add(shift).saturating_add(size) > len {
        return Err(invalid("zip index past the end of the file"));
    }
    if size > MAX_DIRECTORY {
        return Err(invalid("zip index too large to read"));
    }
    Ok((offset + shift, size, entries, shift))
}

/// Read the index of the archive at `path`: every entry, with its sizes.
pub fn read_index(path: &Path) -> io::Result<Index> {
    index_from(&mut crate::os::open_archive(path)?)
}

pub(crate) fn index_from(file: &mut File) -> io::Result<Index> {
    let len = file.metadata()?.len();
    let (offset, size, entries, shift) = directory(file, len)?;
    file.seek(SeekFrom::Start(offset))?;
    parse_directory(
        BufReader::new(file.take(size)),
        size,
        entries,
        shift,
        MAX_MEMBERS,
    )
}

#[cfg(test)]
fn parse_index(bytes: &[u8], entries: u64, shift: u64, limit: usize) -> io::Result<Index> {
    parse_directory(bytes, bytes.len() as u64, entries, shift, limit)
}

fn parse_directory(
    reader: impl Read,
    size: u64,
    entries: u64,
    shift: u64,
    limit: usize,
) -> io::Result<Index> {
    let mut reader = reader.take(size);
    let mut index = Index::default();
    let mut header_bytes = [0; 46];
    let mut fields = Vec::new();
    let mut components = 0;
    let mut name_bytes = 0;
    for _ in 0..entries.min(limit as u64) {
        reader
            .read_exact(&mut header_bytes)
            .map_err(|_| invalid("truncated zip index entry"))?;
        if u32_at(&header_bytes, 0) != Some(CENTRAL) {
            return Err(invalid("missing or malformed zip index entry"));
        }
        let field = |offset| u16_at(&header_bytes, offset).unwrap_or(0);
        let flags = field(8);
        let method = field(10);
        let mut compressed = u64::from(u32_at(&header_bytes, 20).unwrap_or(0));
        let mut uncompressed = u64::from(u32_at(&header_bytes, 24).unwrap_or(0));
        let (name_len, extra_len, comment_len) =
            (field(28) as usize, field(30) as usize, field(32) as usize);
        let mut header = u64::from(u32_at(&header_bytes, 42).unwrap_or(0));
        fields.resize(name_len + extra_len + comment_len, 0);
        reader
            .read_exact(&mut fields)
            .map_err(|_| invalid("truncated zip index entry"))?;
        let (name, rest) = fields.split_at(name_len);
        zip64_sizes(
            &rest[..extra_len],
            &mut uncompressed,
            &mut compressed,
            &mut header,
        )?;
        let text = name_text(name, flags & 0x0800 != 0);
        let is_dir = text.ends_with('/') || text.ends_with('\\');
        if text
            .split(['/', '\\'])
            .filter(|part| !matches!(*part, "" | "."))
            .take(MAX_DEPTH + 1)
            .count()
            > MAX_DEPTH
        {
            index.truncated = true;
            continue;
        }
        let Some(path) = member_path(&text) else {
            continue;
        };
        components += path.len();
        name_bytes += text.len();
        if components > MAX_COMPONENTS || name_bytes > MAX_NAME_BYTES {
            index.truncated = true;
            return Ok(index);
        }
        index.members.push(Member {
            path,
            compressed,
            uncompressed,
            method,
            encrypted: flags & 1 != 0,
            is_dir,
            header: header.saturating_add(shift),
        });
    }
    // A central-directory digital signature, if present, consumes all remaining bytes.
    if entries > limit as u64 {
        index.truncated = true;
    } else if reader.limit() != 0 {
        let mut signature = [0; 6];
        reader
            .read_exact(&mut signature)
            .map_err(|_| invalid("zip index entry count or size mismatch"))?;
        let length = u64::from(u16_at(&signature, 4).unwrap_or(0));
        if u32_at(&signature, 0) != Some(0x0505_4b50)
            || length != reader.limit()
            || io::copy(&mut reader, &mut io::sink())? != length
        {
            return Err(invalid("zip index entry count or size mismatch"));
        }
    }
    Ok(index)
}

/// Zip64's extra field (id 1): the full sizes and offset, those of them that did not fit, in
/// that order.
fn zip64_sizes(
    extra: &[u8],
    uncompressed: &mut u64,
    compressed: &mut u64,
    header: &mut u64,
) -> io::Result<()> {
    let mut at = 0;
    let required =
        *uncompressed == 0xFFFF_FFFF || *compressed == 0xFFFF_FFFF || *header == 0xFFFF_FFFF;
    let mut found = false;
    while at < extra.len() {
        let id = u16_at(extra, at).ok_or_else(|| invalid("truncated zip extra field"))?;
        let len = u16_at(extra, at + 2).ok_or_else(|| invalid("truncated zip extra field"))?;
        let data = extra
            .get(at + 4..at + 4 + len as usize)
            .ok_or_else(|| invalid("truncated zip extra field"))?;
        if id == 1 && !found {
            let mut field = 0;
            for value in [&mut *uncompressed, &mut *compressed, &mut *header] {
                if *value == 0xFFFF_FFFF {
                    *value = u64_at(data, field)
                        .ok_or_else(|| invalid("missing Zip64 size or offset"))?;
                    field += 8;
                }
            }
            found = true;
        }
        at += 4 + len as usize;
    }
    if required && !found {
        return Err(invalid("missing Zip64 extra field"));
    }
    Ok(())
}

/// An entry's name as the names of the folders it is in and its own, or `None` for a name that
/// has no place inside the archive's folder: one going up (`..`), or with a part that is no plain
/// name here — `C:` on Windows, which a path joined onto the archive's takes for the drive, so a
/// delete, a rescan or a preview of the entry would reach the drive. Such an entry is left out.
fn member_path(text: &str) -> Option<Vec<String>> {
    let mut path = Vec::new();
    for part in text.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return None,
            part => {
                let mut components = Path::new(part).components();
                match (components.next(), components.next()) {
                    (Some(::std::path::Component::Normal(_)), None) => path.push(part.to_string()),
                    _ => return None,
                }
            }
        }
    }
    (!path.is_empty()).then_some(path)
}

/// An entry's name as text: UTF-8 where the archive says so (or the bytes are), else the
/// IBM PC's code page 437, which zip names were in before.
fn name_text(name: &[u8], utf8: bool) -> String {
    /// Code page 437's upper half, 0x80 up, one `char` a byte: a table, not a string
    /// decoded on every call (and a proof over it would unwind the decoding 128 times).
    const HIGH: [char; 128] = [
        'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', 'É', 'æ',
        'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', 'á', 'í', 'ó', 'ú',
        'ñ', 'Ñ', 'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»', '░', '▒', '▓', '│', '┤', '╡',
        '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐', '└', '┴', '┬', '├', '─', '┼', '╞', '╟',
        '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧', '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘',
        '┌', '█', '▄', '▌', '▐', '▀', 'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ',
        '∞', 'φ', 'ε', '∩', '≡', '±', '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²',
        '■', '\u{a0}',
    ];
    if utf8 || ::std::str::from_utf8(name).is_ok() {
        return String::from_utf8_lossy(name).into_owned();
    }
    name.iter()
        .map(|&byte| {
            if byte < 0x80 {
                byte as char
            } else {
                HIGH[usize::from(byte - 0x80)]
            }
        })
        .collect()
}

/// The archive `path` is inside, and its path in there, if it is in one: the nearest file above
/// it on disk that is named as an archive ([`is_archive_name`]). `None` for a path that is on
/// disk itself, or under a folder, or under a file that is no archive. Nothing is asked of the
/// disk unless a folder above the path is named as an archive — a delete's check runs on the
/// window's thread over every marked entry — and then a stat or two.
#[must_use]
pub fn member_of(path: &Path) -> Option<(PathBuf, Vec<OsString>)> {
    let named_above = path
        .parent()?
        .components()
        .any(|part| is_archive_name(part.as_os_str().as_encoded_bytes()));
    if !named_above || ::std::fs::symlink_metadata(path).is_ok() {
        return None;
    }
    let mut inner: Vec<OsString> = vec![path.file_name()?.to_os_string()];
    let mut above = path.parent()?;
    loop {
        match ::std::fs::symlink_metadata(above) {
            Ok(meta) if meta.is_file() => {
                let named = above
                    .file_name()
                    .is_some_and(|name| is_archive_name(name.as_encoded_bytes()));
                inner.reverse();
                return named.then(|| (above.to_path_buf(), inner));
            }
            Ok(_) => return None,
            Err(_) => {
                inner.push(above.file_name()?.to_os_string());
                above = above.parent()?;
            }
        }
    }
}

/// The archive `path` is, or is inside: what is on disk for it.
#[must_use]
pub fn archive_of(path: &Path) -> Option<PathBuf> {
    if let Ok(meta) = ::std::fs::symlink_metadata(path) {
        let named = path
            .file_name()
            .is_some_and(|name| is_archive_name(name.as_encoded_bytes()));
        return (meta.is_file() && named).then(|| path.to_path_buf());
    }
    member_of(path).map(|(archive, _)| archive)
}

/// What on disk stands for `path`: the archive it is inside, or itself — for Open and Show in
/// the file manager, which have no way into an archive.
#[must_use]
pub fn on_disk(path: &Path) -> PathBuf {
    member_of(path).map_or_else(|| path.to_path_buf(), |(archive, _)| archive)
}

/// The start of an entry, up to `limit` bytes unpacked, and the entry: for a preview, on the
/// previewer's thread. Stored and deflated entries unpack; an encrypted one, or one packed
/// another way, is an error saying so.
pub fn read_member(
    archive: &Path,
    inner: &[OsString],
    limit: u64,
) -> io::Result<(Vec<u8>, Member)> {
    read_member_capped(crate::os::open_archive(archive)?, inner, limit, None)
}

/// An entry unpacked whole, up to `max_uncompressed` bytes: for an archive's picture, on the
/// previewer's thread. An entry whose uncompressed size or unpacked stream exceeds the limit
/// fails before taking memory.
pub fn read_member_whole(
    archive: &Path,
    inner: &[OsString],
    max_uncompressed: u64,
) -> io::Result<(Vec<u8>, Member)> {
    read_member_capped(
        crate::os::open_archive(archive)?,
        inner,
        max_uncompressed.saturating_add(1),
        Some(max_uncompressed),
    )
}

pub(crate) fn read_member_capped(
    mut file: File,
    inner: &[OsString],
    limit: u64,
    max_uncompressed: Option<u64>,
) -> io::Result<(Vec<u8>, Member)> {
    let index = index_from(&mut file)?;
    let wanted: Vec<String> = inner
        .iter()
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    let member = index
        .members
        .into_iter()
        .find(|member| !member.is_dir && member.path == wanted)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not in the archive"))?;
    if let Some(max) = max_uncompressed
        && member.uncompressed > max
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "too large to unpack from an archive for a preview",
        ));
    }
    if member.encrypted {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "encrypted"));
    }
    let local = read_at(&mut file, member.header, 30)?;
    if u32_at(&local, 0) != Some(LOCAL) {
        return Err(invalid("no entry where the index says"));
    }
    let skip = 30
        + u64::from(u16_at(&local, 26).unwrap_or(0))
        + u64::from(u16_at(&local, 28).unwrap_or(0));
    file.seek(SeekFrom::Start(member.header.saturating_add(skip)))?;
    let packed = (&mut file).take(member.compressed);
    let mut bytes = Vec::new();
    match member.method {
        0 => packed.take(limit).read_to_end(&mut bytes)?,
        8 => flate2::read::DeflateDecoder::new(packed)
            .take(limit)
            .read_to_end(&mut bytes)?,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("packed with {}", member.how()),
            ));
        }
    };
    if let Some(max) = max_uncompressed
        && bytes.len() as u64 > max
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "too large to unpack from an archive for a preview",
        ));
    }
    Ok((bytes, member))
}

/// A zip of `entries` (name, bytes), stored, for tests elsewhere: what a test of the scan, the
/// preview or a delete makes an archive of.
#[doc(hidden)]
#[must_use]
pub fn stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let header = out.len() as u32;
        let sizes = (data.len() as u32).to_le_bytes();
        let name_len = (name.len() as u16).to_le_bytes();
        out.extend_from_slice(&LOCAL.to_le_bytes());
        out.extend_from_slice(&[20, 0, 0, 0x08, 0, 0]);
        out.extend_from_slice(&[0; 8]);
        out.extend_from_slice(&sizes);
        out.extend_from_slice(&sizes);
        out.extend_from_slice(&name_len);
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        central.extend_from_slice(&CENTRAL.to_le_bytes());
        central.extend_from_slice(&[20, 0, 20, 0, 0, 0x08, 0, 0]);
        central.extend_from_slice(&[0; 8]);
        central.extend_from_slice(&sizes);
        central.extend_from_slice(&sizes);
        central.extend_from_slice(&name_len);
        central.extend_from_slice(&[0; 12]);
        central.extend_from_slice(&header.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&END.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    out
}

/// The name of the archive file at `path`, for descriptions.
#[must_use]
pub fn display_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(OsStr::new(""))
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod properties {
    //! Sampled properties (`proptest`, `docs/verification.md`) of the index parser and the
    //! member path: a proof of these ran the model checker for hours, the symbolic strings
    //! of `name_text` and the path's splitting being past what it finishes. So every byte
    //! string of a few hundred bytes is not checked; hundreds of random ones are.
    use proptest::prelude::*;

    use super::{member_path, name_text, parse_index};

    proptest! {
        /// Every byte string becomes a name without a panic, one character a byte as code
        /// page 437, and as UTF-8 at least one character for every byte that is text.
        #[test]
        fn no_name_makes_the_text_panic(name in proptest::collection::vec(any::<u8>(), 0..32), utf8: bool) {
            let text = name_text(&name, utf8);
            if !utf8 && ::std::str::from_utf8(&name).is_err() {
                prop_assert_eq!(text.chars().count(), name.len());
            }
            if name.is_ascii() {
                prop_assert_eq!(text.as_bytes(), &name[..]);
            }
        }

        /// A member's path has no empty part, no `.`, no `..` and no separator: nothing a
        /// join could take outside the archive's folder.
        #[test]
        fn a_member_path_has_no_way_up(text in "[a-z./\\:]{0,12}") {
            if let Some(path) = member_path(&text) {
                prop_assert!(!path.is_empty());
                for part in &path {
                    prop_assert!(!part.is_empty());
                    prop_assert_ne!(part, ".");
                    prop_assert_ne!(part, "..");
                    prop_assert!(!part.contains(['/', '\\']));
                }
            }
        }

        /// The index parser returns an index or an error on every byte string: a member's
        /// path is never empty and its header offset never below the shift.
        #[test]
        fn no_central_directory_makes_the_parser_panic(
            bytes in proptest::collection::vec(any::<u8>(), 0..160),
            entries in 0u64..4,
            shift: u64,
            limit in 0usize..4,
        ) {
            if let Ok(index) = parse_index(&bytes, entries, shift, limit) {
                prop_assert!(index.members.len() <= limit.min(3));
                for member in &index.members {
                    prop_assert!(!member.path.is_empty());
                    prop_assert!(member.header >= shift);
                }
            }
        }

        /// A central directory of entries with random names: every entry is parsed, and
        /// every name that is a plain path is a member.
        #[test]
        fn a_directory_of_random_names_parses(names in proptest::collection::vec("[a-z/]{1,8}", 1..4)) {
            let mut bytes = Vec::new();
            for name in &names {
                bytes.extend_from_slice(&super::CENTRAL.to_le_bytes());
                bytes.extend_from_slice(&[0; 24]);
                bytes.extend_from_slice(&(name.len() as u16).to_le_bytes());
                bytes.extend_from_slice(&[0; 16]);
                bytes.extend_from_slice(name.as_bytes());
            }
            let index = parse_index(&bytes, names.len() as u64, 0, 8).unwrap();
            let plain = names.iter().filter(|name| member_path(name).is_some()).count();
            prop_assert_eq!(index.members.len(), plain);
        }
    }
}

/// Proofs run by the Kani model checker (`make verify`): over every byte string of the
/// length given, not a sample. The index parser and the member path are sampled instead
/// (`properties` above): their strings are past what the checker finishes.
#[cfg(kani)]
mod proofs {
    use super::zip64_sizes;

    /// Every extra field of up to 24 bytes, whatever the sizes it is to complete.
    #[kani::proof]
    #[kani::unwind(8)]
    fn no_extra_field_makes_zip64_panic() {
        let extra: [u8; 24] = kani::any();
        let mut uncompressed: u64 = kani::any();
        let mut compressed: u64 = kani::any();
        let mut header: u64 = kani::any();
        let _ = zip64_sizes(&extra, &mut uncompressed, &mut compressed, &mut header);
    }
}
