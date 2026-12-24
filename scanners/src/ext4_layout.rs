//! What ext4 keeps on the disk, as [`crate::ext4`] reads it: the superblock, group descriptors,
//! inodes, extent trees and directory blocks, from bytes to numbers and nothing read. The layout
//! is the kernel's `fs/ext4/ext4.h`; everything is little-endian, whatever the machine.
//!
//! The bytes are not trusted: the reader is root, and the filesystem may be a stranger's USB
//! stick, or damaged. So every shape is checked as the kernel checks it (`ext4_check_dir_entry`,
//! `__ext4_ext_check`, `ext4_fill_super`), and what does not add up is [`Damaged`]: the kernel
//! is asked for that directory instead, which says what is wrong in its own words. Compiled for
//! tests and proofs everywhere, used on Linux alone.

use ::std::ops::Range;

const MAGIC: u16 = 0xEF53;

const INCOMPAT_META_BG: u32 = 0x10;
const INCOMPAT_64BIT: u32 = 0x80;
const RO_COMPAT_HUGE_FILE: u32 = 0x8;
const RO_COMPAT_GDT_CSUM: u32 = 0x10;
const RO_COMPAT_METADATA_CSUM: u32 = 0x400;

const BG_INODE_UNINIT: u16 = 0x1;

const INODE_ENCRYPT_FL: u32 = 0x0000_0800;
const INODE_HUGE_FILE_FL: u32 = 0x0004_0000;
const INODE_EXTENTS_FL: u32 = 0x0008_0000;
const INODE_INLINE_DATA_FL: u32 = 0x1000_0000;
const S_IFMT: u16 = 0xF000;
const S_IFDIR: u16 = 0x4000;
const S_IFREG: u16 = 0x8000;

const EXTENT_MAGIC: u16 = 0xF30A;
/// `EXT4_MAX_EXTENT_DEPTH`.
const MAX_EXTENT_DEPTH: u16 = 5;
/// An extent longer than this is one not written to yet, by the rest of its length.
const EXTENT_WRITTEN_MAX: u16 = 0x8000;

/// The root directory's inode number.
const ROOT_INO: u64 = 2;

/// The most blocks a directory may claim and still be read here: 4 GiB of them at 4 KiB, some
/// fifty million names. A length is a number in the inode, and a crafted one would have the
/// memory of the list of its blocks.
const MAX_DIR_BLOCKS: u64 = 1 << 20;

/// Something on the disk that is not as ext4 writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Damaged;

pub(crate) fn le16(buf: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([buf[at], buf[at + 1]])
}

pub(crate) fn le32(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]])
}

/// The filesystem's shape, from its superblock.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Geometry {
    pub block_size: u32,
    pub blocks: u64,
    pub inodes_per_group: u32,
    pub inode_size: u16,
    pub groups: u64,
    pub desc_size: u16,
    first_data_block: u32,
    first_ino: u32,
    huge_file: bool,
    /// `bg_itable_unused` is only kept up to date with a group descriptor checksum.
    unused_is_valid: bool,
}

impl Geometry {
    pub const SUPERBLOCK_OFFSET: u64 = 1024;
    pub const SUPERBLOCK_LEN: usize = 1024;

