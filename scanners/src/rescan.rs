//! Scanning part of the tree again, on a thread of its own, while the old figures stay on screen.

use ::std::collections::HashSet;
use ::std::ffi::{OsStr, OsString};
use ::std::path::{Path, PathBuf};
use ::std::sync::Arc;
use ::std::sync::atomic::{AtomicBool, Ordering};
use ::std::thread;
use ::std::time::{Duration, Instant};

use crate::focus::Focus;
use crate::parallel;
use crate::refine::{Found, SmallFiles, refine};
use libduscape::scan::Cache;
use libduscape::{DirEntries, DisplayCount, FileToDelete, FileTree, Folder, ScanOptions};

type SnapshotInventory = (PathBuf, Vec<OsString>);

/// What a rescan found.
pub enum Outcome {
    /// The folder's tree, with its unreadable entries counted, how long the scan took, and — for
    /// a whole-tree rescan — the small files left for a second pass. A folder's rescan has had
    /// its second pass already.
    Scanned(Box<FileTree>, Duration, SmallFiles),
    /// The selected folder is no longer there.
    Gone,
    /// Only a new walk can account for a replacement entry or an inaccessible parent.
    Recount,
    /// The scan does not go into this folder — a pseudo or network filesystem, another
    /// filesystem under `-x`, a bind mount of a folder it reaches anyway, or past `--max-depth` —
    /// so neither does its rescan.
    NotWalked,
    /// A fill pass's batch: folders a saved scan had trimmed, listed again, and how many are
    /// still to come (`None` once it has finished; the pass reports under one id until then).
    Filled(Vec<(PathBuf, DirEntries)>, Option<usize>),
    /// The volume's local snapshots read: their folder ([`libduscape::snapshots::FOLDER`]), each
    /// snapshot's holding what it keeps that the live volume does not. A canceled read
    /// leaves the folders as they were.
    Snapshots(Option<Box<FileTree>>),
    /// A snapshot pass failed after discovering the volume. Retain its request for retry.
    SnapshotReadFailed(SnapshotInventory, std::io::Error),
    /// The worker discovered the volume and current snapshot names.
    SnapshotInventory(std::io::Result<Option<SnapshotInventory>>),
    /// Archives read by the archive pass, a gathering at a time: each one's path from the root,
    /// and its entries or why it could not be read ([`crate::archives`]). The pass reports
    /// under one id until it is stopped.
    Archives(Vec<crate::archives::Read>),
}

/// What a rescan is for: one folder (its second pass run here, before it is handed over),
/// everything (the second pass left to the caller), or everything as the saved scan's
/// catch-up (`Cache::CatchUp`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Folder,
    Whole,
    CatchUp,
}

/// Starts rescans, and hands each one's outcome to `done` with the id it was started under.
pub struct Rescanner {
    options: ScanOptions,
    /// Cleared when the program ends, which stops any rescan still walking.
    running: Arc<AtomicBool>,
    done: Arc<dyn Fn(u64, Outcome) + Send + Sync>,
    #[cfg(test)]
    fail_launch: bool,
}

impl Rescanner {
    pub fn new(
        options: ScanOptions,
        running: Arc<AtomicBool>,
        done: impl Fn(u64, Outcome) + Send + Sync + 'static,
    ) -> Self {
        Self {
            options: options.at_root(),
            running,
            done: Arc::new(done),
            #[cfg(test)]
            fail_launch: false,
        }
    }

    fn launch(&self, name: String, work: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
        #[cfg(test)]
        if self.fail_launch {
            return Err(std::io::Error::other("injected worker launch failure"));
        }
        thread::Builder::new().name(name).spawn(work).map(|_| ())
    }

    /// Scan `path` in the background. Setting `cancel` stops the walk, and then nothing is
    /// reported: whoever cancelled it has stopped waiting.
    ///
    /// For a folder ([`Job::Folder`]) the second pass runs here too, on the new tree before it
    /// is handed over: a folder's tree is small, and has a ledger of its own that the whole
    /// tree's second pass knows nothing of. A whole-tree rescan leaves it to the caller, to run
    /// while the new tree is already on screen; a catch-up is one through the saved scan.
    ///
    /// `path` is `depth` folders below the scan root `root`, and is walked under the same rules as
    /// if the whole scan had reached it: see [`Outcome::NotWalked`].
    pub fn spawn(
        &self,
        id: u64,
        root: PathBuf,
        path: PathBuf,
        depth: usize,
        cancel: Arc<AtomicBool>,
        job: Job,
    ) -> std::io::Result<()> {
        if path
            .strip_prefix(&root)
            .map(|relative| relative.components().count())
            != Ok(depth)
        {
            (self.done)(id, Outcome::Recount);
            return Ok(());
        }
        self.spawn_checked(id, root, path, vec![0; depth], cancel, job)
    }

    fn spawn_checked(
        &self,
        id: u64,
        root: PathBuf,
        path: PathBuf,
        expected: Vec<u64>,
        cancel: Arc<AtomicBool>,
        job: Job,
    ) -> std::io::Result<()> {
        let depth = expected.len();
        let refine_here = job == Job::Folder;
        let catch_up = job == Job::CatchUp;
        let mut options = self.options;
        // A rescan is of a folder the user is looking at: small, and wanted current, so it
        // goes through the kernel even where the first scan read the device.
        options.read_device = false;
        // Nor through the saved scan, which is of the whole tree — unless this is the whole
        // tree's catch-up, the saved scan brought up to date behind the one on screen.
        options.cache = if catch_up { Cache::CatchUp } else { Cache::Off };
        let running = Arc::clone(&self.running);
        let done = Arc::clone(&self.done);
        self.launch(format!("rescan_{id}"), move || {
            // Depth counts from the scan root: a folder the scan reads to depth `max` below
            // there is read to `max - depth` below itself, and one at `max` not at all.
            if let Some(max) = options.max_depth {
                if depth >= max {
                    done(id, Outcome::NotWalked);
                    return;
                }
                options.max_depth = Some(max - depth);
            }
            if let Some(result) = check_path(&root, &path, &expected, options) {
                done(id, result);
                return;
            }
            let start = Instant::now();
            // A rescan is of one folder, all of it wanted: nothing to steer toward.
            let built = parallel::build_tree(
                &path,
                options,
                parallel::SHARDS,
                parallel::SHARD_DEPTH,
                &Focus::default(),
                |_| running.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire),
            );
            if let Some((mut tree, failed, _, mut small)) = built {
                tree.failed_to_read = failed;
                if refine_here {
                    let keep_going =
                        || running.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire);
                    refine(
                        ::std::mem::take(&mut small),
                        crate::thread_count(options),
                        &Focus::default(),
                        &keep_going,
                        |found, _| {
                            tree.apply_found(&found);
                            true
                        },
                    );
                    if !keep_going() {
                        return;
                    }
                }
                // A rename while the worker walked can also invalidate the graft.
                if depth > 0 && check_path(&root, &path, &expected, options).is_some() {
                    done(id, Outcome::Recount);
                    return;
                }
                if refine_here {
                    tree.prepare_graft();
                }
                done(id, Outcome::Scanned(Box::new(tree), start.elapsed(), small));
            }
        })
    }
}

/// Treat the path as a chain of entries in the original walk. Canonicalizing a
/// nested path on its own could follow a replacement link through an ancestor.
fn check_path(root: &Path, path: &Path, expected: &[u64], options: ScanOptions) -> Option<Outcome> {
    if expected.is_empty() {
        return unavailable(root, 0);
    }
    if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Some(Outcome::Recount);
    }
    let Ok(relative) = path.strip_prefix(root) else {
        return Some(Outcome::Recount);
    };
    #[cfg(target_os = "macos")]
    if crate::macos::needs_mount_recount(root, path) {
        return Some(Outcome::Recount);
    }
    let mut current = root.to_path_buf();
    for (part, &inode) in relative.components().zip(expected) {
        let std::path::Component::Normal(name) = part else {
            return Some(Outcome::Recount);
        };
        current.push(name);
        let Ok(meta) = current.symlink_metadata() else {
            // The parent owns the exclusion note and its choice to skip
            // extent probes. Removing only the placeholder would keep both.
            return if current == path
                && libduscape::nas::left_out(name, options.snapshots).is_none()
            {
                unavailable(path, expected.len())
            } else {
                Some(Outcome::Recount)
            };
        };
        if !meta.is_dir() || !same_directory(&meta, inode) {
            return Some(Outcome::Recount);
        }
        if !crate::walk_would_enter(root, &current, options) {
            return Some(Outcome::NotWalked);
        }
    }
    None
}

#[cfg(unix)]
fn same_directory(meta: &std::fs::Metadata, inode: u64) -> bool {
    use std::os::unix::fs::MetadataExt;
    inode == 0 || meta.ino() == inode
}

#[cfg(windows)]
fn same_directory(meta: &std::fs::Metadata, _: u64) -> bool {
    use std::os::windows::fs::MetadataExt;
    // A junction can look like a directory even to symlink_metadata.
    const REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & REPARSE_POINT == 0
}

/// A local graft cannot turn a directory into a file or attribute an inaccessible
/// ancestor's failure. Let the walk see the parent in those cases. If even the
/// root is gone, replace it with the empty, failed scan that the viewer can retry.
fn unavailable(path: &Path, depth: usize) -> Option<Outcome> {
    let error = match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => return None,
        Ok(_) => std::io::Error::from(std::io::ErrorKind::NotADirectory),
        Err(error) => error,
    };
    if depth > 0 {
        return Some(
            if error.kind() == std::io::ErrorKind::NotFound
                && path.parent().is_some_and(Path::is_dir)
            {
                Outcome::Gone
            } else {
                Outcome::Recount
            },
        );
    }
    let mut tree = FileTree::new(Folder::new(path), path);
    // Preserve the original root even if a link has appeared at the old name.
    tree.path_in_filesystem = path.to_path_buf();
    let mut listing = DirEntries::new(Arc::from(path));
    listing.fail("open directory", None, error);
    tree.failed_to_read = listing.failed;
    tree.add_dir_entries(listing);
    Some(Outcome::Scanned(
        Box::new(tree),
        Duration::ZERO,
        SmallFiles::default(),
    ))
}

impl Rescanner {
    /// List `folders` — those a saved scan had trimmed, absolute paths — on threads of the
    /// walk's count, the folder the user is in first, and report each batch as
    /// [`Outcome::Filled`] under `id`. Setting `cancel` stops it, and then nothing more is
    /// reported.
    pub fn spawn_fill(
        &self,
        id: u64,
        root: PathBuf,
        folders: Vec<PathBuf>,
        focus: Focus,
        cancel: Arc<AtomicBool>,
    ) -> std::io::Result<()> {
        let options = self.options;
        let running = Arc::clone(&self.running);
        let done = Arc::clone(&self.done);
        self.launch(format!("fill_{id}"), move || {
            let keep_going = || running.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire);
            crate::fill::fill(
                &root,
                folders,
                options,
                crate::thread_count(options),
                &focus,
                &keep_going,
                |batch, left| {
                    done(id, Outcome::Filled(batch, left));
                    true
                },
            );
        })
    }

    /// Read the archives under `root` that `wanted` asks for, as the viewer asks, on a few
    /// threads, and report each gathering as [`Outcome::Archives`] under `id` until `cancel`
    /// is set.
    pub fn spawn_archives(
        &self,
        id: u64,
        root: PathBuf,
        wanted: Arc<crate::archives::Wanted>,
        cancel: Arc<AtomicBool>,
    ) -> std::io::Result<()> {
        let running = Arc::clone(&self.running);
        let done = Arc::clone(&self.done);
        self.launch(format!("archives_{id}"), move || {
            let keep_going = || running.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire);
            // A few workers suffice for the screen's worth of visible archives.
            crate::archives::run(&root, &wanted, 4, &keep_going, &mut |batch| {
                done(id, Outcome::Archives(batch));
                true
            });
        })
    }

    fn spawn_snapshot_inventory(
        &self,
        id: u64,
        root: PathBuf,
        cancel: Arc<AtomicBool>,
    ) -> std::io::Result<()> {
        let running = Arc::clone(&self.running);
        let done = Arc::clone(&self.done);
        self.launch(format!("snapshot_inventory_{id}"), move || {
            let inventory = crate::snapshots::volume_for(&root)
                .map(|volume| crate::snapshots::list(&volume).map(|names| (volume, names)))
                .transpose();
            if running.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire) {
                done(id, Outcome::SnapshotInventory(inventory));
            }
        })
    }

    /// Read `names`, the local snapshots of `volume`, for what each keeps that the live volume
    /// does not ([`crate::snapshots::read`], root only), and report their folder for the tree
    /// scanned from `root` as [`Outcome::Snapshots`] under `id`. Setting `cancel` stops it, and
    /// then nothing is reported.
    pub fn spawn_snapshots(
        &self,
        id: u64,
        root: PathBuf,
        volume: PathBuf,
        names: Vec<OsString>,
        cancel: Arc<AtomicBool>,
    ) -> std::io::Result<()> {
        let options = self.options;
        let running = Arc::clone(&self.running);
        let done = Arc::clone(&self.done);
        self.launch(format!("snapshots_{id}"), move || {
            let keep_going = || running.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire);
            let read = crate::snapshots::read(&root, &volume, &names, options, &keep_going);
            // Reported unread too, or the pass would stay under way for good.
            if keep_going() {
                let outcome = match read {
                    Ok(tree) => Outcome::Snapshots(tree.map(|(mut tree, _)| {
                        tree.prepare_graft();
                        Box::new(tree)
                    })),
                    Err(error) => Outcome::SnapshotReadFailed((volume, names), error),
                };
                done(id, outcome);
            }
        })
    }
}

