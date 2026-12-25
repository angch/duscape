use ::std::ffi::{OsStr, OsString};
use ::std::path::Path;

use crate::scan::{EntryMeta, NamedEntry};

use super::{DirRef, HardLinks};

/// What a folder holds, by name.
///
/// A `Folder` is boxed so that the far more numerous files do not each pay for a folder's size:
/// the map slot for a file is a name and a size rather than a name and an entire folder.
pub type ContentsMap = super::Contents;

#[derive(Debug, Clone)]
pub enum FileOrFolder {
    Folder(Box<Folder>),
    File(File),
}

impl FileOrFolder {
    /// Both of its sizes.
    pub fn sizes(&self) -> Sizes {
        match self {
            Self::Folder(folder) => folder.sizes,
            Self::File(file) => file.sizes(),
        }
    }
    /// The size of the kind asked for.
    pub fn size(&self, kind: SizeKind) -> u128 {
        self.sizes().get(kind)
    }
}

/// Which of an entry's two sizes is meant: the space it takes on disk (blocks allocated), or its
/// length (`du --apparent-size`, `-a`). The tree keeps both, so the view can switch between them
/// without scanning again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SizeKind {
    #[default]
    Disk,
    Apparent,
}

impl SizeKind {
    #[must_use]
    pub fn other(self) -> Self {
        match self {
            Self::Disk => Self::Apparent,
            Self::Apparent => Self::Disk,
        }
    }
}

/// An amount of both kinds, as a folder's total or a change to one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sizes {
    pub disk: u128,
    pub apparent: u128,
}

impl Sizes {
    pub const ZERO: Self = Self {
        disk: 0,
        apparent: 0,
    };
    #[must_use]
    pub fn new(disk: u128, apparent: u128) -> Self {
        Self { disk, apparent }
    }
    #[must_use]
    pub fn of(disk: u64, apparent: u64) -> Self {
        Self::new(u128::from(disk), u128::from(apparent))
    }
    #[must_use]
    pub fn get(self, kind: SizeKind) -> u128 {
        match kind {
            SizeKind::Disk => self.disk,
            SizeKind::Apparent => self.apparent,
        }
    }
    #[must_use]
    pub fn saturating_sub(self, other: Self) -> Self {
        Self::new(
            self.disk.saturating_sub(other.disk),
            self.apparent.saturating_sub(other.apparent),
        )
    }
    pub fn is_zero(self) -> bool {
        self == Self::ZERO
    }
}

impl ::std::ops::Add for Sizes {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        Self::new(self.disk + other.disk, self.apparent + other.apparent)
    }
}

impl ::std::ops::AddAssign for Sizes {
    fn add_assign(&mut self, other: Self) {
        *self = *self + other;
    }
}

impl ::std::iter::Sum for Sizes {
    fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Self::ZERO, |sum, sizes| sum + sizes)
    }
}

/// A file, as the tree holds it: its size on disk, and its length as a difference from that.
///
/// This is the single most repeated value in the model — one per file, millions of them — and it
/// decides the size of `FileOrFolder`, which is what every slot in every folder costs: 16 bytes,
/// tested in `model::tests`. A second `u64` would make it 24. But a file's two sizes are nearly
/// always within a block of each other, so the length is kept as a signed 32-bit difference from
/// the size on disk, in bytes, which fits beside the `u64` in the space the enum's tag leaves.
///
/// The few files whose sizes differ by 2 GiB or more — a huge sparse file (`/var/log/lastlog`),
/// a large file that compresses well — keep both sizes in a box of their own instead, so both are
/// exact for every file.
#[derive(Debug, Clone)]
pub struct File(FileSizes);

#[derive(Debug, Clone)]
enum FileSizes {
    Near { disk: u64, apparent_minus_disk: i32 },
    Far(Box<(u64, u64)>),
}

