use ::std::collections::HashSet;
use ::std::ffi::{OsStr, OsString};
use ::std::path::{Component, Path, PathBuf};

use crate::model::{
    BuildProfile, DirRef, FileOrFolder, FileToDelete, Folder, HardLinks, SizeKind, Sizes,
};
use ::std::sync::Arc;
use ::std::time::Instant;

use super::profile;

use crate::scan::{DirEntries, DirSummary, EntryMeta, NamedEntry, SharedBlocks, below_root};

/// How many leading path components `last` and `now` share, on their bytes: both are relative
/// paths in the form `components()` yields, so a common byte prefix that ends at a separator
/// (or at the end of one of them) is a common component prefix. Parsing components costs more
/// than the lookups it would save.
fn shared_components(last: &OsStr, now: &OsStr) -> usize {
    let (last, now) = (last.as_encoded_bytes(), now.as_encoded_bytes());
    let is_sep = |byte: u8| byte.is_ascii() && ::std::path::is_separator(byte as char);
    let mut common = last.iter().zip(now).take_while(|(a, b)| a == b).count();
    let at_boundary = |bytes: &[u8], at: usize| at == bytes.len() || is_sep(bytes[at]);
    while common > 0 && !(at_boundary(last, common) && at_boundary(now, common)) {
        common -= 1;
    }
    if common == 0 {
        return 0;
    }
    now[..common].iter().filter(|&&b| is_sep(b)).count() + 1
}

/// The folder at `path` below `folder`, made, with those on the way, where there is none.
fn folder_made<'a>(folder: &'a mut Folder, path: &[String]) -> &'a mut Folder {
    path.iter().fold(folder, |folder, name| {
        folder.contents.folder_or_insert(name.as_ref())
    })
}

/// A ZIP subtree prepared off the drawing thread, ready to install in the model.
#[derive(Debug)]
pub struct ArchiveContents(Box<Folder>);

impl ArchiveContents {
    /// Keep the backing file number from the same handle that supplied the index.
    pub fn read(path: &Path) -> std::io::Result<(Self, bool)> {
        Self::read_checked(path).map_err(|(error, _)| error)
    }

    /// Even an invalid index may have come from a new occupant of this path.
    /// Preserve the opened file's stamp so the viewer need not do I/O.
    pub fn read_checked(
        path: &Path,
    ) -> Result<(Self, bool), (std::io::Error, crate::archive::FailedRead)> {
        use crate::archive::{FailedRead, Stamp};
        let mut file = crate::os::open_archive(path).map_err(|error| {
            let status = match path.symlink_metadata() {
                Ok(meta) if meta.is_dir() => FailedRead::Changed,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    FailedRead::Changed
                }
                _ => FailedRead::Unavailable,
            };
            (error, status)
        })?;
        let stamp = Stamp::of(&file).map_err(|e| (e, FailedRead::Unavailable))?;
        let index = crate::archive::index_from(&mut file);
        if Stamp::of(&file).map_err(|e| (e, FailedRead::Unavailable))? != stamp {
            return Err((
                std::io::Error::other("archive changed while reading its index"),
                FailedRead::Changed,
            ));
        }
        let index = index.map_err(|e| (e, FailedRead::Invalid(stamp)))?;
        let mut contents = Self::new(&index.members);
        contents.0.archive_stamp = Some(Box::new(stamp));
        Ok((contents, index.truncated))
    }

    #[must_use]
    pub fn new(members: &[crate::archive::Member]) -> Self {
        // A zip can name `a` a file and also hold `a/b`, or name one entry twice: a file where a
        // folder is would end the build (a file in the middle of a path), and a name twice would
        // count twice. The first of a name is kept, and a file where a folder is is left out.
        //
        // So every folder is made first, and a file is placed only where nothing is yet. Folders
        // on the way are not counted, only those the index lists, each once. All of it is linear
        // in the paths' length: a set of every folder's path hashed each of a path's prefixes
        // whole, and one entry 32,700 folders deep took 10.8 s on the drawing thread.
        let mut inside = Folder::default();
        for member in members.iter().filter(|member| !member.path.is_empty()) {
            let depth = member.path.len() - usize::from(!member.is_dir);
            folder_made(&mut inside, &member.path[..depth]);
        }
        let mut listed: HashSet<&[String]> = HashSet::new();
        for member in members.iter().filter(|member| !member.path.is_empty()) {
            let new = match member.path.split_last() {
                Some((name, folders)) if !member.is_dir => !folder_made(&mut inside, folders)
                    .contents
                    .contains_key(name.as_ref()),
                _ => listed.insert(&member.path),
            };
            if !new {
                continue;
            }
            let meta = if member.is_dir {
                EntryMeta {
                    is_dir: true,
                    ..EntryMeta::default()
                }
            } else {
                EntryMeta {
                    size: member.compressed,
                    apparent: member.compressed,
                    ..EntryMeta::default()
                }
            };
            inside.add_entry(meta, member.path.iter());
        }
        Self(Box::new(inside))
    }
}

/// Shared-block sightings a tree has put off charging: one entry per directory that held any,
/// with its ledger id, the block identity, the directory's inode namespace and both sizes.
type Sightings = Vec<(DirRef, Vec<(SharedBlocks, u64, Sizes)>)>;

#[derive(Clone, Copy, Default)]
struct Listing {
    complete: bool,
    failed: bool,
    space: u64,
    opened_inode: u64,
}

impl Listing {
    fn record(
        self,
        folder: &mut Folder,
        unlisted: crate::scan::Unlisted,
        names: &[u8],
        entries: &[NamedEntry],
    ) {
        if self.space != 0 {
            folder.scanned_device = self.space;
        }
        if !unlisted.is_zero() {
            folder
                .fill_fingerprint
                .get_or_insert_with(Box::default)
                .inode = self.opened_inode;
            folder.unlisted.size += unlisted.size;
            folder.unlisted.apparent += unlisted.apparent;
            folder.unlisted.count += unlisted.count;
        }
        if let Some(saved) = &mut folder.fill_fingerprint {
            for entry in entries {
                let meta = entry.meta;
                if !meta.is_dir && (meta.links != 1 || meta.shared_extent != 0) {
                    // SAFETY: the range is a whole name from DirEntries::push.
                    let name =
                        unsafe { OsStr::from_encoded_bytes_unchecked(&names[entry.name_range()]) };
                    saved
                        .sharing
                        .insert(name.to_os_string(), (meta.links, meta.shared_extent));
                }
            }
        }
    }
}