    /// From the superblock's bytes, on a device of `device_len` bytes; why not, for one that
    /// is not ext4, does not add up, or that the reader does not follow.
    pub fn parse(sb: &[u8; Self::SUPERBLOCK_LEN], device_len: u64) -> Result<Self, &'static str> {
        if le16(sb, 56) != MAGIC {
            return Err("not ext2/3/4");
        }
        let incompat = le32(sb, 96);
        let ro_compat = le32(sb, 100);
        if incompat & INCOMPAT_META_BG != 0 {
            return Err("META_BG filesystems are not followed");
        }
        let wide = incompat & INCOMPAT_64BIT != 0;
        let high = if wide { le32(sb, 0x150) } else { 0 };
        let shift = le32(sb, 24);
        let blocks_per_group = le32(sb, 32);
        let desc_size = if wide { le16(sb, 254) } else { 32 };
        let first_data_block = le32(sb, 20);
        if shift > 6 || blocks_per_group == 0 {
            return Err("the superblock does not add up");
        }
        let blocks = u64::from(le32(sb, 4)) | (u64::from(high) << 32);
        let geometry = Self {
            block_size: 1024 << shift,
            blocks,
            inodes_per_group: le32(sb, 40),
            inode_size: le16(sb, 88),
            groups: blocks
                .saturating_sub(u64::from(first_data_block))
                .div_ceil(u64::from(blocks_per_group)),
            desc_size,
            first_data_block,
            first_ino: le32(sb, 84),
            huge_file: ro_compat & RO_COMPAT_HUGE_FILE != 0,
            unused_is_valid: ro_compat & (RO_COMPAT_GDT_CSUM | RO_COMPAT_METADATA_CSUM) != 0,
        };
        let block_size = u64::from(geometry.block_size);
        let adds_up = geometry.inodes_per_group > 0
            && u64::from(geometry.inodes_per_group) <= block_size * 8
            && geometry.inode_size.is_power_of_two()
            && (128..=block_size).contains(&u64::from(geometry.inode_size))
            && desc_size.is_power_of_two()
            && (if wide { 64..=1024 } else { 32..=32 }).contains(&desc_size)
            // What bounds every size below by the device's: the kernel refuses to mount one
            // that says it is larger, too.
            && blocks
                .checked_mul(block_size)
                .is_some_and(|bytes| bytes <= device_len)
            && geometry
                .groups
                .checked_mul(u64::from(desc_size))
                .is_some_and(|bytes| bytes <= device_len);
        adds_up
            .then_some(geometry)
            .ok_or("the superblock does not add up")
    }

    /// Where the group descriptors are on the device, and how long they are together.
    pub fn descriptors(&self) -> (u64, u64) {
        (
            (u64::from(self.first_data_block) + 1) * u64::from(self.block_size),
            self.groups * u64::from(self.desc_size),
        )
    }

    /// A group's inode table by its descriptor: its first block, and how many of its inodes are
    /// in use. `None` for a group with none yet, or whose table would be off the device.
    pub fn table(&self, descriptor: &[u8]) -> Option<(u64, u32)> {
        if le16(descriptor, 18) & BG_INODE_UNINIT != 0 {
            return None;
        }
        let mut table = u64::from(le32(descriptor, 8));
        let mut unused = u32::from(le16(descriptor, 28));
        if self.desc_size >= 64 {
            table |= u64::from(le32(descriptor, 40)) << 32;
            unused |= u32::from(le16(descriptor, 50)) << 16;
        }
        let used = if self.unused_is_valid {
            self.inodes_per_group.saturating_sub(unused)
        } else {
            self.inodes_per_group
        };
        let blocks =
            (u64::from(used) * u64::from(self.inode_size)).div_ceil(u64::from(self.block_size));
        (used > 0 && self.holds(table, blocks)).then_some((table, used))
    }

    /// Whether the filesystem has the `count` blocks from `start`, the superblock's not among
    /// them.
    fn holds(&self, start: u64, count: u64) -> bool {
        start > 0
            && start
                .checked_add(count)
                .is_some_and(|end| end <= self.blocks)
    }
}

/// One live inode, as much of it as the tree wants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Meta {
    mode: u16,
    pub links: u16,
    /// Blocks allocated, in bytes.
    pub on_disk: u64,
    /// `i_size`.
    pub size: u64,
}

impl Meta {
    pub fn is_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR
    }

    pub fn is_file(&self) -> bool {
        self.mode & S_IFMT == S_IFREG
    }
}

/// What a directory inode says about where its blocks are: `i_block` and the flags that say
/// how to read it.
#[derive(Clone, Debug)]
pub(crate) struct DirInode {
    flags: u32,
    size: u64,
    pub block: [u8; 60],
}

/// The bytes of an inode every ext4 has; a larger one's come after.
pub(crate) const INODE_LEN: usize = 128;