/// The rescans a viewer has under way, and what their outcomes do to its tree.
///
/// Each is known by its folder's path from the scan root. One whose folder holds another's brings
/// that folder back too: so a rescan already covered by one under way is not started, and starting
/// one stops those it covers. A delete inside a folder being rescanned restarts that rescan, since
/// one that listed the file before it went would put it back, counted as present and as freed.
#[derive(Default)]
pub struct Rescans {
    under_way: Vec<Rescan>,
    /// A folder brought back shared blocks or failures the old tree did not have.
    /// Keep the last consistent tree until a whole scan replaces it.
    recount_owed: bool,
    next_id: u64,
    launch_error: Option<(&'static str, String)>,
    snapshot_checked: bool,
    snapshot_pending: Option<SnapshotInventory>,
    snapshot_error: Option<(Instant, String)>,
    /// A catch-up's tree has landed and its fill not yet started: owed once, since a folder
    /// that will not list keeps its sum unlisted, and a fill started whenever any were left
    /// would start again for ever.
    fill_owed: bool,
    /// Parents of deletions since a catch-up or fill started. Their delayed
    /// listings must not put the deleted names back or hide replacements.
    deleted: HashSet<PathBuf>,
    /// Folders to rescan at the next idle opportunity. A catch-up may predate a user
    /// request, and a catch-up or fill may predate a replacement at a deleted name.
    after_catch_up: Vec<Vec<OsString>>,
    /// The archive pass, while the tree has archives unread: kept beside the rescans, not
    /// among them — it covers no folder, stands in no rescan's way, and is no "rescanning" for
    /// a status line; it waits for the viewer to say what is on screen ([`Self::want_archives`]).
    archive_pass: Option<ArchivePass>,
    /// The archives noted in the tree (`FileTree::archives`, taken by [`Self::start_idle`])
    /// and not yet read, by their paths from the root: what the viewer may ask for.
    unread_archives: HashSet<PathBuf>,
    /// Listings stopped at the entry cap, retained after their reading pass ends.
    partial_archives: HashSet<PathBuf>,
}

/// The archive pass under way: its id, what it is asked to read, and what stops it.
struct ArchivePass {
    id: u64,
    wanted: Arc<crate::archives::Wanted>,
    cancel: Arc<AtomicBool>,
}

/// A rescan under way: its id, the folder's path from the scan root, and what stops it.
struct Rescan {
    id: u64,
    relative: Vec<OsString>,
    cancel: Arc<AtomicBool>,
    kind: Kind,
}

/// What a rescan is doing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A folder, or everything, walked again.
    Walk,
    /// Everything: the saved scan brought up to date behind the one on screen.
    CatchUp,
    /// The folders a saved scan trimmed, listed again, a batch at a time.
    Fill,
    /// The volume's local snapshots, read for what they keep; its `relative` is their folder.
    Snapshots,
}

/// What a finished rescan did to the tree.
#[derive(Default)]
pub struct Finished {
    /// The folder rescanned, from the scan root; empty for everything.
    pub relative: Vec<OsString>,
    /// Whether the tree changed: a folder grafted in, or taken out because it has gone.
    pub changed: bool,
    /// For a rescan of everything: how long it took, and the small files left for the second
    /// pass, which the viewer runs over the new tree if it runs one at all.
    pub whole: Option<(Duration, SmallFiles)>,
    /// A folder's rescan that was grafted in: its path, which the whole tree's second pass, if
    /// one is under way, must now skip — the folder had a second pass of its own.
    pub refined_folder: Option<PathBuf>,
    /// For a fill pass's batch: the folders filled in, and how many are still to come
    /// (`None` when the pass has finished and the tree is whole).
    pub filled: Option<(Vec<PathBuf>, Option<usize>)>,
    /// The folder the rescanned one replaced. The viewer can pass it to
    /// [`libduscape::model::drop_later`] to free it off the drawing thread.
    pub old: Option<Folder>,
}

#[derive(PartialEq, Eq)]
enum Start {
    Started,
    Covered,
    Skipped,
    Failed,
}

impl Rescans {
    /// Start rescanning the folder at `relative` from the root of `tree`, with `rescanner`,
    /// unless one under way already covers it. Returns whether one was started.
    pub fn start(
        &mut self,
        rescanner: &Rescanner,
        tree: &FileTree,
        relative: Vec<OsString>,
    ) -> bool {
        self.start_walk(rescanner, tree, relative) == Start::Started
    }

    fn start_walk(
        &mut self,
        rescanner: &Rescanner,
        tree: &FileTree,
        relative: Vec<OsString>,
    ) -> Start {
        // The snapshots' folder is not on disk: a rescan would find it gone and take it away.
        if tree.is_snapshot_path(&relative) {
            return Start::Skipped;
        }
        // An archive is a file on disk, and what is in one no path at all: the folder holding
        // the archive is what a walk can read again.
        let mut relative = relative;
        if let Some(depth) = tree.archive_depth(&relative) {
            relative.truncate(depth);
        }
        // A fill adds what the tree lacks, folder by folder, and covers nothing: it neither
        // stands in a rescan's way (it runs for minutes on a whole disk) nor is stopped by one.
        if let Some(covering) = self
            .under_way
            .iter()
            .find(|rescan| rescan.kind != Kind::Fill && relative.starts_with(&rescan.relative))
        {
            if covering.kind == Kind::CatchUp
                && !relative.is_empty()
                && !self.after_catch_up.contains(&relative)
            {
                self.after_catch_up.push(relative);
            }
            return Start::Covered;
        }
        if !relative.is_empty() && tree.needs_recount(&relative) {
            relative.clear();
        }
        if relative.is_empty()
            && self.under_way.iter().any(|rescan| {
                matches!(rescan.kind, Kind::Walk | Kind::CatchUp) && rescan.relative.is_empty()
            })
        {
            return Start::Covered;
        }
        let (id, cancel) = self.begin(Kind::Walk, relative.clone());
        let path = relative
            .iter()
            .fold(tree.path_in_filesystem.clone(), |path, name| {
                path.join(name)
            });
        let expected = (1..=relative.len())
            .map(|end| tree.scanned_inode(&relative[..end]).unwrap_or_default())
            .collect();
        let launched = rescanner.spawn_checked(
            id,
            tree.path_in_filesystem.clone(),
            path,
            expected,
            cancel,
            if relative.is_empty() {
                Job::Whole
            } else {
                Job::Folder
            },
        );
        if !self.register_launch(id, "rescan", launched) {
            return Start::Failed;
        }
        self.under_way.retain(|rescan| {
            let covered = rescan.id != id
                && rescan.kind != Kind::Fill
                && rescan.relative.starts_with(&relative);
            if covered {
                rescan.cancel.store(true, Ordering::Release);
            }
            !covered
        });
        Start::Started
    }

    fn check_launch(&mut self, action: &'static str, launched: std::io::Result<()>) -> bool {
        match launched {
            Ok(()) => {
                if self
                    .launch_error
                    .as_ref()
                    .is_some_and(|(kind, _)| *kind == action)
                {
                    self.launch_error = None;
                }
                true
            }
            Err(error) => {
                self.launch_error = Some((action, format!("Could not start {action}: {error}")));
                false
            }
        }
    }

    fn register_launch(
        &mut self,
        id: u64,
        action: &'static str,
        launched: std::io::Result<()>,
    ) -> bool {
        if self.check_launch(action, launched) {
            true
        } else {
            self.under_way.retain(|request| request.id != id);
            false
        }
    }

    #[must_use]
    pub fn launch_error(&self) -> Option<&str> {
        self.launch_error
            .as_ref()
            .map(|(_, message)| message.as_str())
    }

    #[must_use]
    pub fn snapshot_error(&self) -> Option<&str> {
        self.snapshot_error
            .as_ref()
            .map(|(_, error)| error.as_str())
    }

    /// A rescan of `relative` under way: its id, and what stops it.
    fn begin(&mut self, kind: Kind, relative: Vec<OsString>) -> (u64, Arc<AtomicBool>) {
        self.next_id += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        self.under_way.push(Rescan {
            id: self.next_id,
            relative,
            cancel: Arc::clone(&cancel),
            kind,
        });
        (self.next_id, cancel)
    }

    /// Whether one of `kind` is under way.
    fn is_under_way(&self, kind: Kind) -> bool {
        self.under_way.iter().any(|rescan| rescan.kind == kind)
    }

    /// Bring the saved scan `tree` was read from up to date, behind it: a rescan of everything
    /// through `Cache::CatchUp`, whose tree replaces this one when it lands. Not when a rescan
    /// of everything is under way already. Whether one was started.
    pub fn start_catch_up(&mut self, rescanner: &Rescanner, tree: &FileTree) -> bool {
        if self
            .under_way
            .iter()
            .any(|rescan| rescan.relative.is_empty())
        {
            return false;
        }
        let (id, cancel) = self.begin(Kind::CatchUp, Vec::new());
        let launched = rescanner.spawn(
            id,
            tree.path_in_filesystem.clone(),
            tree.path_in_filesystem.clone(),
            0,
            cancel,
            Job::CatchUp,
        );
        if !self.register_launch(id, "saved scan catch-up", launched) {
            return false;
        }
        self.under_way.retain(|rescan| {
            if rescan.id != id {
                rescan.cancel.store(true, Ordering::Release);
                return false;
            }
            true
        });
        true
    }

    /// Put back what a saved scan trimmed from `tree`: every folder with files unlisted, listed
    /// again on a thread of its own, the folder the user is in (`focus`) first, each batch
    /// coming back as [`Outcome::Filled`]. Nothing to fill, or a fill under way already, and
    /// none is started. Whether one was.
    pub fn start_fill(&mut self, rescanner: &Rescanner, tree: &FileTree, focus: Focus) -> bool {
        self.start_fill_work(rescanner, tree, focus) == Start::Started
    }

    fn start_fill_work(&mut self, rescanner: &Rescanner, tree: &FileTree, focus: Focus) -> Start {
        if self.is_under_way(Kind::Fill) {
            return Start::Covered;
        }
        let folders = tree.unfilled_folders();
        if folders.is_empty() {
            return Start::Skipped;
        }
        let (id, cancel) = self.begin(Kind::Fill, Vec::new());
        let launched =
            rescanner.spawn_fill(id, tree.path_in_filesystem.clone(), folders, focus, cancel);
        if self.register_launch(id, "saved scan fill", launched) {
            Start::Started
        } else {
            Start::Failed
        }
    }

    /// A long fill need not wait for its last batch to refresh a replacement
    /// or hand newly visible archives to the reader.
    #[must_use]
    pub fn idle_after_batch(&self, tree: &mut FileTree, left: Option<usize>) -> bool {
        left.is_none()
            || !tree.archives().is_empty()
            || !self.after_catch_up.is_empty()
            || self.recount_owed
    }

    fn replacing_tree(&self) -> bool {
        self.under_way.iter().any(|rescan| {
            rescan.relative.is_empty() && matches!(rescan.kind, Kind::Walk | Kind::CatchUp)
        })
    }