pub struct FileTree {
    pub current_folder_names: Vec<OsString>,
    /// Estimated sizes of permanent deletions this session, for the title.
    pub space_freed: Sizes,
    /// Charge removed from the tree since the volume reading, for [`Self::outside_scan`].
    /// A whole rescan resets this comparison and carries over the session estimate.
    freed_since_scan: Sizes,
    /// Which size the totals below report. The tree holds both; this is only which is shown.
    pub shown: SizeKind,
    pub failed_to_read: u64,
    /// Why they failed, as far as the walker could say (`duscape --issues`).
    pub issues: crate::scan::Issues,
    /// Bytes in use on the volume the scan covered, when it covered a whole volume in disk-usage
    /// mode and stayed on it, so that the two are comparable. See [`Self::outside_scan`].
    pub volume_used: Option<u128>,
    /// The scan root is on another machine (`duscape_scan::is_network`): its volume is the
    /// server's, holding the server's other shares too, so what of it the scan did not find is
    /// no space the scan missed ([`FileTree::outside_scan`] says nothing). What the scan counted
    /// beyond it is still said ([`FileTree::counted_beyond_volume`]): a share's snapshots.
    pub on_network: bool,
    /// Built from a saved scan as it was, so a catch-up is owed: the viewer starts one
    /// (`Cache::CatchUp`), and the tree that replaces this one is current.
    pub from_saved_scan: bool,
    /// The volume's local snapshots, once noted ([`Self::note_snapshots`]): `None` until a
    /// viewer has asked, which it does once nothing else is being read.
    pub snapshots: Option<crate::snapshots::Noted>,
    /// Append as directories arrive. Only a removal before the archive pass needs a
    /// second look at the paths. See [`Self::archives`].
    archives: Vec<PathBuf>,
    archives_dirty: bool,
    graft_prepared: bool,
    recount_after_removal: bool,
    /// What the system says it could free on the volume a scan of its root covered — its
    /// snapshots and purgeable files ([`crate::os::volume_purgeable`]), asked when the tree was
    /// built, off the thread that draws: a bound on the unseen space snapshots hold.
    pub purgeable: Option<u64>,
    pub path_in_filesystem: PathBuf,
    base_folder: Folder,
    hard_links: HardLinks,
    /// Reused between calls: how much size to add at each depth from the base folder down.
    size_at_depth: Vec<Sizes>,
    /// Reused between calls: the way to the directory being added, by position at each level.
    positions: Vec<usize>,
    /// The directory added last, relative to the root: the next one usually shares most of its
    /// path, and `positions` is trusted that far.
    last_dir: PathBuf,
    /// When set, shared blocks are counted in full and noted here instead of being charged, so
    /// that several trees built in parallel can be merged and then reconciled once. `None` is the
    /// ordinary tree, which charges as it goes.
    deferred: Option<Sightings>,
    /// Where the build's time went, kept only when [`profile::enable`] was called first.
    profile: Option<Box<BuildProfile>>,
}

impl FileTree {
    pub fn new(mut base_folder: Folder, path_in_filesystem: impl AsRef<Path>) -> Self {
        let path_in_filesystem = crate::os::canonical_root(path_in_filesystem.as_ref());
        base_folder.dir = DirRef::ROOT;
        Self {
            base_folder,
            current_folder_names: Vec::new(),
            path_in_filesystem,
            space_freed: Sizes::ZERO,
            freed_since_scan: Sizes::ZERO,
            shown: SizeKind::Disk,
            failed_to_read: 0,
            issues: crate::scan::Issues::default(),
            volume_used: None,
            on_network: false,
            from_saved_scan: false,
            snapshots: None,
            archives: Vec::new(),
            archives_dirty: false,
            graft_prepared: false,
            recount_after_removal: false,
            purgeable: None,
            hard_links: HardLinks::default(),
            size_at_depth: Vec::new(),
            positions: Vec::new(),
            last_dir: PathBuf::new(),
            deferred: None,
            profile: profile::enabled().then(Box::default),
        }
    }

    /// A tree that counts shared blocks in full and remembers where it saw them, for building in
    /// parallel. Call [`Self::replay_deferred`] on the merged result to make the sizes right.
    pub fn deferring_shared_blocks(base_folder: Folder, path_in_filesystem: PathBuf) -> Self {
        let mut tree = Self::new(base_folder, path_in_filesystem);
        tree.deferred = Some(Vec::new());
        tree
    }

    /// Fold another tree of the same scan root into this one.
    ///
    /// The other tree's folders add to this one's, and its deferred sightings — if either side
    /// has any — are carried over so that one `replay_deferred` on the result settles everything.
    pub fn merge_from(&mut self, mut other: Self) {
        self.graft_prepared = false;
        self.archives.append(&mut other.archives);
        self.archives_dirty |= other.archives_dirty;
        // The other tree's folders get ids in this tree's ledger as they come in; `remap` says
        // what each of their old ids became, so their sightings can follow.
        let mut remap = vec![DirRef::NONE; other.hard_links.directories()];
        self.base_folder.merge_into(
            other.base_folder,
            DirRef::NONE,
            &mut self.hard_links,
            &mut remap,
        );
        self.failed_to_read += other.failed_to_read;
        self.issues.merge(other.issues);
        if let Some(theirs) = other.deferred {
            let mine = self.deferred.get_or_insert_with(Vec::new);
            mine.reserve(theirs.len());
            for (dir, shared) in theirs {
                let dir = remap.get(dir.0 as usize).copied().unwrap_or(DirRef::NONE);
                debug_assert_ne!(
                    dir,
                    DirRef::NONE,
                    "a sighting in a folder the merge never saw"
                );
                if dir != DirRef::NONE {
                    mine.push((dir, shared));
                }
            }
        }
        if let (Some(mine), Some(theirs)) = (&mut self.profile, &other.profile) {
            mine.merge(theirs);
        }
    }