/// One inode's bytes, parsed. `None` for one that is not live.
pub(crate) fn parse_inode(
    geometry: &Geometry,
    ino: u64,
    inode: &[u8; INODE_LEN],
) -> Option<(Meta, Option<DirInode>)> {
    // Reserved inodes — the journal, the resize inode and the rest below `first_ino` — are in
    // no directory. The root directory is the exception.
    if ino != ROOT_INO && ino < u64::from(geometry.first_ino) {
        return None;
    }
    let mode = le16(inode, 0);
    let links = le16(inode, 26);
    let dtime = le32(inode, 20);
    if mode == 0 || links == 0 || dtime != 0 {
        return None;
    }
    let flags = le32(inode, 32);
    let blocks = u64::from(le32(inode, 28)) | (u64::from(le16(inode, 116)) << 32);
    let unit = if geometry.huge_file && flags & INODE_HUGE_FILE_FL != 0 {
        u64::from(geometry.block_size)
    } else {
        512
    };
    let size = u64::from(le32(inode, 4)) | (u64::from(le32(inode, 108)) << 32);
    let meta = Meta {
        mode,
        links,
        on_disk: blocks.saturating_mul(unit),
        size,
    };
    let dir = meta.is_dir().then(|| {
        let mut block = [0u8; 60];
        block.copy_from_slice(&inode[40..100]);
        DirInode { flags, size, block }
    });
    Some((meta, dir))
}

/// Where a directory's entries are.
pub(crate) enum DirShape {
    /// In the inode itself, in `i_block` after the parent's number.
    Inline,
    /// In this many blocks, which `i_block` maps: an extent tree, or the classic map.
    Extents(u64),
    Mapped(u64),
    /// Nowhere this reads: an inline directory spilling into an xattr, one with a triply
    /// indirect block, one encrypted (whose names on the disk are not those the kernel gives,
    /// with the key or without), one that claims more blocks than there are.
    Unread,
}

impl DirInode {
    pub fn shape(&self, geometry: &Geometry) -> DirShape {
        if self.flags & INODE_ENCRYPT_FL != 0 {
            return DirShape::Unread;
        }
        if self.flags & INODE_INLINE_DATA_FL != 0 {
            return if self.size > 60 {
                DirShape::Unread
            } else {
                DirShape::Inline
            };
        }
        let blocks = self.size.div_ceil(u64::from(geometry.block_size));
        if blocks > MAX_DIR_BLOCKS.min(geometry.blocks) {
            return DirShape::Unread;
        }
        if self.flags & INODE_EXTENTS_FL != 0 {
            return DirShape::Extents(blocks);
        }
        let pointers = u64::from(geometry.block_size / 4);
        if blocks > 12 + pointers + pointers * pointers {
            return DirShape::Unread;
        }
        DirShape::Mapped(blocks)
    }

    /// The entries of an inline directory: after the parent's inode number, to the end.
    pub fn inline_entries(&self) -> &[u8] {
        &self.block[4..]
    }
}

/// The physical blocks of a directory, gathered: no more than it says it has, each on the device.
pub(crate) struct Blocks<'g> {
    geometry: &'g Geometry,
    blocks: u64,
    pub found: Vec<u64>,
    /// Nodes of the map it may still take: a tree has at least a leaf for each, so one with
    /// more than the directory has blocks goes round in circles.
    nodes_left: u64,
}

impl<'g> Blocks<'g> {
    pub fn new(geometry: &'g Geometry, blocks: u64) -> Self {
        Self {
            geometry,
            blocks,
            found: Vec::new(),
            nodes_left: blocks + u64::from(MAX_EXTENT_DEPTH),
        }
    }

    /// `count` blocks from `physical`, the directory's from its `logical`th on.
    fn add(&mut self, logical: u64, physical: u64, count: u64) -> Result<(), Damaged> {
        let have = self.found.len() as u64;
        self.found
            .extend(self.sound(have, logical, physical, count)?);
        Ok(())
    }

    /// Those of them the directory has, `have` found already: none for blocks past its end,
    /// allocated ahead and holding nothing.
    fn sound(
        &self,
        have: u64,
        logical: u64,
        physical: u64,
        count: u64,
    ) -> Result<Range<u64>, Damaged> {
        let count = count.min(self.blocks.saturating_sub(logical));
        if count == 0 {
            return Ok(0..0);
        }
        if !self.geometry.holds(physical, count) || have + count > self.blocks {
            return Err(Damaged);
        }
        Ok(physical..physical + count)
    }

    /// The extent tree whose root is `node`, other nodes read by `read`.
    pub fn extents<E: From<Damaged>>(
        &mut self,
        node: &[u8],
        read: &mut impl FnMut(u64) -> Result<Vec<u8>, E>,
    ) -> Result<(), E> {
        let depth = extent_depth(node).ok_or(Damaged)?;
        if depth > MAX_EXTENT_DEPTH {
            return Err(Damaged.into());
        }
        self.extents_below(node, depth, read)
    }