    /// Whatever is owed once nothing else reads the disk, the last of the passes: the fill, if
    /// the tree came from a saved scan, followed by snapshot inventory and reading.
    /// Workers return any rows to publish under the request ID. Each viewer calls
    /// this when a tree or a batch lands so deferred work can start.
    pub fn start_idle(&mut self, rescanner: &Rescanner, tree: &mut FileTree, focus: Focus) {
        if self.replacing_tree() {
            return;
        }
        if self.recount_owed {
            if self.start_walk(rescanner, tree, Vec::new()) == Start::Started {
                self.recount_owed = false;
            }
            return;
        }
        if tree.from_saved_scan {
            return;
        }
        let mut refreshes = ::std::mem::take(&mut self.after_catch_up).into_iter();
        while let Some(relative) = refreshes.next() {
            if self.start_walk(rescanner, tree, relative.clone()) == Start::Failed {
                self.after_catch_up.push(relative);
                self.after_catch_up.extend(refreshes);
                return;
            }
        }
        if self.replacing_tree() {
            return;
        }
        self.start_archives(rescanner, tree);
        if self.fill_owed {
            match self.start_fill_work(rescanner, tree, focus) {
                Start::Failed => return,
                Start::Skipped => self.fill_owed = false,
                Start::Started | Start::Covered => {
                    self.fill_owed = false;
                    return;
                }
            }
        }
        if cfg!(target_os = "macos") {
            self.start_snapshot_work(rescanner, tree);
        } else if tree.snapshots.is_none() {
            tree.note_snapshots(&[], false);
        }
    }

    fn start_snapshot_work(&mut self, rescanner: &Rescanner, tree: &FileTree) {
        if rescanner.options.max_depth.is_some()
            || self.is_under_way(Kind::Fill)
            || self.is_under_way(Kind::Snapshots)
            || self
                .under_way
                .iter()
                .any(|rescan| rescan.relative.is_empty())
        {
            return;
        }
        if self
            .snapshot_error
            .as_ref()
            .is_some_and(|(retry, _)| Instant::now() < *retry)
        {
            return;
        }
        let folder = || vec![OsString::from(libduscape::snapshots::FOLDER)];
        if let Some((volume, names)) = self.snapshot_pending.clone() {
            let (id, cancel) = self.begin(Kind::Snapshots, folder());
            let launched = rescanner.spawn_snapshots(
                id,
                tree.path_in_filesystem.clone(),
                volume,
                names,
                cancel,
            );
            if self.register_launch(id, "snapshot scan", launched) {
                self.snapshot_pending = None;
            }
        } else if !self.snapshot_checked && tree.snapshots.is_none() {
            let (id, cancel) = self.begin(Kind::Snapshots, folder());
            let launched =
                rescanner.spawn_snapshot_inventory(id, tree.path_in_filesystem.clone(), cancel);
            self.snapshot_checked = self.register_launch(id, "snapshot inventory", launched);
        }
    }

    /// Start again every rescan whose folder holds one of `deleted`, and remember them for a
    /// catch-up or a fill, which are too long to start again. Returns whether any was started.
    pub fn restart_under(
        &mut self,
        rescanner: &Rescanner,
        tree: &FileTree,
        deleted: &[FileToDelete],
    ) -> bool {
        if !deleted.is_empty()
            && (!self.unread_archives.is_empty() || !self.partial_archives.is_empty())
        {
            // A batch can include a failed delete or a partly removed folder
            // whose rescan also restarts here. Keep its archives until it lands.
            let removed: HashSet<PathBuf> = deleted
                .iter()
                .filter(|file| !tree.contains_path(&file.path_to_file))
                .map(|file| file.path_to_file.iter().collect())
                .collect();
            self.forget_archives(|path| path.ancestors().any(|part| removed.contains(part)));
        }
        if self.is_under_way(Kind::CatchUp) || self.is_under_way(Kind::Fill) {
            for file in deleted {
                if let Some((_, folder)) = file.path_to_file.split_last() {
                    self.deleted.insert(folder.iter().collect());
                }
            }
        }
        let mut restart = Vec::new();
        self.under_way.retain(|rescan| {
            // A catch-up's replay ends at the log's id when it began, and a fill's listing may
            // be waiting in its batch: `deleted` is for both.
            if rescan.kind != Kind::Walk {
                return true;
            }
            let holds = deleted
                .iter()
                .any(|file| file.path_to_file.starts_with(&rescan.relative));
            if holds {
                rescan.cancel.store(true, Ordering::Release);
                restart.push(rescan.relative.clone());
            }
            !holds
        });
        if !deleted.is_empty() && tree.recount_after_removal() {
            if self.is_under_way(Kind::CatchUp) {
                self.recount_owed = true;
                return false;
            }
            return self.start_followup(rescanner, tree, Vec::new());
        }
        let mut restarted = false;
        for relative in restart {
            restarted |= self.start_followup(rescanner, tree, relative);
        }
        restarted
    }

    /// Schedule a required refresh. A failed launch leaves it due for a later idle check.
    pub fn start_followup(
        &mut self,
        rescanner: &Rescanner,
        tree: &FileTree,
        relative: Vec<OsString>,
    ) -> bool {
        match self.start_walk(rescanner, tree, relative.clone()) {
            Start::Started => true,
            Start::Failed => {
                if relative.is_empty() {
                    self.recount_owed = true;
                } else if !self.after_catch_up.contains(&relative) {
                    self.after_catch_up.push(relative);
                }
                false
            }
            Start::Covered | Start::Skipped => false,
        }
    }

    /// Rescan `files`, folders a delete removed only part of: the tree's copies are no longer
    /// what is on disk. A rescan under way may have read them before the delete, so it is
    /// started again first, or it would stand in for theirs ([`Self::start`]).
    pub fn rescan_partly_deleted(
        &mut self,
        rescanner: &Rescanner,
        tree: &FileTree,
        files: &[FileToDelete],
    ) {
        self.restart_under(rescanner, tree, files);
        for file in files {
            self.start_followup(rescanner, tree, file.path_to_file.clone());
        }
    }

    /// Combine changed folders so one fresh worker listing covers a batch.
    fn refresh_after_fill(&mut self, parent: &Path) {
        if parent.as_os_str().is_empty() {
            self.recount_owed = true;
        } else {
            self.after_catch_up
                .push(parent.iter().map(OsStr::to_os_string).collect());
        }
    }