impl File {
    #[must_use]
    pub fn new(disk: u64, apparent: u64) -> Self {
        let difference = i128::from(apparent) - i128::from(disk);
        Self(match i32::try_from(difference) {
            Ok(apparent_minus_disk) => FileSizes::Near {
                disk,
                apparent_minus_disk,
            },
            Err(_) => FileSizes::Far(Box::new((disk, apparent))),
        })
    }
    /// A file whose two sizes agree, as in tests that do not care which is shown.
    #[must_use]
    pub fn sized(size: u64) -> Self {
        Self::new(size, size)
    }
    #[must_use]
    pub fn disk(&self) -> u64 {
        match &self.0 {
            FileSizes::Near { disk, .. } => *disk,
            FileSizes::Far(both) => both.0,
        }
    }
    #[must_use]
    pub fn apparent(&self) -> u64 {
        match &self.0 {
            FileSizes::Near {
                disk,
                apparent_minus_disk,
            } => disk.saturating_add_signed(i64::from(*apparent_minus_disk)),
            FileSizes::Far(both) => both.1,
        }
    }
    #[must_use]
    pub fn sizes(&self) -> Sizes {
        Sizes::of(self.disk(), self.apparent())
    }
}

/// Identity of an entry at the last scan. A zero device or inode is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryIdentity {
    pub kind: crate::tiles::FileType,
    pub device: u64,
    pub inode: u64,
}

/// A directory in the tree.
///
/// It does not store its own name. The name is the key it is filed under in its parent, so a copy
/// here would be a second one — and nothing ever read it. On a whole-volume scan that was 385k
/// `OsString`s allocated to be written once and never looked at.
#[derive(Debug, Clone)]
pub struct Folder {
    pub contents: ContentsMap,
    pub sizes: Sizes,
    pub num_descendants: u64,
    /// Virtual rows added by expanded archives. A recursive deletion only visits
    /// their backing files, even if a viewer has expanded thousands of members.
    pub(crate) archive_descendants: u64,
    /// Directory file number in the parent listing.
    pub(crate) scanned_inode: u64,
    /// Inode namespace of the listing, zero where the walker has no device.
    pub(crate) scanned_device: u64,
    /// Complete listings minus directory entries in this subtree. Each directory
    /// below this one needs a listing of its own, so a complete subtree scores one.
    /// Additive even when a child and its parent arrive on separate builders.
    pub(super) listing_balance: i64,
    /// Files of this folder counted in `sizes` and `num_descendants` but not in `contents`:
    /// what a saved scan trimmed away (`crate::scan::Unlisted`), until the folder is listed
    /// again and they are put in one by one (`FileTree::fill`).
    pub unlisted: crate::scan::Unlisted,
    /// Identity and sharing information from the listing supplying the trimmed sum.
    pub(super) fill_fingerprint: Option<Box<FillFingerprint>>,
    /// This folder in the tree's hard-link ledger, given when a directory's entries are first
    /// resolved to it, or [`DirRef::NONE`] until then. Links found in it are charged under this
    /// id, so a folder never has to be named to the ledger by path.
    pub dir: DirRef,
    /// Shared blocks or read failures anywhere below this folder. Neither the shared-block
    /// ledger nor the bounded issue report can be split apart to replace just this subtree.
    pub(super) needs_recount: bool,
    /// Only the root of an expanded archive represents a file on disk. Its sizes stay
    /// those of that file, including the headers, rather than the sum of its members.
    pub(super) archive: bool,
    pub(crate) archive_stamp: Option<Box<crate::archive::Stamp>>,
}
#[derive(Debug, Clone, Default)]
pub(super) struct FillFingerprint {
    /// At mounts, this can differ from the inode in the parent listing.
    pub inode: u64,
    /// Retained file names with a non-default link count or known extent.
    pub sharing: ::std::collections::HashMap<OsString, (u64, u64)>,
}

impl Default for Folder {
    fn default() -> Self {
        Self {
            contents: ContentsMap::default(),
            sizes: Sizes::ZERO,
            num_descendants: 0,
            archive_descendants: 0,
            scanned_inode: 0,
            scanned_device: 0,
            listing_balance: 0,
            unlisted: crate::scan::Unlisted::ZERO,
            fill_fingerprint: None,
            dir: DirRef::NONE,
            needs_recount: false,
            archive: false,
            archive_stamp: None,
        }
    }
}
impl Folder {
    /// File number recorded by the parent listing, also for expanded ZIPs.
    /// Zero when the walker did not have a file number.
    #[must_use]
    pub fn file_inode(&self, name: &OsStr) -> u64 {
        self.contents.file_inode(name)
    }