    /// The build's profile, with the process-wide counters folded in, if profiling was on when
    /// this tree was made. Take it once the tree is finished: merged, replayed, refined.
    pub fn take_profile(&mut self) -> Option<BuildProfile> {
        let mut profile = self.profile.take()?;
        profile.collect_globals();
        Some(*profile)
    }

    /// Charge every shared block this tree deferred, and take back what was over-counted.
    ///
    /// During a deferred build each shared entry was added in full to every ancestor. Charging it
    /// now says which of those ancestors — from the root down to some depth — had already counted
    /// the same blocks through another path; those give the size back. The ledger's answers are
    /// order-independent, so replaying in shard order rather than arrival order lands on the same
    /// per-folder sizes an ordinary tree would have. Afterwards the tree is an ordinary tree.
    pub fn replay_deferred(&mut self) {
        let Some(sightings) = self.deferred.take() else {
            return;
        };
        let started = self.profile.as_ref().map(|_| Instant::now());
        let (mut replayed, mut taken_back, mut directories) = (0u64, 0u64, 0u64);
        // What each folder, by ledger id, has to give back: added up here, taken back from the
        // tree in one pass at the end rather than by walking down to every folder for every
        // sighting.
        let mut amounts = vec![Sizes::ZERO; self.hard_links.directories()];
        for (dir, shared) in sightings {
            directories += 1;
            let depth = self.hard_links.depth_of(dir);
            for (blocks, space, sizes) in shared {
                replayed += 1;
                let charges = self.hard_links.charge_sizes(blocks, space, sizes, dir);
                taken_back += u64::from(charges[0].0.is_some());
                for (charged, sizes) in charges {
                    let Some(charged) = charged else { continue };
                    // The root and the ancestors down to depth `charged` had already counted
                    // these blocks through another path.
                    amounts[DirRef::ROOT.0 as usize] += sizes;
                    for ancestor in &self.hard_links.ancestors(dir)[..charged.min(depth)] {
                        amounts[ancestor.0 as usize] += sizes;
                    }
                }
            }
        }
        let charged = started.map(|started| started.elapsed());
        self.base_folder.take_back(&amounts);
        self.hard_links.refund_duplicates(&mut self.base_folder);
        if let (Some(profile), Some(started), Some(charged)) = (&mut self.profile, started, charged)
        {
            profile.replay += started.elapsed();
            profile.replay_charge += charged;
            profile.replay_take_back += started.elapsed().saturating_sub(charged);
            profile.replay_sightings += replayed;
            profile.replay_taken_back += taken_back;
            profile.replay_directories += directories;
        }
    }
    /// Fold in what the second pass found (the second pass, `duscape_scan::refine`): small files counted in full
    /// by the walk whose blocks turn out to be held elsewhere in the tree too. Returns how many
    /// were taken back from some folder — zero when nothing on screen can have changed, as for
    /// the first sighting of any set of blocks, which stays counted where it is.
    ///
    /// A file that is gone from the tree, or has changed size, since it was noted — deleted in the
    /// meantime, or rescanned — is left alone, so each finding is applied to the file it is about
    /// or not at all. Each must be applied once: a second time would take a file's size back
    /// twice.
    pub fn apply_found(&mut self, found: &[crate::scan::Found]) -> usize {
        self.graft_prepared = false;
        let mut charged_files = 0;
        for directory in found {
            let Some(relative) = self.relative_to_root(&directory.dir) else {
                continue;
            };
            let names: Vec<OsString> = relative
                .components()
                .map(|component| component.as_os_str().to_os_string())
                .collect();
            let Some(folder) = self.base_folder.folder_at(&names) else {
                continue;
            };
            let present: Vec<&crate::scan::FoundFile> = directory
                .files
                .iter()
                .filter(|found| match folder.contents.get(&found.name) {
                    Some(FileOrFolder::File(file)) => file.sizes() == found.sizes,
                    // The archive worker can finish before the second pass. Its virtual
                    // folder still represents the exact same file for block accounting.
                    Some(FileOrFolder::Folder(folder)) => {
                        folder.is_archive() && folder.sizes == found.sizes
                    }
                    None => false,
                })
                .collect();
            if present.is_empty() {
                continue;
            }
            let depth = names.len();
            // The folder exists (just found), so this makes nothing: it only gives the folders
            // on the way their ids, where they have none yet.
            let mut positions = ::std::mem::take(&mut self.positions);
            let dir_ref = self.base_folder.resolve_path(
                names.iter().map(OsString::as_os_str),
                &mut self.hard_links,
                &mut positions,
            );
            self.positions = positions;
            // The first sighting matters too. A later sighting in a sibling can share it.
            self.base_folder
                .change_along(&names, |folder| folder.needs_recount = true);
            for found in present {
                let charges = self.hard_links.charge_sizes(
                    SharedBlocks::Extent(found.identity),
                    0,
                    found.sizes,
                    dir_ref,
                );
                charged_files += usize::from(charges[0].0.is_some());
                for (charged, sizes) in charges {
                    let Some(charged) = charged else { continue };
                    self.base_folder
                        .change_along(&names[..charged.min(depth)], |folder| {
                            folder.sizes = folder.sizes.saturating_sub(sizes);
                        });
                }
            }
        }
        charged_files
    }
    /// The whole tree's size, of the kind [`Self::shown`].
    pub fn get_total_size(&self) -> u128 {
        self.base_folder.sizes.get(self.shown)
    }
    /// The whole tree's sizes, of both kinds.
    pub fn total_sizes(&self) -> Sizes {
        self.base_folder.sizes
    }
    pub fn get_total_descendants(&self) -> u64 {
        self.base_folder.num_descendants
    }
    pub(crate) fn archive_stamp(&self, relative: &[OsString]) -> Option<crate::archive::Stamp> {
        self.base_folder
            .folder_at(relative)?
            .archive_stamp
            .as_deref()
            .copied()
    }

    /// The scanned directory at a path from the root.
    #[must_use]
    pub fn scanned_inode(&self, relative: &[OsString]) -> Option<u64> {
        self.base_folder
            .folder_at(relative)
            .map(Folder::scanned_inode)
    }

