use ::std::collections::hash_map::Entry;
use ::std::ffi::OsStr;
use ::std::path::{Path, PathBuf};

use super::hash::FastMap;
use super::{Folder, Sizes};
use crate::scan::SharedBlocks;

/// A directory known to the ledger, addressed by its position in `HardLinks::dirs`.
///
/// Directories are interned so that the per-link work is integer comparison and pointer chasing
/// rather than path parsing: with a few hundred thousand hard links, several of which live in
/// dozens of folders each, comparing paths component by component was most of the cost of
/// building the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DirRef(pub(crate) u32);

impl DirRef {
    /// No directory: a folder the ledger has not been told about yet.
    pub const NONE: Self = Self(u32::MAX);
    /// The scan root.
    pub const ROOT: Self = Self(0);
}

struct Dir {
    parent: DirRef,
    depth: u32,
    /// Where this directory's ancestors start in `HardLinks::chains`: `depth` of them, from the
    /// root's child down to this directory itself. The root has none.
    chain: u32,
}

/// Folders holding links to one file, past which [`LinkedFile`] indexes the number of names
/// under each ancestor.
///
/// Charging a link against a list compares it with every folder already holding one, so a file
/// linked from N folders costs O(N² · depth) to build. A few files are linked from thousands of
/// folders — three on one whole-disk scan of macOS were linked from 20,000 folders between them —
/// and those alone took nearly a second. Below this, the list is smaller and no slower.
const INDEXED_AT: usize = 32;

/// A file reachable by more than one path, and where those paths were.
///
/// Kept small on purpose: there is one per hard-linked file in a hash map that every sighting
/// looks up, and on a tree with 170k of them the lookups miss cache. The
/// first three names fit inline, without a heap allocation per inode.
#[derive(Clone)]
struct LinkedFile {
    size: u64,
    /// The length that was actually charged before a later probe linked us to a clone.
    apparent: u64,
    /// One entry per name, including repeated folders, in the order they were found. Emptied when
    /// `charged` takes over.
    directories: Dirs,
    /// The number of names below each charged folder and all its
    /// ancestors — once `directories` outgrows [`INDEXED_AT`].
    charged: Option<Box<FastMap<DirRef, Names>>>,
    /// Whether a second name has been seen. A file whose link count was not known
    /// ([`crate::scan::LINKS_UNKNOWN`]) is tracked from its first name, and may have no other.
    linked: bool,
}

/// The folders holding links to one file: up to three in place, more on the heap. Most
/// hard-linked files have two or three names.
#[derive(Clone, Debug)]
enum Dirs {
    Few(u8, [DirRef; 3]),
    // Boxed so the enum stays sixteen bytes; the extra allocation is paid by the few files
    // linked from more than three folders, not by the map every sighting looks up.
    #[allow(clippy::box_collection)]
    Many(Box<Vec<DirRef>>),
}

impl Dirs {
    fn one(dir: DirRef) -> Self {
        Self::Few(1, [dir, DirRef::NONE, DirRef::NONE])
    }

    fn len(&self) -> usize {
        match self {
            Self::Few(count, _) => *count as usize,
            Self::Many(dirs) => dirs.len(),
        }
    }

    fn as_slice(&self) -> &[DirRef] {
        match self {
            Self::Few(count, dirs) => &dirs[..*count as usize],
            Self::Many(dirs) => dirs,
        }
    }

    fn push(&mut self, dir: DirRef) {
        match self {
            Self::Few(count, dirs) if (*count as usize) < dirs.len() => {
                dirs[*count as usize] = dir;
                *count += 1;
            }
            Self::Few(count, dirs) => {
                let mut many = dirs[..*count as usize].to_vec();
                many.push(dir);
                *self = Self::Many(Box::new(many));
            }
            Self::Many(dirs) => dirs.push(dir),
        }
    }

    fn remove(&mut self, dir: DirRef) -> Option<()> {
        let index = self.as_slice().iter().position(|&entry| entry == dir)?;
        match self {
            Self::Few(n, dirs) => {
                *n -= 1;
                dirs[index] = dirs[*n as usize];
            }
            Self::Many(dirs) => {
                dirs.swap_remove(index);
            }
        }
        Some(())
    }

    fn take(&mut self) -> Vec<DirRef> {
        let taken = self.as_slice().to_vec();
        *self = Self::Few(0, [DirRef::NONE; 3]);
        taken
    }
}