    fn extents_below<E: From<Damaged>>(
        &mut self,
        node: &[u8],
        depth: u16,
        read: &mut impl FnMut(u64) -> Result<Vec<u8>, E>,
    ) -> Result<(), E> {
        for extent in extents_in(node).ok_or(Damaged)? {
            if depth == 0 {
                let (logical, physical, count) = extent.leaf();
                self.add(logical, physical, count)?;
                continue;
            }
            let child = read(self.node(extent.child())?)?;
            // One less at every level, or it does not end.
            if extent_depth(&child) != Some(depth - 1) {
                return Err(Damaged.into());
            }
            self.extents_below(&child, depth - 1, read)?;
        }
        Ok(())
    }

    /// The classic map in `i_block`: twelve blocks, then one of pointers, then one of those.
    pub fn mapped<E: From<Damaged>>(
        &mut self,
        block: &[u8; 60],
        read: &mut impl FnMut(u64) -> Result<Vec<u8>, E>,
    ) -> Result<(), E> {
        let pointers = u64::from(self.geometry.block_size / 4);
        self.pointers(&block[..48], 0)?;
        self.indirect(le32(block, 48), 12, read)?;
        let first = 12 + pointers;
        if self.blocks > first && le32(block, 52) != 0 {
            let double = read(self.node(u64::from(le32(block, 52)))?)?;
            for (index, single) in double.as_chunks().0.iter().enumerate() {
                self.indirect(
                    u32::from_le_bytes(*single),
                    first + index as u64 * pointers,
                    read,
                )?;
            }
        }
        Ok(())
    }

    /// The blocks a block of pointers at `at` names, `logical` the first; none for a hole.
    fn indirect<E: From<Damaged>>(
        &mut self,
        at: u32,
        logical: u64,
        read: &mut impl FnMut(u64) -> Result<Vec<u8>, E>,
    ) -> Result<(), E> {
        if at != 0 && self.blocks > logical {
            let table = read(self.node(u64::from(at))?)?;
            self.pointers(&table, logical)?;
        }
        Ok(())
    }

    fn pointers(&mut self, table: &[u8], logical: u64) -> Result<(), Damaged> {
        for (index, pointer) in table.as_chunks().0.iter().enumerate() {
            let physical = u64::from(u32::from_le_bytes(*pointer));
            if physical != 0 {
                self.add(logical + index as u64, physical, 1)?;
            }
        }
        Ok(())
    }

    /// `block`, a node of the map about to be read.
    fn node(&mut self, block: u64) -> Result<u64, Damaged> {
        self.nodes_left = self.nodes_left.checked_sub(1).ok_or(Damaged)?;
        self.geometry
            .holds(block, 1)
            .then_some(block)
            .ok_or(Damaged)
    }
}

/// How far above its leaves an extent tree's node is; `None` if it is none.
fn extent_depth(node: &[u8]) -> Option<u16> {
    (node.len() >= 12 && le16(node, 0) == EXTENT_MAGIC).then(|| le16(node, 6))
}

/// One entry of an extent tree's node.
struct Extent<'n>(&'n [u8; 12]);

impl Extent<'_> {
    /// In a leaf: the first logical block, the first physical one, and how many.
    fn leaf(&self) -> (u64, u64, u64) {
        let length = le16(self.0, 4);
        let length = if length > EXTENT_WRITTEN_MAX {
            length - EXTENT_WRITTEN_MAX
        } else {
            length
        };
        (
            u64::from(le32(self.0, 0)),
            u64::from(le32(self.0, 8)) | (u64::from(le16(self.0, 6)) << 32),
            u64::from(length),
        )
    }

    /// In a node above: the block of the node below.
    fn child(&self) -> u64 {
        u64::from(le32(self.0, 4)) | (u64::from(le16(self.0, 8)) << 32)
    }
}

/// The entries of an extent tree's node; `None` where it says it has more than fit.
fn extents_in(node: &[u8]) -> Option<impl Iterator<Item = Extent<'_>>> {
    let (header, entries) = node.split_at_checked(12)?;
    let count = usize::from(le16(header, 2));
    let entries = entries.as_chunks().0.get(..count)?;
    Some(entries.iter().map(Extent))
}