    pub fn get_current_folder(&self) -> &Folder {
        self.base_folder
            .folder_at(&self.current_folder_names)
            // Something in current_folder_names is no folder of the tree: a corrupted state.
            .expect("the current folder is in the tree")
    }
    pub fn get_current_folder_size(&self) -> u128 {
        self.get_current_folder().sizes.get(self.shown)
    }
    pub fn get_current_path(&self) -> PathBuf {
        let mut full_path = PathBuf::from(&self.path_in_filesystem);
        for folder in &self.current_folder_names {
            full_path.push(folder);
        }
        full_path
    }
    pub fn item_in_current_folder(&self, item_name: &OsStr) -> Option<&FileOrFolder> {
        self.get_current_folder().contents.get(item_name)
    }
    /// Whether an entry at this path from the scan root remains in the tree.
    #[must_use]
    pub fn contains_path(&self, relative: &[OsString]) -> bool {
        self.base_folder.path(relative).is_some()
    }
    /// The number of components before an expanded archive in this path. Even after
    /// the backing file disappears, its containing directory is the one to rescan.
    #[must_use]
    pub fn archive_depth(&self, relative: &[OsString]) -> Option<usize> {
        let mut folder = &self.base_folder;
        for (depth, name) in relative.iter().enumerate() {
            let FileOrFolder::Folder(child) = folder.contents.get(name)? else {
                return None;
            };
            if child.is_archive() {
                return Some(depth);
            }
            folder = child;
        }
        None
    }
    pub fn enter_folder(&mut self, folder_name: &OsStr) {
        self.current_folder_names.push(folder_name.to_os_string());
    }
    pub fn leave_folder(&mut self) -> bool {
        // true => succeeded, false => at base folder
        self.current_folder_names.pop().is_some()
    }
    /// A whole scan already reflects the removal in its volume reading.
    pub fn note_freed_before_scan(&mut self, sizes: Sizes) {
        self.space_freed += sizes;
    }

    /// Count `sizes` as freed by a delete since the volume reading.
    pub fn note_freed(&mut self, sizes: Sizes) {
        self.note_removal(sizes, sizes);
    }

    /// Keep the session estimate separate from the charge lost from the tree.
    pub fn note_removal(&mut self, estimate: Sizes, charge: Sizes) {
        self.note_freed_before_scan(estimate);
        self.freed_since_scan += charge;
    }
    pub fn delete_file(&mut self, file_to_delete: &FileToDelete) {
        self.remove_path(&file_to_delete.path_to_file);
    }
    /// Space in use on the volume that the scan did not find: folders it could not read, and what
    /// no directory lists — filesystem metadata, shadow copies, snapshots.
    ///
    /// `None` unless [`Self::volume_used`] was recorded, and zero when the scan found as much as
    /// the volume reports. Include the charge that has left the tree since the reading so
    /// deletions do not change the comparison. The session estimate is reported separately.
    ///
    /// Only while sizes on disk are shown: the volume's figure is blocks, and lengths are not
    /// comparable with it.
    pub fn outside_scan(&self) -> Option<u128> {
        let (used, found) = self.volume_comparison()?;
        Some(used.saturating_sub(found))
    }
    /// Bytes the scan counted beyond what the volume holds: blocks the walker could not see
    /// were shared between files or compressed. A network share has no comparable volume usage.
    pub fn counted_beyond_volume(&self) -> Option<u128> {
        let (used, found) = self.volume_comparison()?;
        found.checked_sub(used).filter(|&bytes| bytes != 0)
    }

    fn volume_comparison(&self) -> Option<(u128, u128)> {
        if self.shown != SizeKind::Disk || self.on_network {
            return None;
        }
        let found = self.base_folder.sizes.disk + self.freed_since_scan.disk;
        self.volume_used.map(|used| (used, found))
    }

    /// How many distinct files the scan has seen under more than one name.
    pub fn hard_linked_files(&self) -> usize {
        self.hard_links.tracked()
    }
    /// How many distinct reflinked files the scan has seen, counted once per set of shared blocks.
    pub fn reflinked_files(&self) -> usize {
        self.hard_links.tracked_reflinks()
    }
    /// Add a directory's outline — its subfolders and its files' total — without its files.
    ///
    /// This is the live view while the real tree is built on other threads: cheap enough to run
    /// on the rendering thread for every directory as it is scanned, and enough to show every
    /// folder with a running size. Files appear when the finished tree takes this one's place.
    /// Shared blocks are counted in full here, so sizes can run a little high until then.
    pub fn add_summary(&mut self, summary: DirSummary) {
        let DirSummary {
            dirs,
            files_size,
            files_apparent,
            entries,
        } = summary;
        let (dir_path, names, dir_entries) = dirs.into_parts();
        let Some(relative) = self.relative_to_root(&dir_path) else {
            return;
        };
        let depth = relative.components().count();
        let file_count = entries.saturating_sub(dir_entries.len() as u64);
        self.size_at_depth.clear();
        self.size_at_depth
            .resize(depth + 1, Sizes::of(files_size, files_apparent));
        self.base_folder.add_dir_entries(
            relative.components().map(Component::as_os_str),
            names,
            dir_entries,
            &self.size_at_depth,
            file_count,
        );
    }

    /// Carry over where `other` had navigated to, if that folder exists here; back to the root
    /// if it does not.
    pub fn adopt_navigation_from(&mut self, other: &Self) {
        self.current_folder_names
            .clone_from(&other.current_folder_names);
        if !self.current_folder_exists() {
            self.current_folder_names.clear();
        }
        self.space_freed = other.space_freed;
        self.shown = other.shown;
    }

    /// A partial rescan cannot replace shared-block charges or subtract a subtree's failures
    /// from the bounded report. Check both the old subtree and its proposed replacement.
    #[must_use]
    pub fn needs_recount(&self, relative: &[OsString]) -> bool {
        self.base_folder
            .folder_at(relative)
            .is_some_and(|folder| folder.needs_recount)
            || (relative.is_empty() && self.failed_to_read != 0)
    }

    /// Replace the tree while keeping the view and session estimate. The old
    /// tree includes its ledger and pending paths and can be disposed of together.
    pub fn replace_whole(&mut self, mut rescanned: Self) -> Self {
        rescanned.adopt_navigation_from(self);
        ::std::mem::replace(self, rescanned)
    }

    /// Clear the private directory IDs before handing a subtree to the
    /// viewer. Only this preparation traverses the incoming folders.
    pub fn prepare_graft(&mut self) {
        if !self.graft_prepared {
            self.base_folder
                .renumber(DirRef::NONE, &mut self.hard_links, &mut []);
            self.graft_prepared = true;
        }
    }

