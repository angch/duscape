//! NTFS's own files, sized from their master file table records.
//!
//! `$MFT`, `$LogFile`, `$Bitmap` and the rest occupy real clusters, but no directory lists them, so
//! a walk cannot count them. On one `C:\` they came to 2.9 GiB, `$MFT` alone 2.7 GiB. Several
//! cannot even be opened by name, backup privilege or not, but every one has a record in the MFT,
//! and `FSCTL_GET_NTFS_FILE_RECORD` returns it to an administrator. This module reads what a
//! record says about allocation; fetching records is the Windows walker's business.
//!
//! Only the parsing lives here, and it is plain byte handling, so it compiles and is tested on
//! every platform.

pub use libduscape::metafiles::{EXTEND, ROOT_METAFILES, is_metafile_path, is_root_metafile};

/// One 64-bit identity for a file from its 128-bit id (`low` is the NTFS file reference; `high`
/// is zero on NTFS and meaningful on ReFS) and the volume's serial, so that ids from two
/// volumes cannot collide. The walk and the table read must fold alike, since a rescan through
/// the kernel is grafted into a tree read from the table.
#[must_use]
pub fn fold_file_id(low: u64, high: u64, volume: u64) -> u64 {
    low ^ high.rotate_left(32) ^ volume.rotate_left(48)
}

/// The record-number half of a file reference; the top 16 bits are a sequence number.
#[must_use]
pub fn record_number(file_reference: u64) -> u64 {
    file_reference & 0x0000_FFFF_FFFF_FFFF
}

/// What one record says.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Record {
    /// Clusters this record's non-resident attributes occupy on disk, from their run lists.
    ///
    /// Not the attributes' allocated-size fields: those give the extent, holes included, and a
    /// sparse flag is not always there to say so. `$BadClus:$Bad` spans the whole volume and
    /// occupies only its bad clusters; read from its allocated size, it came to 460 GiB on a
    /// 457 GiB volume. A run list says which ranges have clusters behind them, so holes, sparse
    /// ranges and compression's savings all fall out of it. Resident attributes sit inside the
    /// record, so are part of `$MFT`'s own clusters and are not counted again.
    pub clusters: u64,
    /// Other records holding more of this file's attributes, from its attribute list.
    pub extensions: Vec<u64>,
    /// The attribute list was itself too large to be resident, so `extensions` may be short.
    pub incomplete: bool,
}

const ATTRIBUTE_LIST: u32 = 0x20;
const END: u32 = 0xFFFF_FFFF;

/// One run of a non-resident attribute: the cluster it starts at on the volume, or `None` for
/// a hole, and how many clusters it covers.
pub type Run = (Option<u64>, u64);

/// A run list (NTFS "mapping pairs"), decoded a run at a time and nothing allocated: every
/// attribute of every record is gone through when a whole table is read.
///
/// Each run is a header byte whose low nibble is the size of the run's length and whose high
/// nibble is the size of its starting cluster — a signed number relative to the previous run's
/// start, so a file can be laid out backwards. A run with no starting cluster is a hole. The
/// list ends at a zero header, or at the first run that makes no sense: a number wider than
/// eight bytes, one past the end, a cluster below zero.
#[derive(Clone)]
pub(crate) struct Runs<'a> {
    left: &'a [u8],
    lcn: i64,
}

impl<'a> Runs<'a> {
    pub fn new(list: &'a [u8]) -> Self {
        Self { left: list, lcn: 0 }
    }
}

impl Iterator for Runs<'_> {
    type Item = Run;

    fn next(&mut self) -> Option<Run> {
        let (&header, rest) = ::std::mem::take(&mut self.left).split_first()?;
        let length_size = usize::from(header & 0x0F);
        let offset_size = usize::from(header >> 4);
        if header == 0 || length_size > 8 || offset_size > 8 {
            return None;
        }
        let (length, rest) = rest.split_at_checked(length_size)?;
        let (offset, rest) = rest.split_at_checked(offset_size)?;
        let length = length
            .iter()
            .rev()
            .fold(0u64, |value, &byte| (value << 8) | u64::from(byte));
        let start = if offset.is_empty() {
            None
        } else {
            self.lcn = self.lcn.saturating_add(run_offset(offset));
            Some(u64::try_from(self.lcn).ok()?)
        };
        self.left = rest;
        Some((start, length))
    }
}