/// Charges each hard-linked file to any one folder at most once.
///
/// A folder's size answers "how much space is held under here", so the same blocks reached twice
/// within one folder must count once. Two links in sibling folders, though, each hold that space
/// on their own — while the parent they share still counts it once.
///
/// With `a/a`, `a/b` and `b/a` all links to the same 1 KiB file: `a` is 1 KiB, `b` is 1 KiB, and
/// the root containing both is 1 KiB.
pub struct HardLinks {
    files: FastMap<(u64, u64), LinkedFile>,
    /// The same ledger keyed on physical extent, for copy-on-write reflinks. Kept apart from
    /// `files` because an inode number and a block offset are unrelated numbers that would
    /// otherwise collide.
    reflinks: FastMap<(u64, u64), LinkedFile>,
    /// Equal physical runs can have different logical lengths (a trailing hole).
    /// Each distinct length contributes once per folder in apparent mode.
    lengths: FastMap<(u64, u64, u128), LinkedFile>,
    /// Once one alias reveals an extent, even names whose own probe failed
    /// must reach that extent in every containing directory.
    extents_by_inode: FastMap<(u64, u64, u64), u64>,
    /// Charges previously made independently for an inode and its clone.
    refunds: FastMap<DirRef, Sizes>,
    /// Interned directories; index 0 is the scan root (the empty relative path).
    dirs: Vec<Dir>,
    /// Every interned directory's ancestors, end to end; see `Dir::chain`.
    chains: Vec<DirRef>,
    /// Normalised relative directory path to its interned id.
    ids: FastMap<Box<OsStr>, DirRef>,
    /// Reused between calls to hold the normalised form of the path being interned.
    scratch: PathBuf,
}

const ROOT: DirRef = DirRef::ROOT;

impl Default for HardLinks {
    fn default() -> Self {
        let mut ids = FastMap::default();
        ids.insert(Box::from(OsStr::new("")), ROOT);
        Self {
            files: FastMap::default(),
            reflinks: FastMap::default(),
            lengths: FastMap::default(),
            extents_by_inode: FastMap::default(),
            refunds: FastMap::default(),
            dirs: vec![Dir {
                parent: ROOT,
                depth: 0,
                chain: 0,
            }],
            chains: Vec::new(),
            ids,
            scratch: PathBuf::new(),
        }
    }
}

/// Depth of the deepest folder that contains both directories: how many leading components
/// their paths share.
///
/// Each directory's ancestors are kept as an array, so this is the length of the two arrays'
/// common prefix — a few adjacent words compared, and for two directories that part company
/// near the root (two snapshots of the same tree, say) one or two. Walking up from each by
/// parent pointers until they met cost about 18 dependent loads a comparison, and with a file
/// linked from several folders compared against each of them, 126 loads a sighting: half of a
/// tree build with 734k sightings went there.
fn shared_depth(dirs: &[Dir], chains: &[DirRef], left: DirRef, right: DirRef) -> u32 {
    let chain = |dir: DirRef| {
        let dir = &dirs[dir.0 as usize];
        &chains[dir.chain as usize..dir.chain as usize + dir.depth as usize]
    };
    let shared = chain(left)
        .iter()
        .zip(chain(right))
        .take_while(|(a, b)| a == b)
        .count();
    super::profile::count(&super::profile::ANCESTOR_STEPS, shared as u64 + 1);
    shared as u32
}

/// An untracked alias can sit directly above tracked aliases on Windows.
/// A subtree count alone cannot tell whether the name being removed was charged.
#[derive(Clone, Copy, Default)]
struct Names {
    here: usize,
    subtree: usize,
}

/// Count every ancestor so a later unlink knows which still contain a name.
fn charge_ancestors(
    dirs: &[Dir],
    charged: &mut FastMap<DirRef, Names>,
    mut directory: DirRef,
) -> u32 {
    let mut depth = None;
    charged.entry(directory).or_default().here += 1;
    loop {
        let count = charged.entry(directory).or_default();
        if count.subtree != 0 && depth.is_none() {
            depth = Some(dirs[directory.0 as usize].depth);
        }
        count.subtree += 1;
        if directory == ROOT {
            return depth.unwrap_or_default();
        }
        directory = dirs[directory.0 as usize].parent;
        super::profile::count(&super::profile::ANCESTOR_STEPS, 1);
    }
}

impl HardLinks {
    /// Intern `directory`, a path relative to the scan root, so that links found in it can be
    /// charged with [`Self::charge_in`]. Resolve once per directory, not once per entry.
    ///
    /// Paths are compared component-wise, as [`Path`] equality is: `a/b`, `a/b/`, `a//b` and
    /// `a/./b` are one directory.
    pub fn directory(&mut self, directory: &Path) -> DirRef {
        let mut normalised = ::std::mem::take(&mut self.scratch);
        normalised.clear();
        normalised.extend(directory.components());
        let id = self.intern_normalised(&normalised);
        self.scratch = normalised;
        id
    }