    /// Put a fresh scan of the folder at `relative` — its path from the scan root — in place of
    /// what the tree held for it, and correct every ancestor's size and count by the difference.
    /// Returns what the tree held there, for the caller to dispose of — dropping a large folder
    /// is a walk of everything in it — or `None`, changing nothing, when there is no folder at
    /// `relative` any more.
    ///
    /// An empty `relative` is the whole tree: `rescanned` takes this one's place, keeping where
    /// the user is (when that folder still exists) and what they freed.
    ///
    /// For disk folders check [`Self::needs_recount`] first. Only a complete tree carries a
    /// fresh ledger and issue report. A synthetic snapshot tree has its own accounting.
    ///
    /// Where the user is navigated to may no longer exist; see [`Self::current_folder_exists`].
    pub fn graft(&mut self, relative: &[OsString], rescanned: Self) -> Option<Folder> {
        if relative.is_empty() {
            let mut old = self.replace_whole(rescanned);
            let folder = ::std::mem::take(&mut old.base_folder);
            crate::model::drop_later(old);
            return Some(folder);
        }
        let mut rescanned = rescanned;
        let Some(old) = self.base_folder.folder_at(relative) else {
            crate::model::drop_later(rescanned);
            return None;
        };
        rescanned.prepare_graft();
        let mut new_folder = ::std::mem::take(&mut rescanned.base_folder);
        let old_balance = old.listing_balance;
        let old_virtual = old.archive_descendants;
        if new_folder.scanned_inode == 0 {
            new_folder.scanned_inode = old.scanned_inode;
        }
        let (old_size, old_descendants) = (old.sizes, old.num_descendants);
        let under: PathBuf = relative.iter().collect();
        self.archives.retain(|archive| !archive.starts_with(&under));
        // Snapshot rows describe files on a historical mount that has
        // already been released. Their paths cannot go to the live ZIP reader.
        if !self.is_snapshot_path(relative) {
            self.archives_dirty |= rescanned.archives_dirty;
            self.archives.extend(
                ::std::mem::take(&mut rescanned.archives)
                    .into_iter()
                    .map(|archive| under.join(archive)),
            );
        }
        crate::model::drop_later(rescanned);
        let (new_size, new_descendants) = (new_folder.sizes, new_folder.num_descendants);
        let (last, parents) = relative.split_last()?;
        let folder = self.base_folder.change_along(parents, |folder| {
            folder.listing_balance += new_folder.listing_balance - old_balance;
            folder.archive_descendants = folder.archive_descendants.saturating_sub(old_virtual)
                + new_folder.archive_descendants;
            folder.sizes = folder.sizes.saturating_sub(old_size) + new_size;
            folder.num_descendants =
                folder.num_descendants.saturating_sub(old_descendants) + new_descendants;
        })?;
        match folder.contents.get_mut(last) {
            Some(FileOrFolder::Folder(target)) => {
                Some(::std::mem::replace(&mut **target, new_folder))
            }
            _ => unreachable!("the path was just found"),
        }
    }

    /// Take the entry at `relative` out of the tree, as a delete would, when it has gone from
    /// disk. Returns whether there was one to take out.
    pub fn remove_path(&mut self, relative: &[OsString]) -> bool {
        let Some((name, parents)) = relative.split_last() else {
            return false;
        };
        let Some(parent) = self.base_folder.folder_at(parents) else {
            return false;
        };
        let Some((entry, id)) = parent.scanned_entry(name) else {
            return false;
        };
        let kept = match entry {
            FileOrFolder::Folder(child) if !child.is_archive() => {
                // Removing a subtree also removes its sightings in other
                // folders' ledgers. Rebuild them together off the UI thread.
                self.recount_after_removal |= child.needs_recount;
                0
            }
            _ => {
                // Extent identities are not stored on every row. A fresh
                // walk resolves shared clones when their folder loses a file.
                self.recount_after_removal |=
                    parent.needs_recount && self.hard_links.tracked_reflinks() != 0;
                self.hard_links
                    .unlink(id.device, id.inode, entry.sizes(), parent.dir)
            }
        };
        if self.base_folder.delete_below(relative, kept).is_none() {
            return false;
        }
        self.archives_dirty |= !self.archives.is_empty();
        true
    }

    /// A removed subtree or shared extent requires new whole-tree charges.
    #[must_use]
    pub fn recount_after_removal(&self) -> bool {
        self.recount_after_removal
    }