/// Clusters with disk space behind them in a run list: every run that is not a hole, summed
/// saturating.
pub(crate) fn occupied_clusters(runs: &[u8]) -> u64 {
    Runs::new(runs)
        .filter(|(start, _)| start.is_some())
        .fold(0, |sum: u64, (_, length)| sum.saturating_add(length))
}

/// A run's starting cluster relative to the last run's: `bytes` little-endian, signed in its
/// own width (one to eight bytes).
fn run_offset(bytes: &[u8]) -> i64 {
    let mut offset = bytes
        .iter()
        .rev()
        .fold(0i64, |value, &byte| (value << 8) | i64::from(byte));
    let bits = bytes.len() * 8;
    if bits < 64 && offset & (1i64 << (bits - 1)) != 0 {
        offset -= 1i64 << bits;
    }
    offset
}

pub(crate) fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

pub(crate) fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

pub(crate) fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// Undo the update sequence: NTFS stores a check value in the last two bytes of every 512-byte
/// sector of a record and keeps the real bytes in an array in the header.
///
/// A record that already has them restored is left as it is. Where a sector ends in the check
/// value it is replaced by the saved bytes; where the saved bytes are already there, replacing
/// them with themselves changes nothing. So this is right whether or not the caller's copy was
/// fixed up.
pub(crate) fn apply_fixups(record: &mut [u8]) -> Option<()> {
    let array = usize::from(u16_at(record, 0x04)?);
    let count = usize::from(u16_at(record, 0x06)?);
    if count == 0 {
        return Some(());
    }
    let check = u16_at(record, array)?;
    for sector in 1..count {
        let end = sector * 512 - 2;
        let saved = u16_at(record, array + sector * 2)?;
        if end + 2 > record.len() {
            break;
        }
        if u16_at(record, end)? == check {
            record[end..end + 2].copy_from_slice(&saved.to_le_bytes());
        }
    }
    Some(())
}

/// One attribute of a file record, header and all.
pub(crate) struct Attribute<'r> {
    pub kind: u32,
    /// At least the 0x18 bytes of the shortest header.
    bytes: &'r [u8],
}

impl<'r> Attribute<'r> {
    /// Whether it is one of the file's named streams or indexes (`:Zone.Identifier`, `$I30`).
    pub fn is_named(&self) -> bool {
        self.bytes[9] != 0
    }

    pub fn flags(&self) -> u16 {
        u16::from_le_bytes([self.bytes[0x0C], self.bytes[0x0D]])
    }

    pub fn is_resident(&self) -> bool {
        self.bytes[8] == 0
    }

    /// A resident attribute's value, if it is inside it.
    pub fn value(&self) -> Option<&'r [u8]> {
        let length = u32_at(self.bytes, 0x10)? as usize;
        let offset = usize::from(u16_at(self.bytes, 0x14)?);
        self.bytes.get(offset..)?.get(..length)
    }

    /// What a non-resident attribute says of itself; `None` for one too short to say it.
    pub fn mapping(&self) -> Option<Mapping<'r>> {
        if self.bytes.len() < 0x40 {
            return None;
        }
        Some(Mapping {
            lowest_vcn: u64_at(self.bytes, 0x10)?,
            allocated: u64_at(self.bytes, 0x28)?,
            length: u64_at(self.bytes, 0x30)?,
            compressed: u64_at(self.bytes, 0x40),
            runs: self.bytes.get(usize::from(u16_at(self.bytes, 0x20)?)..),
        })
    }
}