/// The entries in one directory block (or the inline data), inode and name, `.`, `..` and the
/// empty ones left out: those include htree's index blocks and checksum tails. Ends after the
/// first that is [`Damaged`].
pub(crate) struct DirEntriesOnDisk<'b> {
    left: &'b [u8],
    block_size: u32,
}

pub(crate) fn dir_entries(block: &[u8], block_size: u32) -> DirEntriesOnDisk<'_> {
    DirEntriesOnDisk {
        left: block,
        block_size,
    }
}

impl<'b> Iterator for DirEntriesOnDisk<'b> {
    type Item = Result<(u64, &'b [u8]), Damaged>;

    fn next(&mut self) -> Option<Self::Item> {
        while !self.left.is_empty() {
            let left = ::std::mem::take(&mut self.left);
            let Some((entry, rest)) = one_entry(left, self.block_size) else {
                return Some(Err(Damaged));
            };
            self.left = rest;
            let ino = u64::from(le32(entry, 0));
            if ino == 0 {
                continue;
            }
            // `ext4_check_dir_entry`'s: the name inside its entry, and a name.
            let Some(name) = entry[8..].get(..usize::from(entry[6])) else {
                return Some(Err(Damaged));
            };
            if name == b"." || name == b".." {
                continue;
            }
            if name.is_empty() || name.contains(&b'/') || name.contains(&0) {
                return Some(Err(Damaged));
            }
            return Some(Ok((ino, name)));
        }
        None
    }
}

/// The first entry of `block`, by the length it says it has, and what is after it.
fn one_entry(block: &[u8], block_size: u32) -> Option<(&[u8], &[u8])> {
    let length = match u32::from(le16(block.get(..12)?, 4)) {
        // 65536 does not fit, and is spelled so on a filesystem of 64 KiB blocks.
        0 | 0xFFFF if block_size == 0x1_0000 => 0x1_0000,
        length => length as usize,
    };
    (length >= 12 && length.is_multiple_of(4))
        .then(|| block.split_at_checked(length))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry() -> Geometry {
        Geometry {
            block_size: 4096,
            blocks: 100_000_000,
            inodes_per_group: 8192,
            inode_size: 256,
            groups: 10,
            desc_size: 64,
            first_data_block: 0,
            first_ino: 11,
            huge_file: true,
            unused_is_valid: true,
        }
    }

    fn dentry(ino: u32, name: &[u8], rec_len: u16) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(ino.to_le_bytes());
        out.extend(rec_len.to_le_bytes());
        out.push(name.len() as u8);
        out.push(1);
        out.extend(name);
        out.resize(rec_len as usize, 0);
        out
    }

    fn entries(block: &[u8]) -> Result<Vec<(u64, Vec<u8>)>, Damaged> {
        dir_entries(block, 4096)
            .map(|entry| entry.map(|(ino, name)| (ino, name.to_vec())))
            .collect()
    }

    #[test]
    fn directory_block_yields_names_and_skips_dots_and_empties() {
        let mut block = Vec::new();
        block.extend(dentry(2, b".", 12));
        block.extend(dentry(2, b"..", 12));
        block.extend(dentry(12, b"hello.txt", 20));
        block.extend(dentry(0, b"deleted", 16)); // a removed entry: inode 0
        block.extend(dentry(13, b"sub", 4096 - 60)); // the last entry spans the rest
        assert_eq!(
            entries(&block),
            Ok(vec![(12, b"hello.txt".to_vec()), (13, b"sub".to_vec())])
        );
    }

    #[test]
    fn checksum_tail_and_index_block_are_empty() {
        // An htree index block: one entry of inode 0 spanning the block.
        assert_eq!(entries(&dentry(0, b"", 4096)), Ok(vec![]));
        // A checksum tail: inode 0, rec_len 12, name_len 0, file_type 0xDE.
        let mut tail = dentry(0, b"", 12);
        tail[7] = 0xDE;
        assert_eq!(entries(&tail), Ok(vec![]));
        // A whole block in one entry, where its length does not fit.
        let mut whole = vec![0; 0x1_0000];
        assert_eq!(dir_entries(&whole, 0x1_0000).count(), 0);
        whole[4..6].copy_from_slice(&[0xFF; 2]);
        assert_eq!(dir_entries(&whole, 0x1_0000).count(), 0);
    }