    /// How deep `directory` is below the scan root, which is depth 0.
    #[must_use]
    pub fn depth_of(&self, directory: DirRef) -> usize {
        self.dirs[directory.0 as usize].depth as usize
    }

    /// [`Self::directory`] for a path already in the normalised form `components()` yields.
    fn intern_normalised(&mut self, directory: &Path) -> DirRef {
        let key = directory.as_os_str();
        if let Some(&id) = self.ids.get(key) {
            return id;
        }
        let parent = match directory.parent() {
            Some(parent) => self.intern_normalised(parent),
            None => ROOT,
        };
        let id = self.child(parent);
        self.ids.insert(Box::from(key), id);
        id
    }

    /// A new directory directly under `parent`, which is how the tree names its folders to the
    /// ledger: no path, no hashing — the folder keeps the id it is given and hands it back with
    /// every link found in it. ([`Self::directory`] is the same by path, for callers that have
    /// only that.)
    pub fn child(&mut self, parent: DirRef) -> DirRef {
        debug_assert_ne!(parent, DirRef::NONE, "a child of no directory");
        let id = DirRef(u32::try_from(self.dirs.len()).expect("fewer than 2^32 directories"));
        let above = &self.dirs[parent.0 as usize];
        let depth = above.depth + 1;
        let chain = u32::try_from(self.chains.len()).expect("ancestor chains fit in 4 Gi entries");
        let parent_chain = above.chain as usize..above.chain as usize + above.depth as usize;
        self.chains.extend_from_within(parent_chain);
        self.chains.push(id);
        self.dirs.push(Dir {
            parent,
            depth,
            chain,
        });
        id
    }

    /// `directory`'s ancestors below the root, from the root's child down to `directory` itself:
    /// the one at index `i` is at depth `i + 1`.
    #[must_use]
    pub fn ancestors(&self, directory: DirRef) -> &[DirRef] {
        let dir = &self.dirs[directory.0 as usize];
        &self.chains[dir.chain as usize..dir.chain as usize + dir.depth as usize]
    }

    /// How many directories the ledger knows: one more than the largest id it has given out.
    #[must_use]
    pub fn directories(&self) -> usize {
        self.dirs.len()
    }

    /// Record a link to `inode`, of `size` bytes, found in `directory` (relative to the scan root).
    ///
    /// Returns the depth of the deepest folder that has already been charged for this file, so
    /// that the caller charges only the folders below it. `None` means no folder has been charged
    /// yet and the whole path should be.
    ///
    /// The answer is the longest prefix `directory` shares with *any* folder already holding a
    /// link, not with all of them at once: a folder is already charged exactly when it is an
    /// ancestor of some earlier link, and collapsing the earlier links into a single common
    /// ancestor would forget the deeper folders among them.
    pub fn charge(&mut self, shared: SharedBlocks, size: u64, directory: &Path) -> Option<usize> {
        let directory = self.directory(directory);
        self.charge_in(shared, size, directory)
    }

    /// [`Self::charge`] for a directory already interned with [`Self::directory`].
    ///
    /// # Panics
    ///
    /// If `directory` came from a different `HardLinks`, whose ids mean nothing here.
    pub fn charge_in(
        &mut self,
        shared: SharedBlocks,
        size: u64,
        directory: DirRef,
    ) -> Option<usize> {
        self.charge_disk(shared, 0, Sizes::of(size, size), directory)
    }

    /// The two ledgers each describe a prefix of the same ancestry. Their union
    /// is the deeper prefix. The length ledger is independent of both.
    fn charge_disk(
        &mut self,
        shared: SharedBlocks,
        space: u64,
        sizes: Sizes,
        directory: DirRef,
    ) -> Option<usize> {
        let inode = match shared {
            SharedBlocks::Inode(inode) | SharedBlocks::LinkedExtent { inode, .. } => Self::record(
                self.files.entry((space, inode)),
                &self.dirs,
                &self.chains,
                sizes,
                directory,
            ),
            SharedBlocks::Extent(_) => None,
        };
        let extent = match shared {
            SharedBlocks::Extent(physical) | SharedBlocks::LinkedExtent { physical, .. } => {
                Self::record(
                    self.reflinks.entry((physical, sizes.disk as u64)),
                    &self.dirs,
                    &self.chains,
                    sizes,
                    directory,
                )
            }
            SharedBlocks::Inode(_) => None,
        };
        inode.max(extent)
    }