    /// Take the archives noted in `tree` as unread, and start the pass that reads them as the
    /// viewer asks, if it is not running already.
    fn start_archives(&mut self, rescanner: &Rescanner, tree: &mut FileTree) {
        self.unread_archives.extend(tree.take_archives());
        if self.unread_archives.is_empty() || self.archive_pass.is_some() {
            return;
        }
        self.next_id += 1;
        let pass = ArchivePass {
            id: self.next_id,
            wanted: Arc::default(),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let launched = rescanner.spawn_archives(
            pass.id,
            tree.path_in_filesystem.clone(),
            Arc::clone(&pass.wanted),
            Arc::clone(&pass.cancel),
        );
        if self.check_launch("archive scan", launched) {
            self.archive_pass = Some(pass);
        }
    }

    /// The archives on screen, by their paths from the root, the most visible first: those still
    /// unread are what the archive pass reads next, and nothing else is read. Called by a viewer
    /// whenever what is on screen changes; an empty list (or one of archives read already) lets
    /// the pass wait.
    pub fn want_archives(&self, visible: impl IntoIterator<Item = PathBuf>) {
        let Some(pass) = &self.archive_pass else {
            return;
        };
        let unread: Vec<PathBuf> = visible
            .into_iter()
            .filter(|path| self.unread_archives.contains(path))
            .collect();
        pass.wanted.set(unread);
    }

    /// Whether `relative` is an archive noted and not read yet: a viewer asks before it works
    /// out a tile's path, to ask the pass only for those.
    #[must_use]
    pub fn is_unread_archive(&self, relative: &Path) -> bool {
        self.unread_archives.contains(relative)
    }

    /// Whether any archive is noted and not read yet.
    #[must_use]
    pub fn has_unread_archives(&self) -> bool {
        !self.unread_archives.is_empty()
    }

    /// Persistent status while the tree contains archive listings cut at the limit on
    /// entries, path depth, or the total names retained.
    #[must_use]
    pub fn archive_notice(&self) -> Option<String> {
        let count = self.partial_archives.len();
        (count > 0).then(|| {
            let noun = if count == 1 {
                "archive listing is"
            } else {
                "archive listings are"
            };
            format!("{count} {noun} partial: over an archive listing limit")
        })
    }

    /// A delete or a folder rescan retires every old listing under it. The next idle
    /// call takes the rescanned folder's archives afresh, even at the same paths.
    fn forget_archives(&mut self, removed: impl Fn(&Path) -> bool) {
        self.partial_archives.retain(|path| !removed(path));
        self.unread_archives.retain(|path| !removed(path));
        if self.unread_archives.is_empty() {
            self.end_archive_pass();
        } else if let Some(pass) = &self.archive_pass {
            pass.wanted.invalidate(removed);
        }
    }

    /// Stop the archive pass and forget what it had left: the tree it was reading for is being
    /// replaced, and the new one notes its own.
    fn stop_archives(&mut self) {
        self.end_archive_pass();
        self.unread_archives.clear();
        self.partial_archives.clear();
    }

    /// Stop the archive pass's threads, keeping what is unread: the next idle call starts a
    /// pass again if there is any.
    fn end_archive_pass(&mut self) {
        if let Some(pass) = self.archive_pass.take() {
            pass.cancel.store(true, Ordering::Release);
            pass.wanted.stop();
        }
    }

    /// Stop every rescan under way, as the viewer moves on to another folder; their outcomes are
    /// dropped when they report.
    pub fn cancel_all(&mut self) {
        self.stop_archives();
        self.recount_owed = false;
        self.fill_owed = false;
        self.launch_error = None;
        self.snapshot_checked = false;
        self.snapshot_pending = None;
        self.snapshot_error = None;
        self.deleted.clear();
        self.after_catch_up.clear();
        for rescan in self.under_way.drain(..) {
            rescan.cancel.store(true, Ordering::Release);
        }
    }

    /// What is being rescanned, for a status line: a folder's path from the root, the root and
    /// `(everything)`, or how many folders. `None` when nothing is.
    #[must_use]
    pub fn describe(&self, root: &Path) -> Option<String> {
        match self.under_way.as_slice() {
            [] => None,
            [one] if one.kind == Kind::CatchUp => {
                Some("the saved scan, being brought up to date".to_string())
            }
            [one] if one.kind == Kind::Fill => Some("filling in the smaller files".to_string()),
            [one] if one.kind == Kind::Snapshots => Some("reading the local snapshots".to_string()),
            [one] if one.relative.is_empty() => Some(format!(
                "{} (everything)",
                libduscape::format::shown_path(root)
            )),
            [one] => Some(
                one.relative
                    .iter()
                    .collect::<PathBuf>()
                    .to_string_lossy()
                    .into_owned(),
            ),
            many => {
                let folders = many.iter().filter(|r| r.kind == Kind::Walk).count();
                // The other is an idle pass: the fill or the snapshots', never both at once.
                let idle = if many.iter().any(|r| r.kind == Kind::Snapshots) {
                    "reading the local snapshots"
                } else {
                    "filling in the smaller files"
                };
                Some(match (folders, folders < many.len()) {
                    (0, _) => idle.to_string(),
                    (1, true) => format!("1 folder, and {idle}"),
                    (n, true) => format!("{} folders, and {idle}", DisplayCount(n as u64)),
                    (n, false) => format!("{} folders", DisplayCount(n as u64)),
                })
            }
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.under_way.is_empty()
    }

    /// How many are under way.
    #[must_use]
    pub fn len(&self) -> usize {
        self.under_way.len()
    }

    /// Those under way, oldest first: each one's id and its folder's path from the scan root.
    pub fn iter(&self) -> impl Iterator<Item = (u64, &[OsString])> {
        self.under_way
            .iter()
            .map(|rescan| (rescan.id, rescan.relative.as_slice()))
    }

    /// The rescan `id` has reported `outcome`: put what it found in `tree`. `None` if it was
    /// stopped in the meantime, and its outcome is dropped.
    ///
    /// Where the user is navigated to may have gone with it; the viewer moves them out to the
    /// nearest folder that is still there (see [`FileTree::current_folder_exists`]).
    pub fn finish(&mut self, id: u64, outcome: Outcome, tree: &mut FileTree) -> Option<Finished> {
        if let Outcome::Archives(batch) = outcome {
            return self.archives_read(id, batch, tree);
        }
        let Some(index) = self.under_way.iter().position(|rescan| rescan.id == id) else {
            libduscape::model::drop_later(outcome);
            return None;
        };
        let mut finished = Finished::default();
        if let Outcome::Filled(batch, left) = outcome {
            return Some(self.finish_fill(index, batch, left, tree));
        }
        let rescan = self.under_way.remove(index);
        if rescan.kind == Kind::CatchUp && !self.deleted.is_empty() {
            // The journal arrived after the catch-up started, possibly even
            // after it finished reading. Only a new walk can order both the
            // listings and the volume sample after these deletions.
            self.deleted.clear();
            self.recount_owed = true;
            libduscape::model::drop_later(outcome);
            return Some(finished);
        }
        // A second pass can discover sharing in the original tree during the rescan.
        // A newly linked file (or a new error) may appear only in the incoming tree.
        if !rescan.relative.is_empty()
            && (matches!(&outcome, Outcome::Scanned(new, ..) if new.needs_recount(&[]))
                || (matches!(outcome, Outcome::Scanned(..) | Outcome::Gone)
                    && tree.needs_recount(&rescan.relative)))
        {
            self.recount_owed = true;
            libduscape::model::drop_later(outcome);
            return Some(finished);
        }
        match outcome {
            Outcome::NotWalked => {}
            Outcome::Recount => self.recount_owed = true,
            Outcome::Scanned(rescanned, duration, small) => {
                if rescan.relative.is_empty() {
                    // The archives noted were the old tree's; the new one has its own.
                    self.stop_archives();
                    // A fill was putting back what the old tree lacked, and this one lacks
                    // nothing or has a fill of its own to come: left running it would read
                    // the whole disk for listings `FileTree::fill` ignores.
                    self.under_way.retain(|other| {
                        let fill = other.kind == Kind::Fill;
                        if fill {
                            other.cancel.store(true, Ordering::Release);
                        }
                        !fill
                    });
                }
                if rescan.relative.is_empty() {
                    libduscape::model::drop_later(tree.replace_whole(*rescanned));
                    self.deleted.clear();
                    self.fill_owed = rescan.kind == Kind::CatchUp;
                    self.snapshot_checked = false;
                    self.snapshot_pending = None;
                    self.snapshot_error = None;
                    finished.changed = true;
                    finished.whole = Some((duration, small));
                } else {
                    finished.old = tree.graft(&rescan.relative, *rescanned);
                    finished.changed = finished.old.is_some();
                    finished.refined_folder = finished.changed.then(|| {
                        rescan
                            .relative
                            .iter()
                            .fold(tree.path_in_filesystem.clone(), |path, name| {
                                path.join(name)
                            })
                    });
                }
            }
            Outcome::Gone => finished.changed = tree.remove_path(&rescan.relative),
            Outcome::SnapshotInventory(inventory) => {
                finished.changed = self.finish_snapshot_inventory(inventory, tree);
            }
            Outcome::SnapshotReadFailed(request, error) => {
                self.snapshot_pending = Some(request);
                self.retry_snapshot("read", &error);
            }
            Outcome::Snapshots(None) => {}
            Outcome::Snapshots(Some(mut read)) => {
                self.snapshot_error = None;
                // The snapshot folder is a synthetic graft. Carry over both
                // mount failures and any individual entry failures.
                tree.failed_to_read += read.failed_to_read;
                tree.issues.merge(::std::mem::take(&mut read.issues));
                finished.old = tree.graft(&rescan.relative, *read);
                finished.changed = finished.old.is_some();
                if let Some(noted) = &mut tree.snapshots {
                    noted.read = true;
                }
            }
            Outcome::Filled(..) | Outcome::Archives(..) => unreachable!("handled above"),
        }
        if finished.changed {
            let replaced: PathBuf = rescan.relative.iter().collect();
            self.forget_archives(|path| path.starts_with(&replaced));
        }
        finished.relative = rescan.relative;
        Some(finished)
    }
}

impl Rescans {
    fn retry_snapshot(&mut self, operation: &str, error: &std::io::Error) {
        // Completion immediately triggers another idle check.
        self.snapshot_error = Some((
            Instant::now() + Duration::from_secs(2),
            format!("Could not {operation} snapshots: {error}"),
        ));
    }

    fn finish_snapshot_inventory(
        &mut self,
        inventory: std::io::Result<Option<SnapshotInventory>>,
        tree: &mut FileTree,
    ) -> bool {
        let inventory = match inventory {
            Ok(inventory) => inventory,
            Err(error) => {
                self.snapshot_checked = false;
                self.retry_snapshot("list", &error);
                return false;
            }
        };
        self.snapshot_error = None;
        self.snapshot_checked = true;
        let names = inventory
            .as_ref()
            .map_or(&[][..], |(_, names)| names.as_slice());
        let changed = tree.note_snapshots(names, false);
        if changed && crate::snapshots::can_read() {
            self.snapshot_pending = inventory;
        }
        changed
    }

    fn finish_fill(
        &mut self,
        index: usize,
        batch: Vec<(PathBuf, DirEntries)>,
        mut left: Option<usize>,
        tree: &mut FileTree,
    ) -> Finished {
        let mut finished = Finished::default();
        let mut done = Vec::with_capacity(batch.len());
        let mut refresh: Option<PathBuf> = None;
        for (path, listing) in batch {
            if let Ok(relative) = path.strip_prefix(&tree.path_in_filesystem)
                && self.deleted.remove(relative)
            {
                // A worker will list this folder again. Skipping the stale
                // batch avoids filesystem calls and stale rows on the UI thread.
                if let Some(parent) = &mut refresh {
                    while !relative.starts_with(&*parent) {
                        parent.pop();
                    }
                } else {
                    refresh = Some(relative.to_path_buf());
                }
                continue;
            }
            match tree.try_fill(&path, &listing) {
                Some(true) => {
                    finished.changed = true;
                    done.push(path);
                }
                Some(false) => {}
                None => {
                    // Both viewers start idle work on the final batch.
                    // End a stale fill now, even if thousands of folders
                    // remain, and reject later batches under this id.
                    self.recount_owed = true;
                    self.under_way[index].cancel.store(true, Ordering::Release);
                    left = None;
                    break;
                }
            }
        }
        if let Some(parent) = refresh {
            self.refresh_after_fill(&parent);
        }
        if left.is_none() {
            self.under_way.remove(index);
            self.deleted.clear();
        }
        finished.filled = Some((done, left));
        finished
    }

    /// A gathering of the archive pass: each archive read becomes a folder of its entries in
    /// `tree`, one that would not read stays a file, and neither is asked for again. Reported
    /// as a fill's batch is ([`Finished::filled`]): the folders above each archive changed,
    /// for a viewer to lay out again if it shows one, and the pass still running.
    fn archives_read(
        &mut self,
        id: u64,
        batch: Vec<crate::archives::Read>,
        tree: &mut FileTree,
    ) -> Option<Finished> {
        let Some(pass) = self.archive_pass.as_ref().filter(|pass| pass.id == id) else {
            libduscape::model::drop_later(batch);
            return None;
        };
        let mut finished = Finished::default();
        let mut folders: HashSet<PathBuf> = HashSet::new();
        for (relative, read) in batch {
            if pass.wanted.superseded(&relative) || !self.unread_archives.remove(&relative) {
                libduscape::model::drop_later(read);
                pass.wanted.done(&relative);
                continue;
            }
            let (contents, truncated) = match read {
                Ok(index) => index,
                Err(failure) => {
                    self.recount_owed |= tree.archive_changed(&relative, failure);
                    pass.wanted.done(&relative);
                    continue;
                }
            };
            if tree.install_archive(&relative, contents) {
                self.partial_archives.remove(&relative);
                if truncated {
                    self.partial_archives.insert(relative.clone());
                }
                finished.changed = true;
                let mut above = relative.parent();
                while let Some(folder) = above {
                    folders.insert(tree.path_in_filesystem.join(folder));
                    above = folder.parent();
                }
            } else {
                // A current request failed the scan identity check. Refresh the
                // listing and its charges before requesting the new index.
                self.recount_owed = true;
            }
            pass.wanted.done(&relative);
        }
        finished.filled = Some((
            folders.into_iter().collect(),
            (!self.recount_owed).then_some(self.unread_archives.len()),
        ));
        if self.unread_archives.is_empty() {
            // Nothing left to ask for: the threads go, and a rescan that notes archives again
            // starts a pass of its own (`start_archives`).
            self.end_archive_pass();
        }
        Some(finished)
    }
}

/// Runs the second pass over a whole tree's small files, in the background, the folder the user
/// is in first, and hands each batch of findings to `deliver` with the generation it was started
/// under and how many files are left — `None` once it has finished.
pub struct Refiner {
    threads: usize,
    running: Arc<AtomicBool>,
    deliver: Arc<Deliver>,
    generation: u64,
    cancel: Option<Arc<AtomicBool>>,
    left: Option<usize>,
    launch_error: Option<String>,
    #[cfg(test)]
    fail_launch: bool,
    // Grafted folders were refined by the rescan before they reached the viewer.
    skipped: Vec<PathBuf>,
}

/// Where a [`Refiner`] sends findings: generation, findings, files left (`None` when done).
type Deliver = dyn Fn(u64, Vec<Found>, Option<usize>) + Send + Sync;

impl Refiner {
    pub fn new(
        threads: usize,
        running: Arc<AtomicBool>,
        deliver: impl Fn(u64, Vec<Found>, Option<usize>) + Send + Sync + 'static,
    ) -> Self {
        Self {
            threads,
            running,
            deliver: Arc::new(deliver),
            generation: 0,
            cancel: None,
            left: None,
            launch_error: None,
            #[cfg(test)]
            fail_launch: false,
            skipped: Vec::new(),
        }
    }

    /// A new tree invalidates even results already queued for delivery.
    pub fn start(&mut self, small: SmallFiles, focus: Focus) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.generation += 1;
        self.skipped.clear();
        self.left = None;
        self.launch_error = None;
        if !small.is_empty() {
            let cancel = Arc::new(AtomicBool::new(false));
            let len = small.len();
            match self.spawn(self.generation, small, focus, Arc::clone(&cancel)) {
                Ok(()) => {
                    self.cancel = Some(cancel);
                    self.left = Some(len);
                }
                Err(error) => {
                    self.launch_error = Some(format!("Could not start refinement: {error}"));
                }
            }
        }
    }

    pub fn skip(&mut self, folder: PathBuf) {
        if self.cancel.is_some() {
            self.skipped.push(folder);
        }
    }

    #[must_use]
    pub fn remaining(&self) -> Option<usize> {
        self.left
    }

    #[must_use]
    pub fn launch_error(&self) -> Option<&str> {
        self.launch_error.as_deref()
    }

    /// Apply a batch from the current tree. Returns whether the visible folder
    /// needs a new layout. Findings elsewhere can still change the root total.
    pub fn apply(
        &mut self,
        tree: &mut FileTree,
        generation: u64,
        mut found: Vec<Found>,
        left: Option<usize>,
    ) -> bool {
        if generation != self.generation || self.cancel.is_none() {
            return false;
        }
        self.left = left;
        found.retain(|item| !self.skipped.iter().any(|path| item.dir.starts_with(path)));
        if left.is_none() {
            self.cancel = None;
            self.skipped.clear();
        }
        let here = tree.get_current_path();
        let visible = found.iter().any(|item| item.dir.starts_with(&here));
        tree.apply_found(&found) > 0 && visible
    }

    /// Probe `small` in the background. `focus` is read before each directory is chosen, so the
    /// folder the user moves to is taken next. Setting `cancel` stops it.
    pub fn spawn(
        &self,
        generation: u64,
        small: SmallFiles,
        focus: Focus,
        cancel: Arc<AtomicBool>,
    ) -> std::io::Result<()> {
        #[cfg(test)]
        if self.fail_launch {
            return Err(std::io::Error::other("injected worker launch failure"));
        }
        let threads = self.threads;
        let running = Arc::clone(&self.running);
        let deliver = Arc::clone(&self.deliver);
        thread::Builder::new()
            .name(format!("refine_{generation}"))
            .spawn(move || {
                let keep_going =
                    || running.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire);
                refine(small, threads, &focus, &keep_going, |found, left| {
                    deliver(generation, found, Some(left));
                    true
                });
                if keep_going() {
                    deliver(generation, Vec::new(), None);
                }
            })
            .map(|_| ())
    }
}

#[cfg(test)]
mod archive_tests {
    use super::*;
    use libduscape::model::ArchiveContents;