    /// What the kernel calls a bad entry is one here: joined to a path, `../../etc` or
    /// `/etc/passwd` would be another file, offered for deletion.
    #[test]
    fn a_damaged_directory_block_is_said_to_be() {
        for name in [&b"a/b"[..], b"/etc", b"../x", b"a\0b", b""] {
            assert_eq!(entries(&dentry(12, name, 16)), Err(Damaged), "{name:?}");
        }
        for length in [0, 8, 14, 4100] {
            let mut block = dentry(12, b"abc", 4096);
            block[4..6].copy_from_slice(&u16::to_le_bytes(length));
            assert_eq!(entries(&block), Err(Damaged), "{length}");
        }
        let mut block = dentry(12, b"abc", 12);
        block[6] = 5; // the name longer than its entry
        assert_eq!(entries(&block), Err(Damaged));
    }

    fn node(depth: u16, entries: &[[u8; 12]]) -> Vec<u8> {
        let mut node = Vec::new();
        node.extend(EXTENT_MAGIC.to_le_bytes());
        node.extend((entries.len() as u16).to_le_bytes());
        node.extend(4u16.to_le_bytes()); // max
        node.extend(depth.to_le_bytes());
        node.extend(0u32.to_le_bytes()); // generation
        node.extend(entries.concat());
        node
    }

    fn leaf(logical: u32, len: u16, start: u64) -> [u8; 12] {
        let mut out = [0; 12];
        out[..4].copy_from_slice(&logical.to_le_bytes());
        out[4..6].copy_from_slice(&len.to_le_bytes());
        out[6..8].copy_from_slice(&((start >> 32) as u16).to_le_bytes());
        out[8..].copy_from_slice(&(start as u32).to_le_bytes());
        out
    }

    fn index(child: u32) -> [u8; 12] {
        let mut out = [0; 12];
        out[4..8].copy_from_slice(&child.to_le_bytes());
        out
    }

    fn extents(
        root: &[u8],
        blocks: u64,
        mut read: impl FnMut(u64) -> Vec<u8>,
    ) -> Result<Vec<u64>, Damaged> {
        let geometry = Geometry {
            blocks: 1 << 33,
            ..geometry()
        };
        let mut found = Blocks::new(&geometry, blocks);
        found.extents(root, &mut |block| Ok::<_, Damaged>(read(block)))?;
        Ok(found.found)
    }

    #[test]
    fn an_extent_tree_gives_the_blocks_the_directory_has() {
        let none = |_| unreachable!("no node to read");
        let wide = (1 << 32) + 2000;
        let root = node(0, &[leaf(0, 1, 1000), leaf(1, 3, wide)]);
        assert_eq!(
            extents(&root, 4, none),
            Ok(vec![1000, wide, wide + 1, wide + 2])
        );
        // Allocated past the directory's end, and an extent not written to yet.
        assert_eq!(extents(&root, 2, none), Ok(vec![1000, wide]));
        let unwritten = node(0, &[leaf(0, 0x8002, 10)]);
        assert_eq!(extents(&unwritten, 9, none), Ok(vec![10, 11]));
        // The longest extent there is, whose length has the high bit too.
        let long = node(0, &[leaf(0, 0x8000, 10)]);
        assert_eq!(extents(&long, 40_000, none).map(|b| b.len()), Ok(0x8000));
        let deep = node(1, &[index(7), index(8)]);
        let read = |block: u64| node(0, &[leaf(block as u32 - 7, 1, block * 10)]);
        assert_eq!(extents(&deep, 2, read), Ok(vec![70, 80]));
    }