    /// Number of leading folders, including the root, still holding another
    /// name for this file. Removing the last name releases its full path.
    pub(super) fn unlink(&mut self, space: u64, inode: u64, sizes: Sizes, dir: DirRef) -> usize {
        let key = (space, inode);
        let Some(file) = self.files.get_mut(&key) else {
            return 0;
        };
        if u128::from(file.size) != sizes.disk || dir == DirRef::NONE {
            return 0;
        }
        let mut kept = 0;
        if let Some(counts) = &mut file.charged {
            let Some(names) = counts.get_mut(&dir).filter(|names| names.here != 0) else {
                return 0;
            };
            names.here -= 1;
            let mut at = dir;
            loop {
                let Some(count) = counts.get_mut(&at) else {
                    return 0;
                };
                count.subtree -= 1;
                if count.subtree == 0 {
                    counts.remove(&at);
                } else if kept == 0 {
                    kept = self.dirs[at.0 as usize].depth as usize + 1;
                }
                if at == ROOT {
                    break;
                }
                at = self.dirs[at.0 as usize].parent;
            }
            file.linked = counts.get(&ROOT).is_some_and(|count| count.subtree > 1);
        } else {
            if file.directories.remove(dir).is_none() {
                return 0;
            }
            for &other in file.directories.as_slice() {
                kept = kept.max(shared_depth(&self.dirs, &self.chains, dir, other) as usize + 1);
            }
            file.linked = file.directories.len() > 1;
        }
        if kept == 0 {
            self.files.remove(&key);
        }
        kept
    }

    /// Immediate accounting charges only the previously uncharged path suffix.
    pub(super) fn add_sizes(
        &mut self,
        shared: SharedBlocks,
        space: u64,
        size: Sizes,
        dir: DirRef,
        totals: &mut [Sizes],
    ) {
        for (charged, portion) in self.charge_sizes(shared, space, size, dir) {
            if !portion.is_zero() {
                for total in totals.iter_mut().skip(charged.map_or(0, |depth| depth + 1)) {
                    *total += portion;
                }
            }
        }
    }

    // A late successful probe can connect two groups already charged. Import
    // the inode's prior locations into both extent ledgers. Their intersections
    // are exactly the folders that have already paid twice.
    fn resolve_extent(&mut self, shared: SharedBlocks, space: u64, sizes: Sizes) -> SharedBlocks {
        let allocation = sizes.disk as u64;
        let (inode, physical) = match shared {
            SharedBlocks::Extent(_) => return shared,
            SharedBlocks::Inode(inode) => {
                return self
                    .extents_by_inode
                    .get(&(space, inode, allocation))
                    .map_or(shared, |&physical| SharedBlocks::LinkedExtent {
                        inode,
                        physical,
                    });
            }
            SharedBlocks::LinkedExtent { inode, physical } => (inode, physical),
        };
        let Entry::Vacant(slot) = self.extents_by_inode.entry((space, inode, allocation)) else {
            return shared;
        };
        slot.insert(physical);
        let Some(prior) = self
            .files
            .get(&(space, inode))
            .filter(|file| file.size == allocation)
        else {
            return shared;
        };
        Self::connect(
            self.reflinks.entry((physical, allocation)),
            prior,
            Sizes::new(sizes.disk, 0),
            &self.dirs,
            &mut self.refunds,
        );
        // A trailing hole may have grown between the failed and successful
        // probes. Only refund a duplicate of the earlier logical length.
        let apparent = u128::from(prior.apparent);
        Self::connect(
            self.lengths.entry((physical, allocation, apparent)),
            prior,
            Sizes::new(0, apparent),
            &self.dirs,
            &mut self.refunds,
        );
        shared
    }

    fn connect<K>(
        entry: Entry<'_, K, LinkedFile>,
        prior: &LinkedFile,
        amount: Sizes,
        dirs: &[Dir],
        refunds: &mut FastMap<DirRef, Sizes>,
    ) {
        match entry {
            Entry::Vacant(slot) => {
                slot.insert(prior.clone());
            }
            Entry::Occupied(mut slot) => {
                let current = slot.get_mut();
                let mut paid = current.charged.take().unwrap_or_default();
                for dir in current.directories.take() {
                    charge_ancestors(dirs, &mut paid, dir);
                }
                let mut incoming = FastMap::default();
                let also_paid = prior.charged.as_deref().unwrap_or_else(|| {
                    for &dir in prior.directories.as_slice() {
                        charge_ancestors(dirs, &mut incoming, dir);
                    }
                    &incoming
                });
                for (&dir, &count) in also_paid {
                    let names = paid.entry(dir).or_default();
                    if names.subtree != 0 {
                        *refunds.entry(dir).or_insert(Sizes::ZERO) += amount;
                    }
                    names.subtree += count.subtree;
                    names.here += count.here;
                }
                current.charged = Some(paid);
            }
        }
    }