    #[test]
    fn partial_archive_notice_survives_the_pass_and_clears_with_the_tree() {
        let root = PathBuf::from("archive-notice-test");
        let mut tree = FileTree::new(Folder::new(&root), root.clone());
        tree.add_entry(
            libduscape::scan::EntryMeta {
                size: 100,
                apparent: 100,
                ..Default::default()
            },
            &root.join("large.zip"),
        );
        let mut rescans = Rescans {
            archive_pass: Some(ArchivePass {
                id: 1,
                wanted: Arc::default(),
                cancel: Arc::new(AtomicBool::new(false)),
            }),
            ..Default::default()
        };
        rescans.unread_archives.insert(PathBuf::from("large.zip"));
        rescans.unread_archives.insert(PathBuf::from("other.zip"));
        let contents =
            ArchiveContents::new(&[libduscape::archive::Member::for_test(&["kept"], 10, false)]);
        let result = rescans
            .finish(
                1,
                Outcome::Archives(vec![(PathBuf::from("large.zip"), Ok((contents, true)))]),
                &mut tree,
            )
            .unwrap();
        assert!(result.changed);
        // A duplicate response cannot change a folder already expanded or clear its notice.
        let duplicate = rescans
            .finish(
                1,
                Outcome::Archives(vec![(
                    PathBuf::from("large.zip"),
                    Ok((ArchiveContents::new(&[]), false)),
                )]),
                &mut tree,
            )
            .unwrap();
        assert!(!duplicate.changed);
        rescans
            .finish(
                1,
                Outcome::Archives(vec![(
                    PathBuf::from("other.zip"),
                    Err(libduscape::archive::FailedRead::Unavailable),
                )]),
                &mut tree,
            )
            .unwrap();
        assert!(rescans.archive_pass.is_none());
        assert!(rescans.archive_notice().unwrap().contains("partial"));
        rescans.stop_archives();
        assert!(rescans.archive_notice().is_none());
    }
}

