//! Where a file's blocks are on the disk, for the bytes a snapshot alone holds of a file
//! written over in place since: its physical extents less the live file's, less what another
//! snapshot already counted ([`held_alone`]).
//!
//! macOS gives a file's extents through `fcntl(F_LOG2PHYS_EXT)`, one run a call, a hole as
//! offset −1 (`physical`, macOS only), no privilege needed: a 64 GB virtual machine disk of 167k runs
//! maps in 0.26 s (2026-10-05). Offsets are the container's, so a snapshot's file and the live
//! one compare. Asking opens the file, so a file only in iCloud is never asked (opening one
//! downloads it): `written_over` skips it.

use ::std::collections::BTreeMap;

/// Byte ranges, kept apart and merged: start to end (exclusive).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Ranges(BTreeMap<u64, u64>);

impl Ranges {
    /// The ranges of `extents`, each a start and a length.
    #[must_use]
    pub fn of(extents: &[(u64, u64)]) -> Self {
        let mut ranges = Self::default();
        for &(start, length) in extents {
            ranges.insert(start, start.saturating_add(length));
        }
        ranges
    }

    /// Add `start..end`, merged with whatever it touches.
    pub fn insert(&mut self, mut start: u64, mut end: u64) {
        if start >= end {
            return;
        }
        let touching: Vec<(u64, u64)> = self
            .0
            .range(..=end)
            .rev()
            .take_while(|&(_, &e)| e >= start)
            .map(|(&s, &e)| (s, e))
            .collect();
        for (s, e) in touching {
            self.0.remove(&s);
            start = start.min(s);
            end = end.max(e);
        }
        self.0.insert(start, end);
    }

    /// The parts of `start..end` that no range covers, in order.
    #[must_use]
    pub fn uncovered(&self, start: u64, end: u64) -> Vec<(u64, u64)> {
        let mut covering: Vec<(u64, u64)> = self
            .0
            .range(..end)
            .rev()
            .take_while(|&(_, &e)| e > start)
            .map(|(&s, &e)| (s, e))
            .collect();
        covering.reverse();
        let mut gaps = Vec::new();
        let mut at = start;
        for (s, e) in covering {
            if s > at {
                gaps.push((at, s));
            }
            at = at.max(e);
        }
        if at < end {
            gaps.push((at, end));
        }
        gaps
    }

    /// The covered runs as start and length.
    pub fn runs(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.0.iter().map(|(&start, &end)| (start, end - start))
    }

    /// The portion of `other` covered by this set.
    pub(super) fn intersection(&self, other: &Self) -> Self {
        let mut overlap = Self::default();
        for (start, length) in other.runs() {
            let end = start + length;
            for (&s, &e) in self.0.range(..end).rev().take_while(|(_, e)| **e > start) {
                overlap.insert(s.max(start), e.min(end));
            }
        }
        overlap
    }

    /// Insert every run and return the newly covered bytes.
    pub(super) fn claim(&mut self, other: &Self) -> u64 {
        let mut added = 0;
        for (start, len) in other.runs() {
            let end = start + len;
            added += self
                .uncovered(start, end)
                .iter()
                .map(|(s, e)| e - s)
                .sum::<u64>();
            self.insert(start, end);
        }
        added
    }

    /// Bytes covered in all.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.0.iter().map(|(s, e)| e - s).sum()
    }
}

/// The bytes of `snapshot`'s extents (a start and a length each) in neither `live` nor
/// `counted`, which then holds them too: what a snapshot alone holds of a file, counted once
/// whichever of several snapshots holds them.
pub fn held_alone(snapshot: &[(u64, u64)], live: &Ranges, counted: &mut Ranges) -> u64 {
    let mut bytes = 0;
    for &(start, length) in snapshot {
        for (s, e) in live.uncovered(start, start.saturating_add(length)) {
            for (s, e) in counted.uncovered(s, e) {
                bytes += e - s;
                counted.insert(s, e);
            }
        }
    }
    bytes
}

/// The physical extents of the file at `path`, a start and a length each, holes left out.
#[cfg(target_os = "macos")]
pub fn physical(path: &::std::path::Path) -> ::std::io::Result<Vec<(u64, u64)>> {
    use ::std::os::fd::AsRawFd;
    let file = ::std::fs::File::open(path)?;
    let length = file.metadata()?.len();
    let mut extents: Vec<(u64, u64)> = Vec::new();
    let mut at = 0u64;
    while at < length {
        let mut run = libc::log2phys {
            l2p_flags: 0,
            l2p_contigbytes: i64::try_from(length - at).unwrap_or(i64::MAX),
            l2p_devoffset: i64::try_from(at).unwrap_or(i64::MAX),
        };
        // SAFETY: the descriptor is open, and `run` is the `log2phys` the call reads and fills.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_LOG2PHYS_EXT, &raw mut run) } < 0 {
            return Err(::std::io::Error::last_os_error());
        }
        let (bytes, offset) = (run.l2p_contigbytes, run.l2p_devoffset);
        let bytes = u64::try_from(bytes)
            .ok()
            .filter(|&bytes| bytes != 0)
            .ok_or(::std::io::ErrorKind::InvalidData)?;
        // A hole is offset −1: no blocks.
        if let Ok(offset) = u64::try_from(offset) {
            match extents.last_mut() {
                Some((start, len)) if *start + *len == offset => *len += bytes,
                _ => extents.push((offset, bytes)),
            }
        }
        at += bytes;
    }
    Ok(extents)
}