/// A non-resident attribute, or the piece of one a record holds.
pub(crate) struct Mapping<'r> {
    /// The cluster of the attribute this piece starts at; its sizes are said where it is zero.
    pub lowest_vcn: u64,
    pub allocated: u64,
    pub length: u64,
    /// What a compressed or sparse one occupies, where it is long enough to say.
    pub compressed: Option<u64>,
    /// Its run list; `None` where it would start past the attribute's end.
    pub runs: Option<&'r [u8]>,
}

/// The attributes of a file record whose fixups are undone, up to the first that does not fit.
pub(crate) fn attributes(record: &[u8]) -> Option<impl Iterator<Item = Attribute<'_>>> {
    let used = (u32_at(record, 0x18)? as usize).min(record.len());
    let first = usize::from(u16_at(record, 0x14)?);
    let mut left = record[..used].get(first..).unwrap_or(&[]);
    Some(::std::iter::from_fn(move || {
        let kind = u32_at(left, 0)?;
        let length = u32_at(left, 4)? as usize;
        if kind == END || length < 0x18 {
            return None;
        }
        let (bytes, rest) = left.split_at_checked(length)?;
        left = rest;
        Some(Attribute { kind, bytes })
    }))
}

/// Read one file record, as `FSCTL_GET_NTFS_FILE_RECORD` returns it.
///
/// `None` for anything that is not an in-use `FILE` record, or that runs off its own end.
#[must_use]
pub fn parse_record(record: &[u8]) -> Option<Record> {
    if record.get(0..4)? != b"FILE" {
        return None;
    }
    let mut record = record.to_vec();
    apply_fixups(&mut record)?;
    let flags = u16_at(&record, 0x16)?;
    if flags & 0x0001 == 0 {
        return None;
    }
    let own_number = u64::from(u32_at(&record, 0x2C)?);

    let mut parsed = Record::default();
    for attribute in attributes(&record)? {
        if attribute.is_resident() {
            if attribute.kind == ATTRIBUTE_LIST {
                read_attribute_list(attribute.value()?, own_number, &mut parsed.extensions);
            }
        } else if let Some(mapping) = attribute.mapping() {
            // Every piece of a fragmented attribute carries the runs it maps, so each piece is
            // counted, wherever it lives, and none is counted twice.
            parsed.clusters = parsed
                .clusters
                .saturating_add(occupied_clusters(mapping.runs?));
            if attribute.kind == ATTRIBUTE_LIST {
                parsed.incomplete = true;
            }
        }
    }
    Some(parsed)
}

/// The records other than `own` that an attribute list points into.
fn read_attribute_list(list: &[u8], own: u64, extensions: &mut Vec<u64>) {
    let mut at = 0;
    while at + 0x1A <= list.len() {
        let Some(length) = u16_at(list, at + 4).map(usize::from) else {
            break;
        };
        if length == 0 {
            break;
        }
        if let Some(reference) = u64_at(list, at + 0x10) {
            let number = record_number(reference);
            if number != own && !extensions.contains(&number) {
                extensions.push(number);
            }
        }
        at += length;
    }
}

#[cfg(test)]
mod tests;

/// Proofs run by the Kani model checker (`make verify`): over every byte string of the
/// length given, not a sample. What an NTFS volume hands the parser is untrusted
/// (`docs/security.md`), so the property is that no input makes it panic; a record is taken
/// in its parts, since whole (1 KiB, at least 112 bytes to reach a run list) none finished.
#[cfg(kani)]
mod proofs {
    use super::{Runs, attributes, read_attribute_list, run_offset};

    /// Every run list of up to 6 bytes (one to three runs, a run's offset up to five bytes
    /// wide): no run is made of nothing, so the walk ends, and none starts below zero.
    #[kani::proof]
    #[kani::unwind(8)]
    fn a_run_list_ends_and_never_panics() {
        let list: [u8; 6] = kani::any();
        let mut runs = Runs::new(&list);
        let mut left = list.len();
        while let Some((start, _)) = runs.next() {
            assert!(runs.left.len() < left);
            left = runs.left.len();
            assert!(start.is_none_or(|start| i64::try_from(start).is_ok()));
        }
        assert!(runs.next().is_none(), "ended is ended");
    }