    /// A ZIP's row is one file on disk, even after installing its members.
    /// Obtain the row and identity together so selections need one lookup per name.
    #[must_use]
    pub fn scanned_entry(&self, name: &OsStr) -> Option<(&FileOrFolder, EntryIdentity)> {
        use crate::tiles::FileType;
        let (entry, file_inode) = self.contents.get_scanned(name)?;
        let identity = match entry {
            FileOrFolder::Folder(folder) if !folder.is_archive() => EntryIdentity {
                kind: FileType::Folder,
                device: folder.scanned_device,
                inode: folder.scanned_inode,
            },
            _ => EntryIdentity {
                kind: FileType::File,
                device: self.scanned_device,
                inode: file_inode,
            },
        };
        Some((entry, identity))
    }

    /// The directory's scan-time file number, zero if unavailable.
    #[must_use]
    pub fn scanned_inode(&self) -> u64 {
        self.scanned_inode
    }

    /// Whether the walk listed this directory and every directory below it.
    #[must_use]
    pub fn fully_listed(&self) -> bool {
        self.listing_balance == 1
    }

    /// Whether this folder represents an expanded archive file.
    #[must_use]
    pub fn is_archive(&self) -> bool {
        self.archive
    }

    /// The scan root's folder. The path is not kept: a folder's name lives in its parent, and the
    /// root's is held by [`crate::FileTree`].
    pub fn new(_path: &Path) -> Self {
        Self::default()
    }

    /// Insert an entry addressed by its path components relative to this folder.
    pub fn add_entry(
        &mut self,
        meta: EntryMeta,
        relative_path: impl IntoIterator<Item = impl AsRef<OsStr>>,
    ) {
        let mut components = relative_path.into_iter().peekable();
        let mut folder = self;
        while let Some(name) = components.next() {
            let name = name.as_ref();
            folder.sizes += Sizes::of(meta.size, meta.apparent);
            folder.num_descendants += 1;
            if components.peek().is_some() {
                folder = folder.contents.folder_or_insert(name);
            } else if meta.is_dir {
                // A directory can already exist here if one of its children was reported first.
                folder
                    .contents
                    .insert_if_absent(name, || FileOrFolder::Folder(Box::default()));
            } else {
                folder.contents.insert_scanned(
                    name,
                    FileOrFolder::File(File::new(meta.size, meta.apparent)),
                    meta.inode,
                );
            }
        }
    }