    #[test]
    fn a_crafted_extent_tree_ends() {
        let none = |_| unreachable!("no node to read");
        assert_eq!(extents(&[0; 60], 1, none), Err(Damaged), "no magic");
        // A node that is its own child, however deep it says it is, and one too deep.
        let own = node(1, &[index(7)]);
        assert_eq!(extents(&own, 9, |_| own.clone()), Err(Damaged));
        assert_eq!(extents(&node(6, &[index(7)]), 9, none), Err(Damaged));
        // Every node the same four children, five levels of them: 1024 leaves for 9 blocks.
        let fan = |depth| node(depth, &[index(7); 4]);
        let mut reads = 0;
        let grown = extents(&fan(5), 9, |_| {
            reads += 1;
            // The depth each asks for, going down the first branch.
            fan(5u16.saturating_sub(reads))
        });
        assert_eq!(grown, Err(Damaged));
        assert!(reads <= 14, "{reads} nodes read");
        // Extents over each other, off the device, and more than fit in the node.
        let twice = node(0, &[leaf(0, 4, 10), leaf(0, 4, 10)]);
        assert_eq!(extents(&twice, 4, none), Err(Damaged));
        assert_eq!(
            extents(&node(0, &[leaf(0, 4, (1 << 33) - 1)]), 4, none),
            Err(Damaged)
        );
        let mut more = node(0, &[leaf(0, 1, 10)]);
        more[2] = 200;
        assert_eq!(extents(&more, 4, none), Err(Damaged));
    }

    #[test]
    fn the_classic_map_is_followed_through_its_indirect_blocks() {
        let geometry = Geometry {
            block_size: 1024,
            ..geometry()
        };
        let mut i_block = [0u8; 60];
        for (index, value) in (0..12).map(|i| (i, 100 + i)).chain([(12, 500), (13, 501)]) {
            i_block[index as usize * 4..][..4].copy_from_slice(&u32::to_le_bytes(value));
        }
        let table = |first: u32, count: u32| -> Vec<u8> {
            let mut table: Vec<u8> = (first..first + count).flat_map(u32::to_le_bytes).collect();
            table.resize(1024, 0);
            table
        };
        let blocks = 12 + 256 + 3;
        let mut found = Blocks::new(&geometry, blocks);
        found
            .mapped(&i_block, &mut |block| {
                Ok::<_, Damaged>(match block {
                    500 => table(1000, 256),
                    501 => table(502, 1),
                    502 => table(2000, 256),
                    other => panic!("read {other}"),
                })
            })
            .expect("a sound map");
        let expected: Vec<u64> = (100..112).chain(1000..1256).chain(2000..2003).collect();
        assert_eq!(found.found, expected);
    }

    #[test]
    fn a_directory_this_does_not_read_is_left_to_the_kernel() {
        let shape = |flags, size| {
            let dir = DirInode {
                flags,
                size,
                block: [0; 60],
            };
            dir.shape(&geometry())
        };
        assert!(matches!(
            shape(INODE_EXTENTS_FL, 8192),
            DirShape::Extents(2)
        ));
        assert!(matches!(shape(0, 4096), DirShape::Mapped(1)));
        assert!(matches!(shape(INODE_INLINE_DATA_FL, 60), DirShape::Inline));
        assert!(matches!(shape(INODE_INLINE_DATA_FL, 61), DirShape::Unread));
        let encrypted = INODE_EXTENTS_FL | INODE_ENCRYPT_FL;
        assert!(matches!(shape(encrypted, 4096), DirShape::Unread));
        assert!(matches!(
            shape(INODE_EXTENTS_FL, u64::MAX),
            DirShape::Unread
        ));
    }

    #[test]
    fn a_superblock_that_does_not_add_up_is_refused() {
        let mut sound = [0u8; 1024];
        let mut put =
            |at: usize, value: u32| sound[at..at + 4].copy_from_slice(&value.to_le_bytes());
        put(4, 32768 * 3); // blocks
        put(24, 2); // 4 KiB
        put(32, 32768);
        put(40, 8192);
        put(56, u32::from(MAGIC));
        put(84, 11);
        put(88, 256);
        let device = 32768 * 3 * 4096;
        let geometry = Geometry::parse(&sound, device).expect("sound");
        assert_eq!((geometry.groups, geometry.desc_size), (3, 32));
        assert_eq!(geometry.descriptors(), (4096, 96));
        for (at, value) in [
            (24, 7),       // 128 KiB blocks
            (24, 1000),    // a shift past the number's width
            (32, 0),       // no blocks in a group
            (40, 0),       // no inodes in one
            (40, 1 << 20), // more than its bitmap has bits
            (88, 100),     // an inode too small
            (4, u32::MAX), // larger than its device
            (96, INCOMPAT_META_BG),
        ] {
            let mut sb = sound;
            sb[at..at + 4].copy_from_slice(&u32::to_le_bytes(value));
            assert!(Geometry::parse(&sb, device).is_err(), "{value} at {at}");
        }
    }
}