    /// A run's offset is its bytes sign-extended, at every width.
    #[kani::proof]
    #[kani::unwind(9)]
    fn a_run_offset_is_sign_extended() {
        let bytes: [u8; 8] = kani::any();
        let width: usize = kani::any();
        kani::assume((1..=8).contains(&width));
        let shift = 64 - 8 * width as u32;
        assert_eq!(
            run_offset(&bytes[..width]),
            i64::from_le_bytes(bytes) << shift >> shift
        );
    }

    /// No record makes the attribute walk panic or run on, and what every attribute says of
    /// itself can be asked of it. 40 bytes of attributes after a short header: one attribute
    /// with room for a value, or a last one cut short.
    #[kani::proof]
    #[kani::unwind(4)]
    fn no_attribute_makes_the_parser_panic() {
        let mut record = [0u8; 72];
        let header: [u8; 8] = kani::any();
        record[0x14..0x1C].copy_from_slice(&header);
        let body: [u8; 40] = kani::any();
        record[32..].copy_from_slice(&body);
        kani::assume(record[0x14] >= 32);
        let Some(walk) = attributes(&record) else {
            return;
        };
        for attribute in walk {
            let _ = (attribute.is_named(), attribute.flags());
            if attribute.is_resident() {
                let _ = attribute.value();
            }
        }
    }

    /// No non-resident attribute makes what it says of itself panic, at every length from one
    /// too short to say it to one with room for eight bytes of runs.
    #[kani::proof]
    #[kani::unwind(2)]
    fn no_mapping_makes_the_parser_panic() {
        let bytes: [u8; 0x50] = kani::any();
        let length: usize = kani::any();
        kani::assume((0x18..=0x50).contains(&length));
        let attribute = super::Attribute {
            kind: 0x80,
            bytes: &bytes[..length],
        };
        let mapping = attribute.mapping();
        assert_eq!(mapping.is_some(), length >= 0x40);
        if let Some(mapping) = mapping {
            assert_eq!(mapping.compressed.is_some(), length >= 0x48);
        }
    }

    /// No attribute list makes its walk panic or run on. One entry and a step past it: with
    /// room for two, the list of extensions made it too large to finish.
    #[kani::proof]
    #[kani::unwind(3)]
    fn no_attribute_list_makes_the_parser_panic() {
        let list: [u8; 0x1B] = kani::any();
        // An entry of no length ends the walk; one of one byte would start a second.
        kani::assume(list[4] >= 2 || list[5] == 0 && list[4] == 0);
        let mut extensions = Vec::with_capacity(4);
        read_attribute_list(&list, kani::any(), &mut extensions);
        assert!(extensions.len() <= 1);
    }
}

/// Sampled, not proved: a symbolic index over two sectors did not finish in five minutes.
#[cfg(test)]
mod properties {
    use super::apply_fixups;
    use proptest::prelude::*;

    proptest! {
        /// No update sequence makes undoing it panic, wherever it says its array is, and only
        /// the sectors' last two bytes are ever changed.
        #[test]
        fn undoing_the_fixups_touches_the_sectors_ends_alone(
            array in prop_oneof![0..64u16, 1000..1040u16, any::<u16>()],
            count in prop_oneof![0..5u16, any::<u16>()],
            fill in any::<u8>(),
            length in prop_oneof![Just(1024usize), 0..1100usize],
        ) {
            // Every byte alike, so the sectors' check values match whatever the array is, and
            // the walk goes on to the end.
            let mut record = vec![fill; length];
            if let Some(header) = record.get_mut(..8) {
                header[..4].copy_from_slice(b"FILE");
                header[4..6].copy_from_slice(&array.to_le_bytes());
                header[6..].copy_from_slice(&count.to_le_bytes());
            }
            let before = record.clone();
            let _ = apply_fixups(&mut record);
            for (at, (now, then)) in record.iter().zip(&before).enumerate() {
                prop_assert!(now == then || at % 512 >= 510, "byte {at}");
            }
        }
    }
}