    /// Add every entry of one directory, given that directory's path relative to this folder.
    ///
    /// `size_at_depth[k]` is added to the folder `k` levels down, so that a hard-linked file can
    /// be charged to some ancestors and not others. For a tree without hard links every element
    /// is the same total. See [`crate::model::HardLinks`].
    ///
    /// `extra_descendants` are counted along the path as well as the entries themselves: the live
    /// outline places a directory's subfolders but not its files, and still wants the files in
    /// every ancestor's count.
    pub fn add_dir_entries<'a>(
        &mut self,
        dir_path: impl Iterator<Item = &'a OsStr>,
        names: Vec<u8>,
        entries: Vec<NamedEntry>,
        size_at_depth: &[Sizes],
        extra_descendants: u64,
    ) {
        let contained_count = entries.len() as u64 + extra_descendants;
        let mut sizes = size_at_depth.iter().copied();
        let mut count = |folder: &mut Self| {
            folder.sizes += sizes.next().unwrap_or(Sizes::ZERO);
            folder.num_descendants += contained_count;
        };
        let mut folder = self;
        count(folder);
        for name in dir_path {
            folder = folder.contents.folder_or_insert(name);
            count(folder);
        }
        folder.place_entries(names, entries);
    }

    /// Find or make the folder at `dir_path`, telling the ledger about every folder on the way
    /// that it does not know yet, and note where each step went in `positions` (emptied first)
    /// so that [`Self::descend`] can take the same way by index. Returns the folder's ledger id.
    /// This folder's own id must be set — the tree's root is [`DirRef::ROOT`].
    pub fn resolve_path<'a>(
        &mut self,
        dir_path: impl Iterator<Item = &'a OsStr>,
        ledger: &mut HardLinks,
        positions: &mut Vec<usize>,
    ) -> DirRef {
        self.resolve_path_from(dir_path, ledger, positions, 0)
    }

    /// [`Self::resolve_path`] trusting the first `trusted` of `positions` as the way the last
    /// directory went, which the next one usually shares: directories arrive depth first, so
    /// consecutive ones differ in their last component or two. Each trusted position is checked
    /// by name — one comparison instead of a scan of the siblings — and the first that does not
    /// match ends the trust.
    pub fn resolve_path_from<'a>(
        &mut self,
        dir_path: impl Iterator<Item = &'a OsStr>,
        ledger: &mut HardLinks,
        positions: &mut Vec<usize>,
        mut trusted: usize,
    ) -> DirRef {
        let mut folder = self;
        let mut dir = folder.dir;
        let mut depth = 0;
        for name in dir_path {
            let remembered = positions.get(depth).copied().filter(|_| depth < trusted);
            let position = match remembered {
                Some(position) if folder.contents.folder_name_at(position) == Some(name) => {
                    position
                }
                _ => {
                    trusted = 0;
                    folder.contents.folder_position_or_insert(name)
                }
            };
            if depth < positions.len() {
                positions[depth] = position;
            } else {
                positions.push(position);
            }
            depth += 1;
            folder = folder.contents.folder_at_mut(position);
            if folder.dir == DirRef::NONE {
                folder.dir = ledger.child(dir);
            }
            dir = folder.dir;
        }
        positions.truncate(depth);
        dir
    }

    /// Walk the way [`Self::resolve_path`] noted, adding `size_at_depth` and `contained_count`
    /// to this folder and each one on the way, and return the folder at its end.
    pub fn descend(
        &mut self,
        positions: &[usize],
        size_at_depth: &[Sizes],
        contained_count: u64,
    ) -> &mut Self {
        self.descend_listing(positions, size_at_depth, contained_count, false, 0)
    }

    /// Mark ancestors in the same pass as charging a listing with shared blocks or errors.
    pub(super) fn descend_listing(
        &mut self,
        positions: &[usize],
        size_at_depth: &[Sizes],
        contained_count: u64,
        needs_recount: bool,
        listing_balance: i64,
    ) -> &mut Self {
        let size_at = |depth: usize| size_at_depth.get(depth).copied().unwrap_or(Sizes::ZERO);
        let mut folder = self;
        folder.sizes += size_at(0);
        folder.num_descendants += contained_count;
        folder.needs_recount |= needs_recount;
        folder.listing_balance += listing_balance;
        for (depth, &position) in positions.iter().enumerate() {
            folder = folder.contents.folder_at_mut(position);
            folder.sizes += size_at(depth + 1);
            folder.num_descendants += contained_count;
            folder.needs_recount |= needs_recount;
            folder.listing_balance += listing_balance;
        }
        folder
    }

    /// Give this folder and every folder below it ids in `ledger` under `parent`, recording in
    /// `remap` (indexed by old id) what each id it had before became. For a folder moved in
    /// whole from another tree, whose ids meant something only in that tree's ledger. A folder
    /// the other ledger never knew stays unknown.
    pub fn renumber(&mut self, parent: DirRef, ledger: &mut HardLinks, remap: &mut [DirRef]) {
        if self.dir != DirRef::NONE {
            // Under a folder the ledger does not know, nothing below can be known either.
            let new = if parent == DirRef::NONE {
                DirRef::NONE
            } else {
                ledger.child(parent)
            };
            if let Some(slot) = remap.get_mut(self.dir.0 as usize) {
                *slot = new;
            }
            self.dir = new;
        }
        let mine = self.dir;
        for folder in self.contents.folders_mut() {
            folder.renumber(mine, ledger, remap);
        }
    }

    /// Take `amounts[dir]` back from every folder with a ledger id, this one and below. The
    /// second half of deferred shared-block accounting, done in one pass once the replay has
    /// added up what each folder over-counted.
    pub fn take_back(&mut self, amounts: &[Sizes]) {
        if let Some(amount) = amounts.get(self.dir.0 as usize)
            && !amount.is_zero()
        {
            self.sizes = self.sizes.saturating_sub(*amount);
        }
        for folder in self.contents.folders_mut() {
            folder.take_back(amounts);
        }
    }

    /// The second half of [`Self::add_dir_entries`]: place a directory's packed entries in this
    /// folder.
    pub fn place_entries(&mut self, names: Vec<u8>, entries: Vec<NamedEntry>) {
        let folder = self;
        // The scan packed these names once; the folder takes that buffer rather than copying each
        // name out of it, so an entry's name is never allocated between the kernel and the tree.
        let shift = folder.contents.absorb_names(names);
        folder.contents.reserve(entries.len());
        for entry in entries {
            let range = entry.name_range();
            let offset = shift + u32::try_from(range.start).expect("names fit in 4 GiB");
            let len = u32::try_from(range.len()).expect("a name fits in 4 GiB");
            if entry.meta.is_dir {
                // The directory may already be here if its own contents were read first, which is
                // the only case that has to look before it writes.
                folder.contents.place(
                    offset,
                    len,
                    FileOrFolder::Folder(Box::new(Self {
                        scanned_inode: entry.meta.inode,
                        ..Self::default()
                    })),
                    true,
                );
            } else {
                folder.contents.place_scanned(
                    offset,
                    len,
                    FileOrFolder::File(File::new(entry.meta.size, entry.meta.apparent)),
                    false,
                    entry.meta.inode,
                );
            }
        }
    }

    /// Fold another partial view of this same folder into this one.
    ///
    /// Sizes and counts add, because each side counted disjoint groups of entries; where both
    /// sides hold a folder of the same name, that folder is merged in turn.
    pub fn merge_from(&mut self, other: Self) {
        let mut ledger = HardLinks::default();
        let mut remap = Vec::new();
        self.merge_into(other, DirRef::NONE, &mut ledger, &mut remap);
    }

    /// [`Self::merge_from`] with the ledger the merged tree charges to: `other`'s folders take
    /// this tree's ids — this folder's where both have one, new ones under it (or under
    /// `parent`, if this folder has none yet) where only `other` does — and `remap`, indexed by
    /// `other`'s old ids, says what each became, so that what `other` noted about them can be
    /// carried over.
    pub fn merge_into(
        &mut self,
        other: Self,
        parent: DirRef,
        ledger: &mut HardLinks,
        remap: &mut [DirRef],
    ) {
        self.sizes += other.sizes;
        self.needs_recount |= other.needs_recount;
        self.listing_balance += other.listing_balance;
        if other.scanned_device != 0 {
            self.scanned_device = other.scanned_device;
        }
        if other.scanned_inode != 0 {
            self.scanned_inode = other.scanned_inode;
        }
        self.num_descendants += other.num_descendants;
        self.archive_descendants += other.archive_descendants;
        self.unlisted.size += other.unlisted.size;
        self.unlisted.apparent += other.unlisted.apparent;
        self.unlisted.count += other.unlisted.count;
        if let Some(other) = other.fill_fingerprint {
            let fingerprint = self.fill_fingerprint.get_or_insert_with(Box::default);
            if other.inode != 0 {
                fingerprint.inode = other.inode;
            }
            fingerprint.sharing.extend(other.sharing);
        }
        if other.dir != DirRef::NONE {
            if self.dir == DirRef::NONE && parent != DirRef::NONE {
                self.dir = ledger.child(parent);
            }
            if let Some(slot) = remap.get_mut(other.dir.0 as usize) {
                *slot = self.dir;
            }
        }
        self.contents
            .merge_from(other.contents, self.dir, ledger, remap);
    }

    pub fn add_folder(&mut self, path: &Path) {
        self.add_entry(
            EntryMeta {
                is_dir: true,
                ..EntryMeta::default()
            },
            path.components().map(std::path::Component::as_os_str),
        );
    }
    pub fn add_file(&mut self, path: &Path, size: u128) {
        self.add_entry(
            EntryMeta {
                size: u64::try_from(size).unwrap_or(u64::MAX),
                apparent: u64::try_from(size).unwrap_or(u64::MAX),
                links: 1,
                is_dir: false,
                ..EntryMeta::default()
            },
            path.components().map(std::path::Component::as_os_str),
        );
    }
    /// The folder `names` below this one — itself, for no names — or `None` where the path is
    /// not all folders.
    #[must_use]
    pub fn folder_at(&self, names: &[OsString]) -> Option<&Self> {
        names
            .iter()
            .try_fold(self, |folder, name| match folder.contents.get(name)? {
                FileOrFolder::Folder(next) => Some(&**next),
                FileOrFolder::File(_) => None,
            })
    }

    /// [`Self::folder_at`], to change.
    pub fn folder_at_mut(&mut self, names: &[OsString]) -> Option<&mut Self> {
        self.change_along(names, |_| {})
    }

    /// [`Self::folder_at_mut`], making `change` to this folder and to each one on the way, the
    /// one returned included: what an entry added or taken away does to its ancestors. A path
    /// that ends early leaves the folders above it changed, so look before where it may.
    pub fn change_along(
        &mut self,
        names: &[OsString],
        mut change: impl FnMut(&mut Self),
    ) -> Option<&mut Self> {
        let mut folder = self;
        change(folder);
        for name in names {
            folder = match folder.contents.get_mut(name)? {
                FileOrFolder::Folder(next) => next,
                FileOrFolder::File(_) => return None,
            };
            change(folder);
        }
        Some(folder)
    }

    /// The entry `names` below this folder, or `None` where there is none (or no names).
    pub fn path(&self, names: impl AsRef<[OsString]>) -> Option<&FileOrFolder> {
        let (last, parents) = names.as_ref().split_last()?;
        self.folder_at(parents)?.contents.get(last)
    }

    /// Take the entry at `names` out, and its size and count back from every folder above it.
    /// Returns its sizes, or `None`, changing nothing, where there is no such entry: it can have
    /// gone from the tree while a person was asked about it.
    pub fn delete_path(&mut self, names: &[OsString]) -> Option<Sizes> {
        self.delete_below(names, 0)
    }

    pub(super) fn delete_below(&mut self, names: &[OsString], mut kept: usize) -> Option<Sizes> {
        let (last, parents) = names.split_last()?;
        let removed = self.folder_at_mut(parents)?.contents.remove(last)?;
        let sizes = removed.sizes();
        // A folder counts its own contents plus itself: every ancestor was incremented once for
        // the folder's entry and once for each entry inside it.
        let count = match &removed {
            FileOrFolder::Folder(folder) => folder.num_descendants + 1,
            FileOrFolder::File(_) => 1,
        };
        self.change_along(parents, |folder| {
            // Every name leaves the count, even above a surviving alias.
            if kept != 0 {
                kept -= 1;
            } else {
                folder.sizes = folder.sizes.saturating_sub(sizes);
            }
            folder.num_descendants = folder.num_descendants.saturating_sub(count);
            if let FileOrFolder::Folder(child) = &removed {
                folder.archive_descendants = folder
                    .archive_descendants
                    .saturating_sub(child.archive_descendants);
                if !child.archive {
                    folder.listing_balance += 1 - child.listing_balance;
                }
            }
        });
        if matches!(&removed, FileOrFolder::Folder(folder) if folder.num_descendants != 0) {
            crate::model::drop_later(removed);
        }
        Some(sizes)
    }
}

/// Proofs run by the Kani model checker (`make verify`), not by `cargo test`: every pair of
/// sizes, not a sample of them.
#[cfg(kani)]
mod proofs {
    use super::File;

    /// Both sizes of a file come back as they went in, whether the difference fits the 32-bit
    /// packing or boxes them: over every `(disk, apparent)` in `u64 × u64`.
    #[kani::proof]
    fn a_files_two_sizes_come_back_exact() {
        let disk: u64 = kani::any();
        let apparent: u64 = kani::any();
        let file = File::new(disk, apparent);
        assert_eq!(file.disk(), disk);
        assert_eq!(file.apparent(), apparent);
        assert_eq!(file.sizes().disk, u128::from(disk));
        assert_eq!(file.sizes().apparent, u128::from(apparent));
    }
}