    /// Each affected path contains its ancestors. Stop at the first unaffected
    /// directory, and avoid a tree traversal for a root-only correction.
    pub(super) fn refund_duplicates(&mut self, folder: &mut Folder) {
        if self.refunds.is_empty() {
            return;
        }
        if let Some(amount) = self.refunds.remove(&folder.dir) {
            folder.sizes = folder.sizes.saturating_sub(amount);
            if !self.refunds.is_empty() {
                for child in folder.contents.folders_mut() {
                    self.refund_duplicates(child);
                    if self.refunds.is_empty() {
                        break;
                    }
                }
            }
        }
    }

    /// Give each size the depth through which that size was already counted.
    /// Most entries agree on a single depth and need only one walk of the path.
    pub(super) fn charge_sizes(
        &mut self,
        shared: SharedBlocks,
        space: u64,
        sizes: Sizes,
        directory: DirRef,
    ) -> [(Option<usize>, Sizes); 2] {
        let allocation = u64::try_from(sizes.disk).unwrap_or(u64::MAX);
        let shared = self.resolve_extent(shared, space, sizes);
        let disk = self.charge_disk(shared, space, sizes, directory);
        if let SharedBlocks::Extent(physical) | SharedBlocks::LinkedExtent { physical, .. } = shared
        {
            let apparent = Self::record(
                self.lengths.entry((physical, allocation, sizes.apparent)),
                &self.dirs,
                &self.chains,
                sizes,
                directory,
            );
            if apparent != disk {
                return [
                    (disk, Sizes::new(sizes.disk, 0)),
                    (apparent, Sizes::new(0, sizes.apparent)),
                ];
            }
        }
        [(disk, sizes), (None, Sizes::ZERO)]
    }

    fn record<K>(
        entry: Entry<'_, K, LinkedFile>,
        dirs: &[Dir],
        chains: &[DirRef],
        sizes: Sizes,
        directory: DirRef,
    ) -> Option<usize> {
        let size = sizes.disk as u64;
        match entry {
            Entry::Occupied(mut seen) => {
                let seen = seen.get_mut();
                if seen.size != size {
                    // Even within one filesystem a file may change during a scan.
                    // Two different sizes cannot be the same file, so charge this one in full.
                    //
                    // For a reflink the same guard means something slightly different: two files
                    // that begin with the same physical extent but differ in length are only
                    // partly the same blocks, and counting them as one would understate. Charging
                    // in full is the conservative half of that trade.
                    return None;
                }
                seen.linked = true;
                if let Some(charged) = &mut seen.charged {
                    return Some(charge_ancestors(dirs, charged, directory) as usize);
                }
                let mut deepest = 0;
                super::profile::count(
                    &super::profile::LINK_COMPARISONS,
                    seen.directories.len() as u64,
                );
                for &existing in seen.directories.as_slice() {
                    if existing == directory {
                        // Still record this name. One unlink must leave the
                        // charge in place while any other name survives.
                        deepest = dirs[directory.0 as usize].depth;
                        break;
                    }
                    deepest = deepest.max(shared_depth(dirs, chains, existing, directory));
                }
                seen.directories.push(directory);
                if seen.directories.len() > INDEXED_AT {
                    let mut charged = FastMap::default();
                    for existing in seen.directories.take() {
                        charge_ancestors(dirs, &mut charged, existing);
                    }
                    seen.charged = Some(Box::new(charged));
                }
                Some(deepest as usize)
            }
            Entry::Vacant(slot) => {
                slot.insert(LinkedFile {
                    size,
                    apparent: sizes.apparent as u64,
                    directories: Dirs::one(directory),
                    charged: None,
                    linked: false,
                });
                None
            }
        }
    }

    /// Number of distinct files the scan has seen under more than one name, for reporting and
    /// tests. A file whose other names lie outside the scan is not counted.
    #[must_use]
    pub fn tracked(&self) -> usize {
        self.files.values().filter(|file| file.linked).count()
    }

    /// Number of distinct reflinked files the scan has seen, counted once however many copies
    /// share their blocks.
    #[must_use]
    pub fn tracked_reflinks(&self) -> usize {
        self.reflinks.len()
    }
}