    /// Paths from the root of archives awaiting the reader. A catch-up or fill can
    /// remove many entries before these paths reach the reader. Check the pending
    /// paths once here, rather than once per removal on the drawing thread.
    pub fn archives(&mut self) -> &[PathBuf] {
        if ::std::mem::take(&mut self.archives_dirty) {
            self.archives.retain(|path| {
                let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                    return false;
                };
                let mut folder = &self.base_folder;
                for part in parent {
                    let Some(FileOrFolder::Folder(child)) = folder.contents.get(part) else {
                        return false;
                    };
                    if child.is_archive() {
                        return false;
                    }
                    folder = child;
                }
                matches!(folder.contents.get(name), Some(FileOrFolder::File(_)))
            });
        }
        &self.archives
    }

    /// Transfer the pending paths to the archive pass.
    pub fn take_archives(&mut self) -> Vec<PathBuf> {
        self.archives();
        ::std::mem::take(&mut self.archives)
    }

    /// The archive file at `relative` (from the root) as a folder of its entries, `members`
    /// from its index: each entry at its size in the archive — compressed, on disk and as its
    /// length alike, since that is what it takes of the file — its folders made as its paths
    /// need. The folder keeps the file's sizes, so nothing above it changes but the count of
    /// entries; the archive's own headers are in the folder's size and no entry's. A path that
    /// is no longer a file (gone, or expanded already) is left alone. Returns whether the tree
    /// changed.
    pub fn expand_archive(&mut self, relative: &Path, members: &[crate::archive::Member]) -> bool {
        self.install_archive(relative, ArchiveContents::new(members))
    }

    /// Recount a failed archive read only when it reveals a stale row.
    #[must_use]
    pub fn archive_changed(&self, relative: &Path, failure: crate::archive::FailedRead) -> bool {
        use crate::archive::FailedRead;
        match failure {
            FailedRead::Changed => true,
            FailedRead::Unavailable => false,
            FailedRead::Invalid(stamp) => !self.matches_archive(relative, stamp),
        }
    }

    fn matches_archive(&self, relative: &Path, stamp: crate::archive::Stamp) -> bool {
        let (Some(parent), Some(name)) = (relative.parent(), relative.file_name()) else {
            return false;
        };
        let mut folder = &self.base_folder;
        for part in parent {
            let Some(FileOrFolder::Folder(child)) = folder.contents.get(part) else {
                return false;
            };
            folder = child;
        }
        let Some((FileOrFolder::File(entry), id)) = folder.scanned_entry(name) else {
            return false;
        };
        u128::from(stamp.len) == entry.sizes().apparent
            && stamp
                .allocated
                .is_none_or(|size| u128::from(size) == entry.sizes().disk)
            && (id.inode == 0 || id.inode == stamp.id.1)
            && (id.device == 0 || id.device == stamp.id.0)
    }

    /// Install a subtree prepared by the archive worker. Keep the live file's sizes.
    pub fn install_archive(&mut self, relative: &Path, contents: ArchiveContents) -> bool {
        // Never combine a replacement's index with the old file's accounting.
        if let Some(stamp) = &contents.0.archive_stamp
            && !self.matches_archive(relative, **stamp)
        {
            crate::model::drop_later(contents);
            return false;
        }
        let names: Vec<OsString> = relative
            .components()
            .map(|c| c.as_os_str().to_os_string())
            .collect();
        let Some((name, parents)) = names.split_last() else {
            crate::model::drop_later(contents);
            return false;
        };
        let Some(parent) = self.base_folder.folder_at_mut(parents) else {
            crate::model::drop_later(contents);
            return false;
        };
        let Some(entry @ FileOrFolder::File(_)) = parent.contents.get_mut(name) else {
            crate::model::drop_later(contents);
            return false;
        };
        let ArchiveContents(mut inside) = contents;
        inside.sizes = entry.sizes();
        inside.archive = true;
        self.archives_dirty |= !self.archives.is_empty();
        let added = inside.num_descendants;
        inside.archive_descendants = added;
        *entry = FileOrFolder::Folder(inside);
        self.base_folder.change_along(parents, |folder| {
            folder.num_descendants += added;
            folder.archive_descendants += added;
        });
        true
    }

    /// Note the volume's local snapshots, `names`: an empty folder for each in
    /// [`crate::snapshots::FOLDER`] at the root, for an idle pass to fill
    /// ([`Self::graft`] at that folder). None, or a real entry of the folder's name at the root,
    /// and nothing is added, though the snapshots are noted all the same, so they are not asked
    /// about again. Returns whether the tree changed.
    pub fn note_snapshots(&mut self, names: &[::std::ffi::OsString], read: bool) -> bool {
        let folder = OsStr::new(crate::snapshots::FOLDER);
        let taken = self.base_folder.contents.get(folder).is_some();
        let count = if taken { 0 } else { names.len() };
        self.snapshots = Some(crate::snapshots::Noted { count, read });
        if count == 0 {
            return false;
        }
        let mut listing = DirEntries::new(Arc::from(self.path_in_filesystem.join(folder)));
        for name in names {
            let meta = EntryMeta {
                is_dir: true,
                ..EntryMeta::default()
            };
            listing.push(name, meta);
        }
        let mut container = DirEntries::new(Arc::from(self.path_in_filesystem.as_path()));
        container.push(
            folder,
            EntryMeta {
                is_dir: true,
                ..EntryMeta::default()
            },
        );
        self.add_dir_entries(container);
        self.add_dir_entries(listing);
        true
    }

    /// Whether `relative`, a path from the root, is in the snapshots' folder, which is not on
    /// disk: nothing there can be deleted or rescanned.
    #[must_use]
    pub fn is_snapshot_path(&self, relative: &[OsString]) -> bool {
        self.snapshots.is_some_and(|noted| noted.count > 0)
            && relative
                .first()
                .is_some_and(|name| name == crate::snapshots::FOLDER)
    }

    /// Whether the folder the user is in is still in the tree, which a graft or a removal can
    /// take away from under them.
    pub fn current_folder_exists(&self) -> bool {
        self.base_folder
            .folder_at(&self.current_folder_names)
            .is_some()
    }

    /// `path` from the scan root: what `strip_prefix` leaves, less a leading separator
    /// ([`below_root`]), and the root itself however it is spelt — a share's root bare,
    /// `\?\UNC\server\share` as `canonicalize` names it, is not "under" the root as the tree
    /// names it, with the separator, though it is the same directory. `None` for a path
    /// outside the scan.
    fn relative_to_root<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        match path.strip_prefix(&self.path_in_filesystem) {
            Ok(relative) => Some(below_root(relative)),
            Err(_) => {
                let names =
                    |p: &'a Path| p.components().filter(|c| !matches!(c, Component::RootDir));
                let same_root = names(path).eq(self
                    .path_in_filesystem
                    .components()
                    .filter(|c| !matches!(c, Component::RootDir)));
                same_root.then(|| Path::new(""))
            }
        }
    }

    /// Add every entry of one directory at once.
    ///
    /// Resolving `dir_path` is O(depth), and doing it once for the whole directory rather than
    /// once per entry is what keeps tree building off the critical path of a fast walk.
    pub fn add_dir_entries(&mut self, mut directory: DirEntries) {
        let unlisted = directory.unlisted;
        let failed = directory.failed != 0;
        let listing = Listing {
            complete: !failed && unlisted.is_zero() && directory.issues.is_empty(),
            // Exclusion notes are part of the same bounded, whole-tree report
            // as read failures. A graft cannot subtract or replace either.
            failed: failed || !directory.issues.is_empty(),
            space: directory.inode_space.unwrap_or(directory.extent_space),
            opened_inode: directory.directory_inode,
        };
        self.issues.merge(directory.take_issues());
        let (dir_path, names, entries) = directory.into_parts();
        // A directory from outside the scanned tree has no place in it. Silently folding such a
        // path into the base folder, as skipping a component count would, invents entries.
        let Some(relative) = self.relative_to_root(&dir_path) else {
            return;
        };
        self.add_relative_dir_entries(relative, names, entries, unlisted, listing);
    }

    /// A retained row was charged using its old sharing information. A new
    /// alias can now refer to that row here or in another folder. Only a whole
    /// group of hard links within the additions is safe to charge locally.
    fn fill_sharing_is_local(missing: &DirEntries) -> bool {
        let mut groups = ::std::collections::HashMap::new();
        for (_, meta) in missing.iter() {
            if meta.shared_extent != 0 {
                // A clone has no link count telling us where its other copies are.
                return false;
            }
            if meta.is_hardlinked() {
                let (links, count) = groups.entry(meta.inode).or_insert((meta.links, 0u64));
                if meta.inode == 0 || *links != meta.links {
                    return false;
                }
                *count += 1;
            }
        }
        groups.values().all(|(links, count)| links == count)
    }

    /// Put the files of the folder at `dir_path` (absolute, under the root) that a saved scan
    /// left out — its [`Folder::unlisted`] — in one by one, from `listing`, a fresh listing of
    /// it: what is not there by name is added, charged to the ledger as any entry is, and the
    /// sum they stood in for is taken back from the folder and its ancestors. A folder with
    /// nothing unlisted is left alone. Returns whether the tree changed.
    pub fn fill(&mut self, dir_path: &Path, listing: &DirEntries) -> bool {
        self.try_fill(dir_path, listing).unwrap_or(false)
    }

    /// As [`Self::fill`], returning `None` when a retained entry changed and
    /// the saved rows can no longer be completed by adding only missing files.
    /// In that case keep the estimate and request a fresh scan.
    pub fn try_fill(&mut self, dir_path: &Path, listing: &DirEntries) -> Option<bool> {
        let Some(relative) = self.relative_to_root(dir_path) else {
            return Some(false);
        };
        let names: Vec<OsString> = relative
            .components()
            .map(|c| c.as_os_str().to_os_string())
            .collect();
        let Some(folder) = self.base_folder.folder_at_mut(&names) else {
            return Some(false);
        };
        if folder.unlisted.is_zero() {
            return Some(false);
        }
        if listing.failed != 0 {
            // Partial results cannot replace the saved estimate. Keep the folder
            // eligible for retry and account for the failure even in the last batch.
            self.failed_to_read += listing.failed;
            self.issues.merge(listing.issues.clone());
            self.base_folder
                .change_along(&names, |folder| folder.needs_recount = true);
            return Some(true);
        }
        let space = listing.inode_space.unwrap_or(listing.extent_space);
        let mut missing = DirEntries::with_capacity(Arc::clone(&listing.path), listing.len(), 0);
        // A retained file that was renamed looks like a new file to an
        // additive fill. Check the other direction too, before changing sums.
        let mut retained = 0;
        let consistent = listing.iter().all(|(name, meta)| {
            let Some(entry) = folder.contents.get(name) else {
                if meta.is_dir {
                    return false;
                }
                missing.push(name, *meta);
                return true;
            };
            retained += 1;
            let inode = match entry {
                FileOrFolder::Folder(child) if !child.is_archive() => {
                    if !meta.is_dir {
                        return false;
                    }
                    child.scanned_inode()
                }
                _ => {
                    if meta.is_dir || entry.sizes() != Sizes::of(meta.size, meta.apparent) {
                        return false;
                    }
                    let sharing = folder
                        .fill_fingerprint
                        .as_ref()
                        .and_then(|saved| saved.sharing.get(name))
                        .copied()
                        .unwrap_or((1, 0));
                    if sharing != (meta.links, meta.shared_extent) {
                        return false;
                    }
                    folder.file_inode(name)
                }
            };
            inode == 0 || inode == meta.inode
        });
        let expected = folder
            .fill_fingerprint
            .as_ref()
            .map(|saved| saved.inode)
            .filter(|&inode| inode != 0)
            .unwrap_or(folder.scanned_inode);
        if !consistent
            || retained != folder.contents.len()
            || (expected != 0 && expected != listing.directory_inode)
            || !Self::fill_sharing_is_local(&missing)
            || (space != 0 && folder.scanned_device != 0 && space != folder.scanned_device)
        {
            self.base_folder
                .change_along(&names, |folder| folder.needs_recount = true);
            return None;
        }
        let unlisted = ::std::mem::take(&mut folder.unlisted);
        folder.fill_fingerprint = None;
        // The sum out, along the path, then the files in.
        let taken = Sizes::of(unlisted.size, unlisted.apparent);
        self.base_folder.change_along(&names, |folder| {
            folder.sizes = folder.sizes.saturating_sub(taken);
            folder.num_descendants = folder.num_descendants.saturating_sub(unlisted.count);
        });
        let (_, names_buffer, entries) = missing.into_parts();
        let complete = listing.issues.is_empty();
        if !complete {
            self.issues.merge(listing.issues.clone());
        }
        self.add_relative_dir_entries(
            relative,
            names_buffer,
            entries,
            crate::scan::Unlisted::ZERO,
            Listing {
                complete,
                failed: !complete,
                space,
                opened_inode: listing.directory_inode,
            },
        );
        Some(true)
    }

    /// Every folder with files unlisted, as absolute paths, parents before children: what a
    /// fill pass has to list again.
    #[must_use]
    pub fn unfilled_folders(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack: Vec<(PathBuf, &Folder)> =
            vec![(self.path_in_filesystem.clone(), &self.base_folder)];
        while let Some((path, folder)) = stack.pop() {
            if !folder.unlisted.is_zero() {
                out.push(path.clone());
            }
            for (name, entry) in folder.contents.iter() {
                if let FileOrFolder::Folder(sub) = entry {
                    stack.push((path.join(name), sub));
                }
            }
        }
        out
    }
    /// Correct a charge at one directory using an external allocation ledger.
    /// The caller applies its own corrections to the ancestors.
    pub fn discount_at(&mut self, directory: &Path, sizes: Sizes) {
        let Some(relative) = self.relative_to_root(directory) else {
            return;
        };
        let names: Vec<OsString> = relative.iter().map(OsStr::to_os_string).collect();
        if let Some(folder) = self.base_folder.folder_at_mut(&names) {
            folder.sizes = folder.sizes.saturating_sub(sizes);
        }
    }

    pub fn add_entry(&mut self, meta: EntryMeta, entry_full_path: &Path) {
        let Some(relative) = self.relative_to_root(entry_full_path) else {
            return;
        };
        let (Some(name), Some(parent)) = (relative.file_name(), relative.parent()) else {
            // The scan root itself, which is not an entry inside the tree.
            return;
        };
        let mut single = DirEntries::new(Arc::from(parent));
        single.push(name, meta);
        let (_, names, entries) = single.into_parts();
        self.add_relative_dir_entries(
            parent,
            names,
            entries,
            crate::scan::Unlisted::ZERO,
            Listing::default(),
        );
    }
    /// Add one directory's entries, given that directory's path relative to the scan root.
    ///
    /// A hard-linked file is charged only to the folders that have not already counted it, which
    /// is what makes each folder's size the space actually held beneath it rather than the sum of
    /// its entries. See [`HardLinks`].
    fn add_relative_dir_entries(
        &mut self,
        relative_dir: &Path,
        names: Vec<u8>,
        entries: Vec<NamedEntry>,
        unlisted: crate::scan::Unlisted,
        listing: Listing,
    ) {
        self.graft_prepared = false;
        let space = listing.space;
        let depth = relative_dir.components().count();
        let Self {
            base_folder,
            hard_links,
            size_at_depth,
            positions,
            last_dir,
            deferred,
            profile,
            archives,
            ..
        } = self;
        let started = profile.as_ref().map(|_| Instant::now());

        // The folder first, which also gives it (and any folder on the way) its ledger id; the
        // sizes follow the same way by position once they are known. As far as this directory's
        // path runs with the last one's, the positions found then are checked rather than the
        // names looked up.
        let shared = shared_components(last_dir.as_os_str(), relative_dir.as_os_str());
        let this_dir = base_folder.resolve_path_from(
            relative_dir.components().map(Component::as_os_str),
            hard_links,
            positions,
            shared,
        );
        last_dir.clear();
        last_dir.push(relative_dir);
        let resolved = started.map(|_| Instant::now());

        size_at_depth.clear();
        size_at_depth.resize(depth + 1, Sizes::ZERO);
        let mut normal_size = Sizes::ZERO;
        let mut noted: Option<Vec<(SharedBlocks, u64, Sizes)>> = None;
        let mut sightings = 0u64;
        let mut balance = i64::from(listing.complete);
        for entry in &entries {
            if entry.meta.is_dir {
                balance -= 1;
                continue;
            }
            let name = &names[entry.name_range()];
            if crate::archive::is_archive_name(name) {
                // SAFETY: a name's whole range in the buffer the walk packed it into from an
                // `OsStr` (`DirEntries::push`), so the bytes are an `OsStr`'s.
                let name = unsafe { OsStr::from_encoded_bytes_unchecked(name) };
                archives.push(relative_dir.join(name));
            }
            let size = Sizes::of(entry.meta.size, entry.meta.apparent);
            match entry.meta.shared_blocks() {
                Some(shared) if deferred.is_some() => {
                    sightings += 1;
                    // Counted in full for now like any other file; the sighting is kept so that
                    // `replay_deferred` can take back whatever turns out to be counted twice.
                    normal_size += size;
                    noted
                        .get_or_insert_with(Vec::new)
                        .push((shared, space, size));
                }
                Some(shared) => {
                    sightings += 1;
                    hard_links.add_sizes(shared, space, size, this_dir, size_at_depth);
                }
                None => normal_size += size,
            }
        }
        if let (Some(deferred), Some(noted)) = (deferred.as_mut(), noted) {
            deferred.push((this_dir, noted));
        }
        // What the directory holds unlisted counts as its own, plain files would.
        normal_size += Sizes::of(unlisted.size, unlisted.apparent);
        if !normal_size.is_zero() {
            for folder_size in &mut size_at_depth[..] {
                *folder_size += normal_size;
            }
        }
        let ledgered = started.map(|_| Instant::now());

        let count = entries.len() as u64 + unlisted.count;
        let folder = base_folder.descend_listing(
            positions,
            size_at_depth,
            count,
            listing.failed || sightings != 0,
            balance,
        );
        listing.record(folder, unlisted, &names, &entries);
        folder.place_entries(names, entries);
        if sightings != 0 && deferred.is_none() {
            hard_links.refund_duplicates(base_folder);
        }

        if let (Some(profile), Some(started), Some(resolved), Some(ledgered)) =
            (profile, started, resolved, ledgered)
        {
            profile.directories += 1;
            profile.entries += count;
            profile.sightings += sightings;
            profile.resolve_steps += depth as u64;
            profile.resolve += resolved.duration_since(started);
            if sightings == 0 {
                profile.sizes += ledgered.duration_since(resolved);
            } else {
                profile.ledger_directories += 1;
                profile.ledger += ledgered.duration_since(resolved);
            }
            profile.place += ledgered.elapsed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{Found, FoundFile};

    #[test]
    fn repeated_grafts_allocate_ledger_ids_only_when_a_charge_needs_them() {
        let root = Path::new("/nonexistent/graft_ledger");
        let branch = root.join("branch");
        let build = |base: &Path| {
            let mut tree = FileTree::new(Folder::default(), base);
            for i in 0..64 {
                tree.add_entry(
                    EntryMeta {
                        size: 4096,
                        apparent: 4096,
                        links: 1,
                        ..EntryMeta::default()
                    },
                    &branch.join(i.to_string()).join("file"),
                );
            }
            tree
        };
        let mut tree = build(root);
        let original = tree.hard_links.directories();
        for _ in 0..16 {
            tree.graft(&["branch".into()], build(&branch)).unwrap();
            assert_eq!(tree.hard_links.directories(), original);
        }
        let found = |name: &str| Found {
            dir: branch.join(name).into(),
            files: vec![FoundFile {
                name: "file".into(),
                sizes: Sizes::of(4096, 4096),
                identity: 42,
            }],
        };
        assert_eq!(tree.apply_found(&[found("1"), found("2")]), 1);
        assert_eq!(tree.hard_links.directories(), original + 3);
        assert_eq!(tree.get_total_size(), 63 * 4096);
        assert!(tree.needs_recount(&["branch".into()]));
    }
}