#[cfg(test)]
mod tests {
    use super::{Ranges, held_alone};

    #[test]
    fn equal_file_lengths_and_times_do_not_prevent_mapping_historical_blocks() {
        use std::fs::{self, File};
        let dir = std::env::temp_dir().join(format!(
            "duscape-equal-snapshot-metadata-{}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        let snapshot = dir.join("old");
        let live = dir.join("live");
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(50_000);
        for path in [&snapshot, &live] {
            fs::write(path, [0; 8192]).unwrap();
            File::open(path).unwrap().set_modified(time).unwrap();
        }
        let map = |path: &std::path::Path| {
            let meta = fs::metadata(path).unwrap();
            assert_eq!(meta.len(), 8192);
            assert_eq!(meta.modified().unwrap(), time);
            Some(Ranges::of(if path == snapshot {
                &[(0, 8192)]
            } else {
                &[(4096, 4096), (16384, 4096)]
            }))
        };
        let written = super::super::compare_mapped_versions(&snapshot, &live, map);
        assert_eq!(written, Ranges::of(&[(0, 4096)]));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ranges_merge_and_say_what_they_leave_uncovered() {
        let mut ranges = Ranges::of(&[(10, 10), (30, 10)]);
        assert_eq!(ranges.uncovered(0, 50), [(0, 10), (20, 30), (40, 50)]);
        assert_eq!(ranges.uncovered(12, 18), []);
        assert_eq!(ranges.uncovered(15, 35), [(20, 30)]);
        ranges.insert(20, 30);
        assert_eq!(ranges, Ranges::of(&[(10, 30)]));
        assert_eq!(ranges.total(), 30);
        ranges.insert(5, 8);
        assert_eq!(ranges.total(), 33);
        assert_eq!(ranges.uncovered(0, 50), [(0, 5), (8, 10), (40, 50)]);
    }

    /// A file written over in its middle: the old middle is the snapshot's alone, and a second
    /// snapshot holding the same old blocks adds none.
    #[test]
    fn what_a_snapshot_alone_holds_is_counted_once() {
        let first = [(1000, 300)];
        let live = Ranges::of(&[(1000, 100), (5000, 100), (1200, 100)]);
        let mut counted = Ranges::default();
        assert_eq!(held_alone(&first, &live, &mut counted), 100);
        let second = [(1000, 100), (1100, 100), (1200, 100)];
        assert_eq!(held_alone(&second, &live, &mut counted), 0);
        let third = [(7000, 50)];
        assert_eq!(held_alone(&third, &live, &mut counted), 50);
    }
}

/// Property tests (`proptest`, docs/verification.md): `Ranges` against a bitmap of the same
/// bytes, whatever the extents.
#[cfg(test)]
mod properties {
    use ::proptest::prelude::*;

    use super::{Ranges, held_alone};

    /// A range's bytes over a small domain, the oracle.
    fn bitmap(extents: &[(u64, u64)]) -> Vec<bool> {
        let mut bits = vec![false; 128];
        for &(start, length) in extents {
            for byte in start..start.saturating_add(length).min(128) {
                bits[byte as usize] = true;
            }
        }
        bits
    }

    fn extents() -> impl Strategy<Value = Vec<(u64, u64)>> {
        prop::collection::vec((0u64..60, 0u64..20), 0..12)
    }

    proptest! {
        /// Kept apart and in order, with a gap between any two; the total and the gaps as
        /// the bitmap has them.
        #[test]
        fn ranges_are_apart_in_order_and_cover_what_the_bitmap_does(extents in extents(), start in 0u64..64, end in 0u64..64) {
            let ranges = Ranges::of(&extents);
            let bits = bitmap(&extents);
            let mut last_end = None;
            for (&s, &e) in &ranges.0 {
                prop_assert!(s < e, "an empty range {s}..{e}");
                prop_assert!(last_end.is_none_or(|last| last < s), "touching or out of order at {s}");
                last_end = Some(e);
            }
            prop_assert_eq!(ranges.total(), bits.iter().filter(|&&b| b).count() as u64);
            let mut uncovered = [false; 128];
            for (s, e) in ranges.uncovered(start, end) {
                prop_assert!(start <= s && s < e && e <= end, "a gap {s}..{e} outside {start}..{end}");
                for byte in s..e {
                    prop_assert!(!uncovered[byte as usize], "a byte in two gaps");
                    uncovered[byte as usize] = true;
                }
            }
            for byte in 0..128u64 {
                let in_question = start <= byte && byte < end;
                prop_assert_eq!(uncovered[byte as usize], in_question && !bits[byte as usize], "byte {}", byte);
            }
        }

        /// What snapshots hold alone, counted once between them, is the bitmap's count of
        /// bytes in a snapshot and not live.
        #[test]
        fn what_snapshots_hold_alone_is_counted_once(live in extents(), snapshots in prop::collection::vec(extents(), 0..4)) {
            let live_ranges = Ranges::of(&live);
            let live_bits = bitmap(&live);
            let mut counted = Ranges::default();
            let mut total = 0;
            for snapshot in &snapshots {
                total += held_alone(snapshot, &live_ranges, &mut counted);
            }
            let all: Vec<(u64, u64)> = snapshots.iter().flatten().copied().collect();
            let expected = bitmap(&all).iter().zip(&live_bits).filter(|(held, live)| **held && !**live).count() as u64;
            prop_assert_eq!(total, expected);
        }
    }
}
