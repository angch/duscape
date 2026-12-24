//! `FS_IOC_FIEMAP`: where an open file's extents are, a page at a time. The scan's shared-extent
//! probe reads it, and the preview of a binary file.

use ::std::os::fd::{AsRawFd, BorrowedFd};

/// The last extent of the file; there is nothing beyond it.
pub const LAST: u32 = 0x1;
/// The data is in the inode: `physical` is no place of its own.
pub const DATA_INLINE: u32 = 0x200;
/// This extent is shared with another file.
pub const SHARED: u32 = 0x2000;

/// Extents asked for in one go; a longer map is read a page at a time.
pub const PER_CALL: usize = 64;

/// `_IOWR('f', 11, struct fiemap)`, where `struct fiemap` is 32 bytes. `ioctl`'s request type is
/// `c_ulong` on glibc but `c_int` on musl, so the bits are cast into whichever it is.
const FS_IOC_FIEMAP: libc::Ioctl = 0xC020_660B_u32 as libc::Ioctl;

/// `struct fiemap_extent`: offsets and lengths in bytes, `physical` into the filesystem's
/// device.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Extent {
    pub logical: u64,
    pub physical: u64,
    pub length: u64,
    reserved64: [u64; 2],
    pub flags: u32,
    reserved: [u32; 3],
}

/// `struct fiemap`, with room for [`PER_CALL`] extents.
#[repr(C)]
pub struct Page {
    start: u64,
    length: u64,
    flags: u32,
    mapped_extents: u32,
    extent_count: u32,
    reserved: u32,
    extents: [Extent; PER_CALL],
}

impl Page {
    /// The extents of `fd` from the byte `start` on, `count` of them at most ([`PER_CALL`] a
    /// call); `None` where the filesystem does not say.
    ///
    /// No `FIEMAP_FLAG_SYNC`: that would write the file's dirty pages out first, and neither a
    /// scan nor a preview must touch the disk. A file being written may show fewer extents.
    #[must_use]
    pub fn read(fd: BorrowedFd<'_>, start: u64, count: usize) -> Option<Self> {
        let mut page = Self {
            start,
            length: u64::MAX - start,
            flags: 0,
            mapped_extents: 0,
            extent_count: count.min(PER_CALL) as u32,
            reserved: 0,
            extents: [Extent::default(); PER_CALL],
        };
        // SAFETY: `page` is a live, correctly shaped `struct fiemap` with room for the extents
        // it promises, and `fd` is open for the duration of the call.
        let result = unsafe { libc::ioctl(fd.as_raw_fd(), FS_IOC_FIEMAP, &raw mut page) };
        (result == 0).then_some(page)
    }

    #[must_use]
    pub fn extents(&self) -> &[Extent] {
        &self.extents[..(self.mapped_extents as usize).min(PER_CALL)]
    }

    /// Where the next page starts: past this one's last extent. `None` after the file's last,
    /// for a page with none, and for a map that does not move forward.
    #[must_use]
    pub fn next(&self) -> Option<u64> {
        let last = self.extents().last()?;
        let next = last.logical.saturating_add(last.length);
        (last.flags & LAST == 0 && next > self.start).then_some(next)
    }
}