/// What lands from a pass that read the disk before a delete, or beside another pass.
#[cfg(test)]
mod landing_tests {
    use super::*;
    use libduscape::scan::EntryMeta;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    /// A folder with `folder/gone` and `folder/kept` in it, and a rescanner that reports here.
    struct Fixture {
        root: PathBuf,
        rescanner: Rescanner,
        landed: Receiver<(u64, Outcome)>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = ::std::fs::remove_dir_all(&self.root);
        }
    }

    fn fixture(name: &str) -> Fixture {
        fixture_with_options(name, ScanOptions::default())
    }

    fn fixture_with_options(name: &str, options: ScanOptions) -> Fixture {
        let root = ::std::env::temp_dir().join(format!("duscape-{name}-{}", ::std::process::id()));
        let _ = ::std::fs::remove_dir_all(&root);
        ::std::fs::create_dir_all(root.join("folder")).expect("a fixture");
        let root = root.canonicalize().expect("just made");
        for file in ["gone", "kept"] {
            ::std::fs::write(root.join("folder").join(file), [1; 5000]).expect("a fixture");
        }
        let (sender, landed) = channel();
        let sender = ::std::sync::Mutex::new(sender);
        let rescanner = Rescanner::new(
            options,
            Arc::new(AtomicBool::new(true)),
            move |id, outcome| {
                let _ = sender.lock().expect("the sender").send((id, outcome));
            },
        );
        Fixture {
            root,
            rescanner,
            landed,
        }
    }

    impl Fixture {
        /// The tree as a pass that read the folder before the delete has it.
        fn tree(&self) -> FileTree {
            let mut tree = FileTree::new(Folder::new(&self.root), self.root.clone());
            for file in ["gone", "kept"] {
                let meta = EntryMeta {
                    size: 8192,
                    apparent: 5000,
                    ..Default::default()
                };
                tree.add_entry(meta, &self.root.join("folder").join(file));
            }
            tree
        }

        /// `folder/gone` deleted, from the disk and from `tree`.
        fn delete(&self, tree: &mut FileTree) -> FileToDelete {
            let file = target(tree, &["folder", "gone"]);
            ::std::fs::remove_file(self.root.join("folder/gone")).expect("there");
            assert!(tree.remove_path(&file.path_to_file));
            file
        }

        fn next(&self) -> (u64, Outcome) {
            self.landed
                .recv_timeout(Duration::from_secs(20))
                .expect("a rescan reports")
        }
    }

    fn target(tree: &FileTree, path: &[&str]) -> FileToDelete {
        let path: Vec<OsString> = path.iter().map(OsString::from).collect();
        let entry = libduscape::tiles::FileMetadata {
            name: path.last().expect("a name").clone(),
            size: 0,
            descendants: None,
            percentage: 0.0,
            file_type: libduscape::tiles::FileType::File,
        };
        FileToDelete::in_current_tree(tree, &path, &entry)
    }

    fn has(tree: &FileTree, path: &str) -> bool {
        let path: Vec<OsString> = path.split('/').map(OsString::from).collect();
        tree.get_current_folder().path(&path).is_some()
    }

    fn whole(tree: FileTree) -> Outcome {
        Outcome::Scanned(Box::new(tree), Duration::ZERO, SmallFiles::default())
    }

    impl Fixture {
        /// Drive the same sequence as a viewer, including a recount requested by the result.
        fn rescan_folder(&self, tree: &mut FileTree) -> usize {
            self.rescan(tree, &["folder"])
        }

        fn rescan(&self, tree: &mut FileTree, path: &[&str]) -> usize {
            let mut scans = Rescans::default();
            assert!(scans.start(
                &self.rescanner,
                tree,
                path.iter().map(OsString::from).collect()
            ));
            let mut passes = 0;
            while !scans.is_empty() {
                let (id, result) = self.next();
                let finished = scans.finish(id, result, tree).expect("current rescan");
                if scans.recount_owed {
                    assert!(!finished.changed, "never display an inconsistent graft");
                }
                if let Some((_, small)) = finished.whole {
                    crate::refine::finish(tree, small, self.rescanner.options);
                }
                scans.start_idle(&self.rescanner, tree, Focus::default());
                passes += 1;
                assert!(passes <= 2);
            }
            let (fresh, failed) = crate::scan_into_tree(&self.root, ScanOptions::default());
            assert_eq!(tree.total_sizes(), fresh.total_sizes());
            assert_eq!(tree.get_total_descendants(), fresh.get_total_descendants());
            assert_eq!(tree.failed_to_read, failed);
            assert_eq!(tree.issues.total(), fresh.issues.total());
            passes
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_small_clone_and_hard_links_survive_folder_and_whole_rescans() {
        use std::fs;
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        let Some(base) = std::env::var_os("DUSCAPE_TEST_REFLINK_DIR") else {
            return;
        };
        let root = PathBuf::from(base).join(format!("duscape-mixed-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        for dir in ["a", "b"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        let original = root.join("a/source");
        fs::write(&original, [23u8; 8192]).unwrap();
        let source = fs::File::open(&original).unwrap();
        source.sync_all().unwrap();
        let copy = fs::File::create(root.join("b/copy")).unwrap();
        // SAFETY: FICLONE receives two live descriptors.
        assert_eq!(
            unsafe {
                libc::ioctl(
                    copy.as_raw_fd(),
                    0x4004_9409 as libc::Ioctl,
                    source.as_raw_fd(),
                )
            },
            0
        );
        let options = ScanOptions::default();
        let (mut tree, _) = crate::scan_into_tree(&root, options);
        let expected = tree.total_sizes();
        assert_eq!(expected.apparent, 8192);
        let marker = root.join("#snapshot");
        for symlink in [false, true] {
            if symlink {
                std::os::unix::fs::symlink("a", &marker).unwrap();
            } else {
                fs::write(&marker, []).unwrap();
            }
            let (with_marker, _) = crate::scan_into_tree(&root, options);
            // btrfs can allocate a full block for the symlink itself.
            let extra = u128::from(marker.symlink_metadata().unwrap().blocks()) * 512;
            assert_eq!(with_marker.total_sizes().disk, expected.disk + extra);
            assert!(with_marker.issues.is_empty());
            fs::remove_file(&marker).unwrap();
        }
        fs::hard_link(&original, root.join("a/local")).unwrap();
        fs::hard_link(&original, root.join("b/remote")).unwrap();
        assert_eq!(
            crate::scan_into_tree(&root, options).0.total_sizes(),
            expected
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = Rescanner::new(
            options,
            Arc::new(AtomicBool::new(true)),
            move |id, result| {
                tx.send((id, result)).unwrap();
            },
        );
        for path in [vec![OsString::from("a")], vec![]] {
            let mut scans = Rescans::default();
            assert!(scans.start(&worker, &tree, path));
            let (id, result) = rx.recv_timeout(Duration::from_secs(30)).unwrap();
            let finished = scans.finish(id, result, &mut tree).unwrap();
            let (_, small) = finished.whole.expect("sharing requires a whole recount");
            crate::refine::finish(&mut tree, small, options);
            assert_eq!(tree.total_sizes(), expected);
            assert_eq!(tree.get_total_descendants(), 6);
        }
        // A vanished snapshot folder changes probing throughout its parent.
        // Include the whole scan's second pass, as both viewers do.
        fs::remove_file(root.join("a/local")).unwrap();
        fs::remove_file(root.join("b/remote")).unwrap();
        fs::create_dir(&marker).unwrap();
        let (mut excluded, _) = crate::scan_into_tree(&root, options);
        assert_eq!(excluded.total_sizes().apparent, 2 * expected.apparent);
        fs::remove_dir(&marker).unwrap();
        let f = Fixture {
            root,
            rescanner: worker,
            landed: rx,
        };
        f.rescan(&mut excluded, &["#snapshot"]);
        assert_eq!(excluded.total_sizes(), expected);
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_ancestor_triggers_a_recount_before_grafting() {
        use std::fs;
        let fixture = fixture("rescan-moved-parent");
        let current = fixture.root.join("current");
        fs::create_dir_all(current.join("data")).unwrap();
        fs::write(current.join("data/old"), [1; 4096]).unwrap();
        fs::create_dir_all(fixture.root.join("v2/data")).unwrap();
        fs::write(fixture.root.join("v2/data/new"), [2; 32768]).unwrap();
        let (mut tree, _) = crate::scan_into_tree(&fixture.root, ScanOptions::default());
        fs::remove_dir_all(&current).unwrap();
        std::os::unix::fs::symlink("v2", &current).unwrap();
        assert_eq!(fixture.rescan(&mut tree, &["current", "data"]), 2);
        assert!(matches!(
            tree.item_in_current_folder("current".as_ref()),
            Some(libduscape::model::FileOrFolder::File(_))
        ));
        assert!(tree.scanned_inode(&["v2".into(), "data".into()]).is_some());
    }

    #[test]
    fn depth_zero_lists_the_root_on_initial_and_whole_rescan() {
        let options = ScanOptions {
            max_depth: Some(0),
            ..Default::default()
        };
        let fixture = fixture_with_options("rescan-depth-zero", options);
        let file = fixture.root.join("top");
        std::fs::write(&file, [1; 4096]).unwrap();
        let (mut tree, _) = crate::scan_into_tree(&fixture.root, options);
        assert_eq!(tree.get_total_descendants(), 2);
        std::fs::write(&file, [2; 16384]).unwrap();
        let mut scans = Rescans::default();
        assert!(scans.start(&fixture.rescanner, &tree, vec![]));
        let (id, outcome) = fixture.next();
        assert!(scans.finish(id, outcome, &mut tree).unwrap().changed);
        assert_eq!(tree.total_sizes().apparent, 16384);
        assert_eq!(tree.get_total_descendants(), 2);
    }

    #[test]
    fn rescanning_a_folder_replaced_by_a_file_accounts_for_its_new_contents() {
        let fixture = fixture("rescan-now-file");
        let mut tree = fixture.tree();
        let path = fixture.root.join("folder");
        std::fs::remove_dir_all(&path).unwrap();
        std::fs::write(path, [3; 32768]).unwrap();
        assert_eq!(fixture.rescan_folder(&mut tree), 2);
        assert!(has(&tree, "folder"));
        assert_eq!(tree.total_sizes().apparent, 32768);
    }

    #[test]
    fn a_lost_scan_root_clears_the_previous_tree_and_records_the_error() {
        let fixture = fixture("rescan-lost-root");
        let mut tree = fixture.tree();
        std::fs::remove_dir_all(&fixture.root).unwrap();
        let mut scans = Rescans::default();
        assert!(scans.start(&fixture.rescanner, &tree, Vec::new()));
        let (id, result) = fixture.next();
        assert!(scans.finish(id, result, &mut tree).unwrap().changed);
        assert_eq!(tree.get_total_size(), 0);
        assert_eq!(tree.failed_to_read, 1);
        assert_eq!(tree.issues.total(), 1);
        assert_eq!(tree.path_in_filesystem, fixture.root);
    }

    #[cfg(unix)]
    #[test]
    fn an_inaccessible_parent_is_reported_by_the_recount() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = fixture("rescan-lost-parent");
        let parent = fixture.root.join("folder");
        let inner = parent.join("inner");
        std::fs::create_dir(&inner).unwrap();
        let (mut tree, _) = crate::scan_into_tree(&fixture.root, ScanOptions::default());
        let permissions = parent.metadata().unwrap().permissions();
        std::fs::set_permissions(&parent, PermissionsExt::from_mode(0o000)).unwrap();
        // A privileged user may still see through the parent.
        if inner.symlink_metadata().is_err() {
            assert_eq!(fixture.rescan(&mut tree, &["folder", "inner"]), 2);
            assert_eq!(tree.failed_to_read, 1);
        }
        std::fs::set_permissions(parent, permissions).unwrap();
    }

    #[test]
    fn a_rescan_inside_a_vanished_archive_relists_the_backing_directory() {
        let fixture = fixture("rescan-lost-archive");
        let archive = Path::new("folder/app.zip");
        let disk = fixture.root.join(archive);
        std::fs::write(
            &disk,
            libduscape::archive::stored_zip(&[("inside/example", b"text"), ("sibling", b"other")]),
        )
        .unwrap();
        let (mut tree, _) = crate::scan_into_tree(&fixture.root, ScanOptions::default());
        assert!(tree.expand_archive(
            archive,
            &libduscape::archive::read_index(&disk).unwrap().members
        ));
        assert!(has(&tree, "folder/app.zip/inside/example"));
        std::fs::remove_file(disk).unwrap();
        assert_eq!(
            fixture.rescan(&mut tree, &["folder", "app.zip", "inside"]),
            1
        );
        assert!(!has(&tree, "folder/app.zip"));
        assert!(has(&tree, "folder/kept"));
    }

    #[cfg(unix)]
    #[test]
    fn folder_rescan_recounts_new_and_removed_links_across_siblings() {
        let fixture = fixture("rescan-cross-links");
        let other = fixture.root.join("sibling");
        ::std::fs::create_dir(&other).unwrap();
        let original = other.join("original");
        ::std::fs::write(&original, [7; 8192]).unwrap();
        let (mut tree, _) = crate::scan_into_tree(&fixture.root, ScanOptions::default());
        let link = fixture.root.join("folder/second");
        assert_eq!(fixture.rescan_folder(&mut tree), 1);
        ::std::fs::hard_link(&original, &link).unwrap();
        assert_eq!(fixture.rescan_folder(&mut tree), 2, "new link discovered");
        assert_eq!(tree.hard_linked_files(), 1);
        ::std::fs::remove_file(link).unwrap();
        assert_eq!(
            fixture.rescan_folder(&mut tree),
            1,
            "known link, recount immediately"
        );
        assert_eq!(tree.hard_linked_files(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn folder_rescan_updates_read_failures_in_both_directions() {
        use ::std::os::unix::fs::PermissionsExt;
        let fixture = fixture("rescan-access");
        let inner = fixture.root.join("folder/inner");
        ::std::fs::create_dir(&inner).unwrap();
        ::std::fs::write(inner.join("file"), [3; 128]).unwrap();
        let (mut tree, _) = crate::scan_into_tree(&fixture.root, ScanOptions::default());
        let permissions = inner.metadata().unwrap().permissions();
        ::std::fs::set_permissions(&inner, ::std::fs::Permissions::from_mode(0o0)).unwrap();
        // Root and some filesystems can still read a mode-zero directory.
        if ::std::fs::read_dir(&inner).is_err() {
            fixture.rescan_folder(&mut tree);
            assert_eq!(tree.failed_to_read, 1);
        }
        ::std::fs::set_permissions(&inner, permissions).unwrap();
        fixture.rescan_folder(&mut tree);
        assert_eq!(tree.failed_to_read, 0);
    }

    #[test]
    fn a_folder_rescan_replaces_exclusion_notes_in_both_directions() {
        let f = fixture("rescan-notes");
        let (mut tree, _) = crate::scan_into_tree(&f.root, ScanOptions::default());
        let path = f.root.join("folder/#snapshot");
        std::fs::create_dir(&path).unwrap();
        f.rescan_folder(&mut tree);
        assert!(!tree.issues.is_empty());
        std::fs::remove_dir(&path).unwrap();
        f.rescan_folder(&mut tree);
        assert!(tree.issues.is_empty());
    }

    #[test]
    fn a_removed_subtree_with_aliases_recounts_its_siblings() {
        let f = fixture("subtree-links");
        if std::fs::hard_link(f.root.join("folder/gone"), f.root.join("alias")).is_err() {
            return; // Some filesystem fixtures have no hard links.
        }
        let (mut tree, _) = crate::scan_into_tree(&f.root, ScanOptions::default());
        if tree.hard_linked_files() == 0 {
            return; // This walker did not report link identities.
        }
        let folder = target(&tree, &["folder"]);
        std::fs::remove_dir_all(f.root.join("folder")).unwrap();
        tree.delete_file(&folder);
        let mut scans = Rescans::default();
        assert!(scans.restart_under(&f.rescanner, &tree, &[folder]));
        let (id, outcome) = f.next();
        assert!(
            scans
                .finish(id, outcome, &mut tree)
                .unwrap()
                .whole
                .is_some()
        );
        let fresh = crate::scan_into_tree(&f.root, ScanOptions::default()).0;
        assert_eq!(tree.total_sizes(), fresh.total_sizes());
        assert!(scans.is_empty());
    }

    #[test]
    fn a_missing_exclusion_rechecks_the_parent() {
        let f = fixture("gone-snapshot");
        let path = f.root.join("folder/#snapshot");
        std::fs::create_dir(&path).unwrap();
        let (mut tree, _) = crate::scan_into_tree(&f.root, ScanOptions::default());
        assert!(!tree.issues.is_empty());
        std::fs::remove_dir(&path).unwrap();
        f.rescan(&mut tree, &["folder", "#snapshot"]);
        assert!(tree.issues.is_empty());
        assert!(!has(&tree, "folder/#snapshot"));
    }

    #[test]
    fn failed_index_reads_refresh_only_changed_listings() {
        use std::fs;
        for change in ["gone", "directory", "larger", "unchanged"] {
            let f = fixture(&format!("failed-archive-{change}"));
            let zip = PathBuf::from("folder/app.zip");
            let path = f.root.join(&zip);
            fs::write(&path, b"invalid").unwrap();
            let (mut tree, _) = crate::scan_into_tree(&f.root, ScanOptions::default());
            let mut scans = Rescans::default();
            scans.start_idle(&f.rescanner, &mut tree, Focus::default());
            match change {
                "gone" => fs::remove_file(&path).unwrap(),
                "directory" => {
                    fs::remove_file(&path).unwrap();
                    fs::create_dir(&path).unwrap();
                    fs::write(path.join("new"), [7; 8192]).unwrap();
                }
                "larger" => fs::write(&path, [5; 8192]).unwrap(),
                _ => {}
            }
            scans.want_archives([zip]);
            let (id, outcome) = f.next();
            let finished = scans.finish(id, outcome, &mut tree).unwrap();
            assert!(!finished.changed);
            assert_eq!(scans.recount_owed, change != "unchanged");
            if change != "unchanged" {
                assert!(finished.filled.unwrap().1.is_none());
                scans.start_idle(&f.rescanner, &mut tree, Focus::default());
                let (id, outcome) = f.next();
                assert!(
                    scans
                        .finish(id, outcome, &mut tree)
                        .unwrap()
                        .whole
                        .is_some()
                );
            }
            let fresh = crate::scan_into_tree(&f.root, ScanOptions::default()).0;
            assert_eq!(tree.total_sizes(), fresh.total_sizes());
            assert_eq!(tree.get_total_descendants(), fresh.get_total_descendants());
        }
    }

    #[test]
    fn a_replacement_before_first_zip_request_requires_a_fresh_listing() {
        let f = fixture("zip-before-first-read");
        let zip = PathBuf::from("folder/app.zip");
        let path = f.root.join(&zip);
        std::fs::write(&path, libduscape::archive::stored_zip(&[("old", b"old")])).unwrap();
        let (mut tree, _) = crate::scan_into_tree(&f.root, ScanOptions::default());
        let mut scans = Rescans::default();
        scans.start_idle(&f.rescanner, &mut tree, Focus::default());
        std::fs::rename(&path, f.root.join("previous")).unwrap();
        std::fs::write(
            &path,
            libduscape::archive::stored_zip(&[("new", &[5; 8192])]),
        )
        .unwrap();
        scans.want_archives([zip.clone()]);
        let (id, outcome) = f.next();
        assert!(!scans.finish(id, outcome, &mut tree).unwrap().changed);
        assert!(!has(&tree, "folder/app.zip/new"));
        assert!(scans.recount_owed);
        scans.start_idle(&f.rescanner, &mut tree, Focus::default());
        let (id, outcome) = f.next();
        assert!(
            scans
                .finish(id, outcome, &mut tree)
                .unwrap()
                .whole
                .is_some()
        );
        scans.start_idle(&f.rescanner, &mut tree, Focus::default());
        scans.want_archives([zip]);
        let (id, outcome) = f.next();
        assert!(scans.finish(id, outcome, &mut tree).unwrap().changed);
        assert!(has(&tree, "folder/app.zip/new"));
        let fresh = crate::scan_into_tree(&f.root, ScanOptions::default()).0;
        assert_eq!(tree.total_sizes(), fresh.total_sizes());
    }

    #[test]
    fn a_late_archive_read_cannot_consume_the_request_after_a_folder_rescan() {
        let fixture = fixture("archive-replaced");
        let app = PathBuf::from("folder").join("app.zip");
        let write_zip = |name| {
            std::fs::write(
                fixture.root.join(&app),
                libduscape::archive::stored_zip(&[(name, b"bytes")]),
            )
            .unwrap();
        };
        write_zip("old.txt");
        let mut tree = fixture.tree();
        tree.add_entry(EntryMeta::default(), &fixture.root.join(&app));
        // Keep the pass alive for another folder as the first one changes.
        let other = PathBuf::from("other.zip");
        tree.add_entry(EntryMeta::default(), &fixture.root.join(&other));
        let mut rescans = Rescans::default();
        rescans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
        rescans.want_archives([app.clone()]);
        let (pass, late) = fixture.next();

        write_zip("new.txt");
        assert!(rescans.start(&fixture.rescanner, &tree, vec!["folder".into()]));
        let (id, fresh) = fixture.next();
        assert!(rescans.finish(id, fresh, &mut tree).unwrap().changed);
        rescans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
        rescans.want_archives([app.clone()]);
        assert!(!rescans.finish(pass, late, &mut tree).unwrap().changed);
        assert!(rescans.is_unread_archive(&app));
        let (id, fresh) = fixture.next();
        assert_eq!(id, pass);
        assert!(rescans.finish(id, fresh, &mut tree).unwrap().changed);
        assert!(has(&tree, "folder/app.zip/new.txt"));
        assert!(!has(&tree, "folder/app.zip/old.txt"));
        assert!(!rescans.is_unread_archive(&app));
        assert!(rescans.is_unread_archive(&other));
        rescans.cancel_all();
    }

    #[test]
    fn removing_the_last_unread_archive_retires_its_pass() {
        let fixture = fixture("archive-removed");
        for action in ["rescan", "gone", "delete"] {
            let mut tree = fixture.tree();
            let app = fixture.root.join("folder").join("app.zip");
            tree.add_entry(EntryMeta::default(), &app);
            let mut rescans = Rescans::default();
            rescans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
            let cancel = Arc::clone(&rescans.archive_pass.as_ref().unwrap().cancel);
            if action == "delete" {
                let file = target(&tree, &["folder", "app.zip"]);
                let gone = fixture.delete(&mut tree);
                rescans.restart_under(&fixture.rescanner, &tree, &[gone, file.clone()]);
                assert!(rescans.has_unread_archives(), "the archive deletion failed");
                assert!(tree.remove_path(&file.path_to_file));
                rescans.restart_under(&fixture.rescanner, &tree, &[file]);
            } else {
                let (id, _) = rescans.begin(Kind::Walk, vec!["folder".into()]);
                let outcome = if action == "gone" {
                    Outcome::Gone
                } else {
                    let folder = fixture.root.join("folder");
                    whole(FileTree::new(Folder::new(&folder), &folder))
                };
                assert!(rescans.finish(id, outcome, &mut tree).unwrap().changed);
                rescans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
            }
            assert!(!rescans.has_unread_archives(), "{action}");
            assert!(rescans.archive_pass.is_none(), "{action}");
            assert!(cancel.load(Ordering::Acquire), "{action}");
        }
    }

    #[test]
    fn a_catch_up_does_not_put_back_what_was_deleted_under_it() {
        let fixture = fixture("deleted-under-catch-up");
        let mut tree = fixture.tree();
        let mut rescans = Rescans::default();
        let (id, _) = rescans.begin(Kind::CatchUp, Vec::new());
        let read_before = fixture.tree();
        let file = fixture.delete(&mut tree);
        rescans.restart_under(&fixture.rescanner, &tree, &[file]);
        let stale = rescans.finish(id, whole(read_before), &mut tree).unwrap();
        assert!(!stale.changed);
        assert!(has(&tree, "folder/kept") && !has(&tree, "folder/gone"));
        assert!(rescans.deleted.is_empty(), "nothing left to forget");
        rescans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
        let (id, outcome) = fixture.next();
        assert!(rescans.finish(id, outcome, &mut tree).unwrap().changed);
        assert!(has(&tree, "folder/kept") && !has(&tree, "folder/gone"));
    }

    #[test]
    fn a_changed_retained_row_during_fill_requests_a_recount_without_double_charging() {
        for change in ["renamed", "removed", "folder", "resized", "replaced"] {
            let fixture = fixture(&format!("fill-drift-{change}"));
            let mut tree = FileTree::new(Folder::new(&fixture.root), &fixture.root);
            let path = fixture.root.join("folder");
            let mut saved = DirEntries::new(Arc::from(path.as_path()));
            let mut retained = EntryMeta {
                size: 2 << 20,
                apparent: 2 << 20,
                inode: 11,
                links: 1,
                ..Default::default()
            };
            let small = EntryMeta {
                size: 1024,
                apparent: 1024,
                inode: 12,
                links: 1,
                ..Default::default()
            };
            saved.push("large".as_ref(), retained);
            saved.unlisted.add(&small);
            tree.add_dir_entries(saved);
            let before = tree.total_sizes();
            let mut current = DirEntries::new(Arc::from(path.as_path()));
            current.push("tiny".as_ref(), small);
            match change {
                "folder" => retained.is_dir = true,
                "resized" => retained.apparent += 1,
                "replaced" => retained.inode += 10,
                _ => {}
            }
            if change != "removed" {
                let name = if change == "renamed" {
                    "moved"
                } else {
                    "large"
                };
                current.push(name.as_ref(), retained);
            }
            let mut scans = Rescans::default();
            let (id, cancel) = scans.begin(Kind::Fill, vec![]);
            let left = (change == "renamed").then_some(1000);
            let result = scans
                .finish(
                    id,
                    Outcome::Filled(vec![(path.clone(), current)], left),
                    &mut tree,
                )
                .unwrap();
            assert!(!result.changed && scans.recount_owed, "{change}");
            assert_eq!(result.filled, Some((vec![], None)));
            assert!(cancel.load(Ordering::Acquire));
            assert!(
                scans
                    .finish(id, Outcome::Filled(vec![], None), &mut tree)
                    .is_none()
            );
            assert_eq!(tree.total_sizes(), before);
            assert_eq!(tree.unfilled_folders(), [path]);
            assert!(tree.needs_recount(&[]));
            scans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
            let (id, fresh) = fixture.next();
            assert!(scans.finish(id, fresh, &mut tree).unwrap().whole.is_some());
            assert_eq!(
                tree.total_sizes(),
                crate::scan_into_tree(&fixture.root, ScanOptions::default())
                    .0
                    .total_sizes()
            );
            scans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
            assert!(scans.is_empty(), "the recount must not restart the fill");
        }
    }

    #[test]
    fn a_failed_final_fill_batch_reports_the_error_and_can_be_retried() {
        let fixture = fixture("fill-failed-last");
        let mut tree = FileTree::new(Folder::new(&fixture.root), &fixture.root);
        let path = fixture.root.join("folder");
        let mut saved = DirEntries::new(Arc::from(path.as_path()));
        saved.unlisted.add(&EntryMeta {
            size: 8192,
            ..Default::default()
        });
        tree.add_dir_entries(saved);
        let mut rescans = Rescans::default();
        let (id, _) = rescans.begin(Kind::Fill, vec![]);
        let mut failed = DirEntries::new(Arc::from(path.as_path()));
        failed.fail("list", None, "no access");
        let finished = rescans
            .finish(
                id,
                Outcome::Filled(vec![(path.clone(), failed)], None),
                &mut tree,
            )
            .unwrap();
        assert!(finished.changed && rescans.is_empty());
        rescans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
        assert!(rescans.is_empty(), "do not keep retrying a failed fill");
        assert_eq!(tree.failed_to_read, 1);
        assert_eq!(tree.issues.total(), 1);
        assert_eq!(tree.get_total_size(), 8192);
        assert_eq!(tree.unfilled_folders(), std::slice::from_ref(&path));
        assert!(tree.fill(&path, &DirEntries::new(Arc::from(path.as_path()))));
        assert_eq!(tree.get_total_size(), 0);
    }

    /// A fill can have listed a folder before a delete and held it in a batch until after.
    /// Exercise both a continuing batch and the final batch, which removes the pass first.
    #[test]
    fn a_fill_does_not_put_back_what_was_deleted_under_it() {
        for left in [Some(1), None] {
            let fixture = fixture(if left.is_some() {
                "fill-batch"
            } else {
                "fill-last"
            });
            let mut tree = FileTree::new(Folder::new(&fixture.root), &fixture.root);
            let path = fixture.root.join("folder");
            let meta = EntryMeta {
                size: 8192,
                apparent: 5000,
                links: 1,
                ..Default::default()
            };
            let mut saved = DirEntries::new(Arc::from(path.as_path()));
            saved.push(OsStr::new("gone"), meta);
            saved.unlisted.add(&meta); // `kept` was trimmed from the saved scan.
            tree.add_dir_entries(saved);
            let mut listed = DirEntries::new(Arc::from(path.as_path()));
            for name in ["gone", "kept"] {
                listed.push(OsStr::new(name), meta);
            }
            let mut rescans = Rescans::default();
            let (id, _) = rescans.begin(Kind::Fill, Vec::new());
            let file = fixture.delete(&mut tree);
            rescans.restart_under(&fixture.rescanner, &tree, &[file]);
            let finished = rescans
                .finish(id, Outcome::Filled(vec![(path, listed)], left), &mut tree)
                .expect("the fill is under way");
            assert!(!finished.changed);
            assert!(!has(&tree, "folder/gone"));
            assert!(rescans.deleted.is_empty());
            assert!(rescans.idle_after_batch(&mut tree, left));
            rescans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
            let (fresh, outcome) = fixture.next();
            assert_ne!(fresh, id);
            assert!(rescans.finish(fresh, outcome, &mut tree).unwrap().changed);
            assert!(has(&tree, "folder/kept") && !has(&tree, "folder/gone"));
            assert_eq!(
                tree.total_sizes(),
                crate::scan_into_tree(&fixture.root, ScanOptions::default())
                    .0
                    .total_sizes()
            );
        }
    }

    /// Made again since, it is on the disk, and stays.
    #[test]
    fn a_file_deleted_and_made_again_is_kept() {
        let fixture = fixture("deleted-and-made-again");
        let mut tree = fixture.tree();
        let mut rescans = Rescans::default();
        let (id, _) = rescans.begin(Kind::CatchUp, Vec::new());
        let file = fixture.delete(&mut tree);
        rescans.restart_under(&fixture.rescanner, &tree, &[file]);
        ::std::fs::write(fixture.root.join("folder/gone"), [2; 100]).expect("made again");
        rescans.finish(id, whole(fixture.tree()), &mut tree);
        assert!(!has(&tree, "folder/gone"));
        rescans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
        let (fresh, outcome) = fixture.next();
        rescans.finish(fresh, outcome, &mut tree).unwrap();
        assert!(has(&tree, "folder/gone"));
    }

    #[test]
    fn a_recreated_file_gets_fresh_metadata_after_catch_up_or_any_fill_batch() {
        for pass in ["catch-up", "fill", "last-fill"] {
            let fixture = fixture(&format!("recreated-{pass}"));
            let path = fixture.root.join("folder");
            let name = path.join("gone");
            std::fs::write(&name, vec![2; 2 << 20]).unwrap();
            let scan = || crate::scan_into_tree(&fixture.root, ScanOptions::default()).0;
            let mut tree = scan();
            let mut rescans = Rescans::default();
            let (kind, reply) = if pass == "catch-up" {
                (Kind::CatchUp, whole(scan()))
            } else {
                tree = FileTree::new(Folder::new(&fixture.root), &fixture.root);
                tree.add_dir_entries(crate::fill::list_for_tests(&fixture.root).unwrap());
                let listing = crate::fill::list_for_tests(&path).unwrap();
                let mut saved = DirEntries::new(Arc::from(path.as_path()));
                saved.inode_space = listing.inode_space;
                for (name, meta) in listing.iter() {
                    if name == "kept" {
                        saved.unlisted.add(meta);
                    } else {
                        saved.push(name, *meta);
                    }
                }
                tree.add_dir_entries(saved);
                let left = (pass == "fill").then_some(1);
                (Kind::Fill, Outcome::Filled(vec![(path, listing)], left))
            };
            let (id, _) = rescans.begin(kind, Vec::new());
            let file = fixture.delete(&mut tree);
            rescans.restart_under(&fixture.rescanner, &tree, &[file]);
            std::fs::write(&name, vec![3; 4 << 20]).unwrap();
            let result = rescans.finish(id, reply, &mut tree).unwrap();
            if let Some((_, left)) = result.filled {
                assert!(rescans.idle_after_batch(&mut tree, left));
            }
            rescans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
            assert!(!has(&tree, "folder/gone"));
            assert!(rescans.iter().any(|(_, path)| if pass == "catch-up" {
                path.is_empty()
            } else {
                path == [OsStr::new("folder")]
            }));
            if pass == "fill" {
                rescans
                    .finish(id, Outcome::Filled(vec![], None), &mut tree)
                    .unwrap();
            }
            let (id, outcome) = fixture.next();
            rescans.finish(id, outcome, &mut tree).unwrap();
            rescans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
            assert!(rescans.is_empty());
            assert_eq!(tree.total_sizes(), scan().total_sizes());
            let mut current = [target(&tree, &["folder", "gone"])];
            assert_eq!(
                libduscape::delete::prepare(&mut current, || false),
                Ok(true)
            );
        }
    }

    #[test]
    fn a_rescan_asked_for_under_a_catch_up_follows_it() {
        let fixture = fixture("rescan-after-catch-up");
        let mut tree = fixture.tree();
        let mut rescans = Rescans::default();
        let (id, _) = rescans.begin(Kind::CatchUp, Vec::new());
        let folder = vec![OsString::from("folder")];
        for _ in 0..2 {
            assert!(!rescans.start(&fixture.rescanner, &tree, folder.clone()));
        }
        // Not seen by the catch-up, whose log ended before it was written.
        ::std::fs::write(fixture.root.join("folder/new"), [3; 9000]).expect("a new file");
        rescans.finish(id, whole(fixture.tree()), &mut tree);
        rescans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
        while rescans.iter().any(|(_, relative)| relative == folder) {
            let (id, outcome) = fixture.next();
            rescans.finish(id, outcome, &mut tree);
        }
        assert!(has(&tree, "folder/new"));
    }

    #[test]
    fn a_failed_worker_launch_does_not_cover_other_requests() {
        let mut fixture = fixture("failed-rescan-launch");
        fixture.rescanner.fail_launch = true;
        let mut tree = fixture.tree();
        let mut scans = Rescans::default();
        let (existing, cancel) = scans.begin(Kind::Walk, vec!["folder".into()]);
        assert!(!scans.start(&fixture.rescanner, &tree, vec![]));
        assert_eq!(scans.iter().next().unwrap().0, existing);
        assert!(!cancel.load(Ordering::Acquire));
        assert!(scans.launch_error().unwrap().contains("rescan"));
        scans.cancel_all();

        assert!(!scans.start_catch_up(&fixture.rescanner, &tree));
        assert!(scans.is_empty());
        let mut listing = DirEntries::new(Arc::from(fixture.root.as_path()));
        listing.unlisted.add(&EntryMeta {
            size: 4096,
            ..Default::default()
        });
        tree.add_dir_entries(listing);
        assert!(!scans.start_fill(&fixture.rescanner, &tree, Focus::default()));
        assert!(scans.is_empty());

        scans.start_snapshot_work(&fixture.rescanner, &tree);
        assert!(scans.launch_error().unwrap().contains("inventory"));
        assert!(scans.is_empty());
        scans.snapshot_pending = Some((fixture.root.clone(), vec!["example".into()]));
        scans.start_snapshot_work(&fixture.rescanner, &tree);
        assert!(scans.launch_error().unwrap().contains("snapshot scan"));
        assert!(scans.is_empty());

        tree.add_entry(EntryMeta::default(), &fixture.root.join("read.zip"));
        scans.start_archives(&fixture.rescanner, &mut tree);
        assert!(scans.archive_pass.is_none());
        assert!(scans.has_unread_archives());
        assert!(scans.launch_error().unwrap().contains("archive scan"));
    }

    #[test]
    fn a_folder_walk_prepares_its_graft_before_reporting() {
        let fixture = fixture("prepared-graft");
        let mut tree = fixture.tree();
        let mut scans = Rescans::default();
        assert!(scans.start(&fixture.rescanner, &tree, vec!["folder".into()]));
        let (id, outcome) = fixture.next();
        let Outcome::Scanned(ref incoming, ..) = outcome else {
            panic!("folder scan expected")
        };
        assert_eq!(
            incoming.get_current_folder().dir,
            libduscape::model::DirRef::NONE
        );
        assert!(scans.finish(id, outcome, &mut tree).unwrap().changed);
        assert!(tree.contains_path(&["folder".into(), "kept".into()]));
        assert!(tree.remove_path(&["folder".into()]));
        assert_eq!(tree.get_total_descendants(), 0);
        assert_eq!(tree.get_total_size(), 0);
    }

    #[test]
    fn a_snapshot_graft_never_queues_its_zip_for_a_live_read() {
        let fixture = fixture("historical-zip");
        let mut tree = fixture.tree();
        let name = libduscape::snapshots::FOLDER;
        assert!(tree.note_snapshots(&["past".into()], false));
        let container = fixture.root.join(name);
        let mut snapshot = FileTree::new(Folder::new(&container), &container);
        snapshot.add_entry(
            EntryMeta {
                size: 4096,
                ..Default::default()
            },
            &container.join("past/old.zip"),
        );
        snapshot.prepare_graft();
        let mut scans = Rescans::default();
        let (id, _) = scans.begin(Kind::Snapshots, vec![name.into()]);
        assert!(
            scans
                .finish(id, Outcome::Snapshots(Some(Box::new(snapshot))), &mut tree)
                .unwrap()
                .changed
        );
        assert!(tree.contains_path(&[name.into(), "past".into(), "old.zip".into()]));
        scans.start_archives(&fixture.rescanner, &mut tree);
        assert!(!scans.has_unread_archives());
        assert!(!scans.recount_owed);
        tree.add_entry(EntryMeta::default(), &fixture.root.join("live.zip"));
        scans.start_archives(&fixture.rescanner, &mut tree);
        assert!(scans.is_unread_archive(Path::new("live.zip")));
        scans.cancel_all();
    }

    #[test]
    fn a_failed_refinement_has_no_pending_work_and_can_be_retried() {
        let fixture = fixture("refiner-launch-error");
        let mut listing = DirEntries::new(Arc::from(fixture.root.as_path()));
        listing.push("sample".as_ref(), EntryMeta::default());
        listing.later.push(0);
        let small = || {
            let mut small = SmallFiles::default();
            small.note(&listing);
            small
        };
        let (tx, rx) = channel();
        let mut refiner = Refiner::new(
            1,
            Arc::new(AtomicBool::new(true)),
            move |generation, found, left| {
                tx.send((generation, found, left)).unwrap();
            },
        );
        refiner.fail_launch = true;
        refiner.start(small(), Focus::default());
        assert!(refiner.remaining().is_none() && refiner.cancel.is_none());
        assert!(refiner.launch_error().unwrap().contains("refinement"));
        assert!(rx.try_recv().is_err());

        refiner.fail_launch = false;
        refiner.start(small(), Focus::default());
        assert_eq!(refiner.remaining(), Some(1));
        assert!(refiner.launch_error().is_none());
        let mut tree = fixture.tree();
        loop {
            let (generation, found, left) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            refiner.apply(&mut tree, generation, found, left);
            if left.is_none() {
                break;
            }
        }
        assert!(refiner.remaining().is_none());
    }

    #[test]
    fn snapshot_inventory_error_is_visible_and_retryable() {
        let fixture = fixture("snapshot-inventory-error");
        let mut tree = fixture.tree();
        let mut scans = Rescans::default();
        let (id, _) = scans.begin(Kind::Snapshots, vec![libduscape::snapshots::FOLDER.into()]);
        let failure =
            Outcome::SnapshotInventory(Err(std::io::Error::other("test inventory failed")));
        assert!(!scans.finish(id, failure, &mut tree).unwrap().changed);
        assert!(tree.snapshots.is_none() && !scans.snapshot_checked);
        assert!(
            scans
                .snapshot_error()
                .unwrap()
                .contains("test inventory failed")
        );
        scans.start_snapshot_work(&fixture.rescanner, &tree);
        assert!(scans.is_empty(), "retry is delayed");
        scans.snapshot_error.as_mut().unwrap().0 = Instant::now();
        scans.start_snapshot_work(&fixture.rescanner, &tree);
        let (id, outcome) = fixture.next();
        assert!(matches!(outcome, Outcome::SnapshotInventory(Ok(None))));
        scans.finish(id, outcome, &mut tree).unwrap();
        assert!(scans.snapshot_checked && scans.snapshot_error().is_none());
        assert_eq!(tree.snapshots.unwrap().count, 0);
    }

    #[test]
    fn snapshot_read_failure_retains_its_request_for_retry() {
        let mut fixture = fixture("snapshot-read-retry");
        let mut tree = fixture.tree();
        assert!(tree.note_snapshots(&["past".into()], false));
        let folder = vec![libduscape::snapshots::FOLDER.into()];
        let mut scans = Rescans::default();
        let (id, _) = scans.begin(Kind::Snapshots, folder.clone());
        let inventory = (fixture.root.clone(), vec!["past".into()]);
        let outcome = Outcome::SnapshotReadFailed(
            inventory.clone(),
            std::io::Error::other("test volume failure"),
        );
        assert!(!scans.finish(id, outcome, &mut tree).unwrap().changed);
        assert!(
            scans
                .snapshot_error()
                .unwrap()
                .contains("test volume failure")
        );
        assert_eq!(scans.snapshot_pending.as_ref(), Some(&inventory));
        assert!(!tree.snapshots.unwrap().read);
        scans.start_snapshot_work(&fixture.rescanner, &tree);
        assert!(scans.is_empty(), "a failed read is not retried immediately");
        scans.snapshot_error.as_mut().unwrap().0 = Instant::now();
        fixture.rescanner.fail_launch = true;
        scans.start_snapshot_work(&fixture.rescanner, &tree);
        assert_eq!(scans.snapshot_pending.as_ref(), Some(&inventory));
        assert!(scans.launch_error().unwrap().contains("snapshot scan"));
        // Deliver a successful retry without mounting anything on the host.
        scans.snapshot_pending = None;
        let (id, _) = scans.begin(Kind::Snapshots, folder);
        let container = fixture.root.join(libduscape::snapshots::FOLDER);
        let read = FileTree::new(Folder::new(&container), container);
        assert!(
            scans
                .finish(id, Outcome::Snapshots(Some(Box::new(read))), &mut tree)
                .unwrap()
                .changed
        );
        assert!(scans.snapshot_error().is_none());
        assert!(tree.snapshots.unwrap().read);
    }

    #[test]
    fn idle_followups_survive_failed_launches() {
        for work in ["recount", "refresh", "fill"] {
            let mut fixture = fixture_with_options(
                &format!("idle-retry-{work}"),
                ScanOptions {
                    max_depth: Some(4),
                    ..ScanOptions::default()
                },
            );
            let mut tree = fixture.tree();
            let mut scans = Rescans::default();
            let folder = vec!["folder".into()];
            match work {
                "recount" => scans.recount_owed = true,
                "refresh" => scans.after_catch_up.push(folder.clone()),
                _ => {
                    scans.fill_owed = true;
                    let mut listing = DirEntries::new(Arc::from(fixture.root.join("folder")));
                    listing.unlisted.add(&EntryMeta {
                        size: 4096,
                        ..Default::default()
                    });
                    tree.add_dir_entries(listing);
                }
            }
            fixture.rescanner.fail_launch = true;
            scans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
            assert!(scans.is_empty(), "{work}");
            assert!(scans.launch_error().is_some(), "{work}");
            assert_eq!(scans.recount_owed, work == "recount");
            assert_eq!(scans.fill_owed, work == "fill");
            assert_eq!(!scans.after_catch_up.is_empty(), work == "refresh");

            fixture.rescanner.fail_launch = false;
            scans.start_idle(&fixture.rescanner, &mut tree, Focus::default());
            let (id, outcome) = fixture.next();
            assert_eq!(scans.iter().next().unwrap().0, id);
            assert!(scans.launch_error().is_none(), "{work}");
            assert!(!scans.recount_owed && !scans.fill_owed && scans.after_catch_up.is_empty());
            if work == "fill" {
                assert!(matches!(outcome, Outcome::Filled(..)));
            } else {
                assert!(matches!(outcome, Outcome::Scanned(..)));
                assert_eq!(
                    scans.iter().next().unwrap().1,
                    if work == "refresh" { &folder } else { &[][..] }
                );
            }
            scans.cancel_all();
        }
    }

    #[test]
    fn snapshot_inventory_is_once_per_tree_and_rejects_old_ids() {
        let fixture = fixture("snapshot-inventory-generation");
        let mut tree = fixture.tree();
        let mut scans = Rescans::default();
        let (old, _) = scans.begin(Kind::Snapshots, vec![libduscape::snapshots::FOLDER.into()]);
        scans.cancel_all();
        let stale =
            Outcome::SnapshotInventory(Ok(Some((fixture.root.clone(), vec!["old".into()]))));
        assert!(scans.finish(old, stale, &mut tree).is_none());
        assert!(tree.snapshots.is_none());
        scans.start_snapshot_work(&fixture.rescanner, &tree);
        let (id, outcome) = fixture.next();
        assert!(matches!(outcome, Outcome::SnapshotInventory(Ok(None))));
        scans.finish(id, outcome, &mut tree).unwrap();
        scans.start_snapshot_work(&fixture.rescanner, &tree);
        assert!(scans.is_empty());
        assert!(tree.snapshots.is_some());
        let (id, _) = scans.begin(Kind::Walk, Vec::new());
        let finished = scans.finish(id, whole(fixture.tree()), &mut tree).unwrap();
        assert!(finished.changed && finished.whole.is_some() && finished.old.is_none());
        assert!(!scans.snapshot_checked);
    }

    #[test]
    fn a_cancelled_walk_or_fill_cannot_change_the_live_tree() {
        let fixture = fixture("stale-walk-and-fill");
        let mut tree = fixture.tree();
        let original = tree.total_sizes();
        let mut rescans = Rescans::default();
        let (walk, _) = rescans.begin(Kind::Walk, Vec::new());
        let (fill, _) = rescans.begin(Kind::Fill, Vec::new());
        rescans.cancel_all();
        let (current, _) = rescans.begin(Kind::Walk, Vec::new());
        let empty = FileTree::new(Folder::new(&fixture.root), &fixture.root);
        assert!(rescans.finish(walk, whole(empty), &mut tree).is_none());
        assert!(
            rescans
                .finish(fill, Outcome::Filled(vec![], None), &mut tree)
                .is_none()
        );
        assert_eq!(rescans.iter().next().unwrap().0, current);
        assert_eq!(tree.total_sizes(), original);
    }

    #[test]
    fn a_whole_tree_landing_ends_the_fill_of_the_one_before() {
        let fixture = fixture("fill-of-the-old-tree");
        let mut tree = fixture.tree();
        let mut rescans = Rescans::default();
        let (_, fill) = rescans.begin(Kind::Fill, Vec::new());
        let (id, _) = rescans.begin(Kind::Walk, Vec::new());
        rescans.finish(id, whole(fixture.tree()), &mut tree);
        assert!(fill.load(Ordering::Acquire) && rescans.is_empty());
    }

    /// A rescan of the root that has read the folder already does not stand in for the one a
    /// partial delete wants.
    #[test]
    fn a_folder_deleted_in_part_is_read_again_whatever_is_under_way() {
        let fixture = fixture("deleted-in-part");
        let mut tree = fixture.tree();
        let mut rescans = Rescans::default();
        let (stale, stopped) = rescans.begin(Kind::Walk, Vec::new());
        let folder = target(&tree, &["folder"]);
        ::std::fs::remove_file(fixture.root.join("folder/gone")).expect("there");
        rescans.rescan_partly_deleted(&fixture.rescanner, &tree, &[folder]);
        assert!(stopped.load(Ordering::Acquire));
        assert!(
            rescans
                .finish(stale, whole(fixture.tree()), &mut tree)
                .is_none()
        );
        let (id, outcome) = fixture.next();
        rescans.finish(id, outcome, &mut tree);
        assert!(has(&tree, "folder/kept") && !has(&tree, "folder/gone"));
    }
}