/// Proofs run by the Kani model checker (`make verify`): over every byte string of the length
/// given, not a sample.
#[cfg(kani)]
mod proofs {
    use super::*;

    /// Every superblock: parsed or refused, never a panic (a shift too far, an overflow), and
    /// one accepted keeps every offset made from it on the device.
    #[kani::proof]
    fn a_superblock_accepted_keeps_offsets_on_the_device() {
        let mut sb = [0u8; Geometry::SUPERBLOCK_LEN];
        // The fields read, wherever they are; the rest is not looked at.
        for (at, value) in [4, 20, 24, 32, 40, 56, 84, 88, 96, 100, 252, 0x150]
            .into_iter()
            .zip(kani::any::<[[u8; 4]; 12]>())
        {
            sb[at..at + 4].copy_from_slice(&value);
        }
        let device: u64 = kani::any();
        if let Ok(geometry) = Geometry::parse(&sb, device) {
            let (_, length) = geometry.descriptors();
            assert!(length <= device);
            let descriptor: [u8; 64] = kani::any();
            if let Some((table, used)) = geometry.table(&descriptor) {
                let end = table * u64::from(geometry.block_size)
                    + u64::from(used) * u64::from(geometry.inode_size);
                assert!(end <= device);
            }
        }
    }

    fn any_geometry() -> Geometry {
        let shift: u32 = kani::any();
        kani::assume(shift <= 6);
        let blocks: u64 = kani::any();
        kani::assume(blocks < 1 << 48);
        Geometry {
            block_size: 1024 << shift,
            blocks,
            inodes_per_group: 8192,
            inode_size: 256,
            groups: 1,
            desc_size: 64,
            first_data_block: 0,
            first_ino: 11,
            huge_file: kani::any(),
            unused_is_valid: true,
        }
    }

    /// No inode makes the parser panic, nor its shape.
    #[kani::proof]
    fn no_inode_makes_the_parser_panic() {
        let geometry = any_geometry();
        let inode: [u8; INODE_LEN] = kani::any();
        if let Some((meta, dir)) = parse_inode(&geometry, kani::any(), &inode) {
            assert_eq!(meta.is_dir(), dir.is_some());
            if let Some(dir) = dir
                && let DirShape::Extents(blocks) | DirShape::Mapped(blocks) = dir.shape(&geometry)
            {
                assert!(blocks <= MAX_DIR_BLOCKS);
            }
        }
    }

    /// No directory block panics or runs on, and no name in it leaves its directory: every entry
    /// of the least length. (With room for a second it took four minutes.)
    #[kani::proof]
    #[kani::unwind(6)]
    fn no_directory_block_gives_a_name_that_leaves_it() {
        let block: [u8; 12] = kani::any();
        let mut seen = 0;
        for entry in dir_entries(&block, 4096) {
            seen += 1;
            if let Ok((ino, name)) = entry {
                assert!(ino != 0 && !name.is_empty() && name.len() <= 4);
                let at: usize = kani::any();
                kani::assume(at < name.len());
                assert!(name[at] != b'/' && name[at] != 0);
                assert!(name != b"." && name != b"..");
            }
        }
        assert!(seen <= 1);
    }

    /// No entry of an extent tree gives a block off the filesystem, or more of them than the
    /// directory has left: every entry, any directory. (The tree's walk, which gathers them in a
    /// `Vec`, did not finish; its end is `a_crafted_extent_tree_ends`.)
    #[kani::proof]
    fn no_extent_leaves_the_device() {
        let geometry = any_geometry();
        let entry: [u8; 12] = kani::any();
        let (logical, physical, count) = Extent(&entry).leaf();
        assert!(count <= 0x8000);
        let (blocks, have): (u64, u64) = (kani::any(), kani::any());
        kani::assume(blocks <= MAX_DIR_BLOCKS && have <= blocks);
        let found = Blocks::new(&geometry, blocks);
        if let Ok(range) = found.sound(have, logical, physical, count)
            && !range.is_empty()
        {
            assert!(range.start > 0 && range.end <= geometry.blocks);
            assert!(have + (range.end - range.start) <= blocks);
        }
    }
}
