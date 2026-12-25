//! Copy-on-write sharing, asked about one file at a time.
//!
//! There is no bulk answer available to an ordinary user: `XFS_IOC_GETFSMAP` would give the whole
//! volume's extent ownership in one sweep, but the kernel redacts every owner for callers without
//! `CAP_SYS_ADMIN`, and `XFS_IOC_BULKSTAT` is refused outright. `FS_IOC_FIEMAP` needs the file
//! open, so the cost is an `openat` and an `ioctl` per file asked about — which is why only files
//! big enough to matter are asked about at all, and singly linked files under a folder whose snapshots are
//! excluded are skipped ([`libduscape::nas::snapshots_left_out_among`]): there every extent is shared with
//! the snapshots, and on a Synology's kernel 4.4 the `ioctl` took 0.5–1.7 ms a file.

use ::std::ffi::CStr;
use ::std::os::fd::{AsFd, BorrowedFd};

use ::libduscape::os::fiemap::{self, Page};
use ::rustix::fs::{Mode, OFlags, openat};

/// Extents read before giving up on a file, a page of [`fiemap::PER_CALL`] at a time: a 32 GiB
/// file compressed in 128 KiB extents.
const MAX_EXTENTS_IN_ALL: usize = 1 << 18;

/// Below this, a file is not worth an `openat` and an `ioctl` to ask about.
///
/// Reflinks of small files exist, but they cost the same two syscalls to find as a large one
/// and are worth a rounding error of the total. On a 4.2M-entry volume this leaves under 4% of
/// files to probe. The threshold is on blocks allocated, so a sparse file that is mostly hole
/// is judged on what it actually occupies.
pub const PROBE_ABOVE_BYTES: u64 = 64 * 1024;

/// Where the first extent of the open file or directory `fd` is, as a byte offset into the
/// device, if it has one. Inline data (ext4 keeps a very small directory in its inode) has no
/// extent. Asks for one extent, so the cost is the `ioctl` alone.
pub fn first_extent(fd: BorrowedFd<'_>) -> Option<u64> {
    let page = Page::read(fd, 0, 1)?;
    page.extents().first().map(|extent| extent.physical)
}

/// An identity for `name`'s blocks, if every one of them is shared with another file.
///
/// The first extent alone is not enough, and assuming it was is a way to *understate*. Two
/// files of equal size that share only their opening extent — a reflink copy with its middle
/// overwritten, say — would be merged, and one of them counted as nothing. So the whole map is
/// read and folded into the identity, and anything less than wholly shared is refused:
///
/// * an extent that is not shared means the file is only partly a copy, so it is counted in
///   full, which overstates rather than understates
/// * no `LAST` flag means the file has more extents than were asked for, and what was not seen
///   cannot be vouched for
///
/// Two files agreeing on this identity have the same extents at the same places, so they are
/// the same blocks. The size check in the ledger still applies on top.
pub(crate) fn shared_identity(
    dir: BorrowedFd<'_>,
    name: &CStr,
    extent_space: u64,
    pending: Option<(Option<u64>, crate::refine::Candidate)>,
) -> Option<u64> {
    let file = openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .ok()?;

    // FNV-1a over the filesystem and then the extent map. The filesystem has to be in there:
    // a physical block offset means nothing without the address space it indexes, and the walk
    // probes every sharing filesystem it meets rather than only the scan root's. Two unrelated
    // files on two volumes sharing an offset and a size is otherwise an easy collision, and it
    // would merge them — the same undercount that keying on one extent used to cause. It is
    // the filesystem and not the device: see `Job::extent_space`.
    let mut identity: u64 = 0xcbf2_9ce4_8422_2325;
    let mut fold = |value: u64| {
        identity = (identity ^ value).wrapping_mul(0x0000_0100_0000_01b3);
    };
    fold(extent_space);

    // A page of extents at a time, until the last. btrfs compresses in 128 KiB extents, so a
    // compressed file has one per 128 KiB of it: stopping at the first page would leave every
    // compressed file over 8 MiB counted once per snapshot.
    let mut start = 0u64;
    let mut seen = 0usize;
    loop {
        let page = Page::read(file.as_fd(), start, fiemap::PER_CALL)?;
        let last = page.extents().last()?;
        for extent in page.extents() {
            if extent.flags & fiemap::SHARED == 0 {
                return None;
            }
            fold(extent.physical);
            fold(extent.length);
        }
        if last.flags & fiemap::LAST != 0 {
            break;
        }
        seen += page.extents().len();
        // What was not seen cannot be vouched for: a file past the cap, or a map that does not
        // move forward, is counted in full.
        if seen >= MAX_EXTENTS_IN_ALL {
            return None;
        }
        start = page.next()?;
    }

    // Only shared files can change the tree. Validate the very handle we
    // mapped before sending a deferred correction, even for equal-size renames.
    if let Some((device, expected)) = pending {
        let stat = rustix::fs::fstat(&file).ok()?;
        if device.is_some_and(|dev| dev != stat.st_dev)
            || stat.st_ino != expected.inode
            || stat.st_size as u64 != expected.apparent
            || stat.st_nlink != 1
        {
            return None;
        }
        // On compressed btrfs the walk can have measured the actual extents,
        // whereas st_blocks is the size before compression.
        if (stat.st_blocks as u64).saturating_mul(512) != expected.disk
            && super::btrfs::extents::on_disk(dir, expected.inode) != Some(expected.disk)
        {
            return None;
        }
    }
    // Zero is how `EntryMeta` spells "not shared", so it cannot also mean an identity.
    Some(if identity == 0 { 1 } else { identity })
}
