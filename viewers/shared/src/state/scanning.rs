//! What reads the disk behind the window: the first scan's outline batches and finished tree,
//! the idle passes, rescans and their results, and the previewer's requests and answers.

use ::std::ffi::OsString;
use ::std::mem::ManuallyDrop;
use duscape_scan::refine::{Found, SmallFiles};
use duscape_scan::rescan::Outcome;
use libduscape::preview::Target;
use libduscape::tiles::FileType;
use libduscape::{DirSummary, FileTree};

use super::*;

/// Compare the same row names on either side of a graft. A virtual member
/// and an ordinary file can have the very same components and file type.
#[derive(PartialEq, Eq)]
struct Origin {
    entry: libduscape::model::EntryIdentity,
    archive: Option<usize>,
}

fn origin(tree: &FileTree, path: &[OsString]) -> Option<Origin> {
    let (name, parents) = path.split_last()?;
    let parent = tree.get_current_folder().folder_at(parents)?;
    let (_, entry) = parent.scanned_entry(name)?;
    let archive = if tree.current_folder_names.is_empty() {
        tree.archive_depth(parents)
    } else {
        tree.archive_depth(&[tree.current_folder_names.as_slice(), parents].concat())
    };
    Some(Origin { entry, archive })
}

struct Selection {
    marks: Vec<Option<Origin>>,
    anchor: Option<Origin>,
    cursor: Option<Origin>,
}

impl Selection {
    fn capture(viewer: &Viewer) -> Self {
        let source = |path: &Vec<OsString>| origin(&viewer.tree, path);
        Self {
            marks: viewer.marked.iter().map(source).collect(),
            anchor: viewer.anchor.as_ref().and_then(source),
            cursor: viewer.cursor.as_ref().and_then(source),
        }
    }

    /// Whether the cursor's path survived but now denotes a different entry.
    /// In this case wait for a fresh selection, even if it is row zero.
    fn reconcile(self, viewer: &mut Viewer) -> bool {
        let tree = &viewer.tree;
        let mut marks = self.marks.into_iter();
        viewer.marked.retain(|path| {
            let before = marks.next().flatten();
            before.is_some() && before == origin(tree, path)
        });
        let now = |path: &Vec<OsString>| origin(tree, path);
        let cursor = viewer.cursor.as_ref().and_then(now);
        let replaced = cursor.is_some() && cursor != self.cursor;
        if replaced {
            viewer.chosen = false;
            viewer.selected = None;
            viewer.cursor = None;
        }
        if replaced || self.anchor != viewer.anchor.as_ref().and_then(now) {
            viewer.anchor = None;
            viewer.mark_run = None;
        }
        // sync_board filters any remaining Shift base against these marks.
        replaced
    }
}

impl Viewer {
    /// Folder outlines from the running scan: the live view.
    pub fn add_summaries(&mut self, summaries: Vec<DirSummary>) {
        self.absorb_summaries(summaries);
        self.catch_up();
    }

    /// A batch of the outline into the tree, and nothing else: what is shown is not touched
    /// until [`Viewer::catch_up`]. A window that gets dozens of batches a second lays the view
    /// out once per frame rather than once per batch — laid out per batch, the window's
    /// thread is fully taken up by the scan and answers nothing until it ends.
    pub fn absorb_summaries(&mut self, summaries: Vec<DirSummary>) {
        for summary in summaries {
            self.entries_scanned += summary.entries;
            self.tree.failed_to_read += summary.dirs.failed;
            self.last_read = Some(summary.dirs.path.to_path_buf());
            self.tree.add_summary(summary);
        }
    }

    /// Lay the view out for what the outline holds by now.
    pub fn catch_up(&mut self) {
        self.refresh_steady();
    }

    /// The finished tree takes the outline's place, keeping the user where they are.
    pub fn finish_scan(&mut self, tree: FileTree) {
        self.finish_scan_with(tree, SmallFiles::default());
    }

    /// Display the tree before running its deferred shared-extent probes.
    pub fn finish_scan_with(&mut self, mut tree: FileTree, small: SmallFiles) {
        tree.adopt_navigation_from(&self.tree);
        self.entries_scanned = tree.get_total_descendants();
        let was = self.tree.current_folder_names.clone();
        let outline = ::std::mem::replace(&mut self.tree, ManuallyDrop::new(tree));
        drop_later(ManuallyDrop::into_inner(outline));
        self.scanning = false;
        self.scan_took = Some(self.scan_started.elapsed());
        self.last_read = None;
        self.follow_tree(&was);
        self.invalidate_preview();
        self.refresh_steady();
        if self.selected.is_none() {
            self.select_first();
        }
        if let Some(refiner) = &mut self.refiner {
            refiner.start(small, self.scan_focus.clone());
        }
        // A tree read from the saved scan as it was is brought up to date behind itself.
        if self.tree.from_saved_scan
            && let Some(rescanner) = &self.rescanner
        {
            self.rescans.start_catch_up(rescanner, &self.tree);
        }
        self.start_idle();
    }

    /// What is owed once nothing else reads the disk (`Rescans::start_idle`): the fill of what
    /// a saved scan trimmed, the folder in view first, or the volume's local snapshots — whose
    /// folder, when it is added, is laid out at once.
    pub(super) fn start_idle(&mut self) {
        let Some(rescanner) = &self.rescanner else {
            return;
        };
        if self
            .rescans
            .start_idle(rescanner, &mut self.tree, self.scan_focus.clone())
        {
            self.refresh_steady();
        }
        // The archive pass may have just started: what is on screen is what it reads first.
        self.want_visible_archives();
    }

    /// Like the terminal, update the current layout only for findings in this subtree.
    pub fn refined(&mut self, generation: u64, found: Vec<Found>, left: Option<usize>) {
        if let Some(refiner) = &mut self.refiner
            && refiner.apply(&mut self.tree, generation, found, left)
        {
            self.refresh_steady();
        }
    }

    // ---------------------------------------------------------------- rescans

    pub fn can_rescan(&self) -> bool {
        !self.scanning && self.rescanner.is_some()
    }

    /// Scan the selected folder again — or the folder shown, when a file or nothing is in hand.
    /// Rescan the folder in hand — the row's, nested or not — or the folder holding the file
    /// in hand: the folder shown for a top-level file, a nested file's own.
    pub fn rescan_selected(&mut self) {
        let mut relative = self.tree.current_folder_names.clone();
        if let Some(row) = self.cursor_entry() {
            let keep = if row.entry.file_type == FileType::Folder {
                row.path.len()
            } else {
                row.path.len() - 1
            };
            relative.extend(row.path[..keep].iter().cloned());
        } else if let Some(entry) = self.selected_entry()
            && entry.file_type == FileType::Folder
        {
            relative.push(entry.name.clone());
        }
        self.start_rescan(relative);
    }

    pub fn rescan_all(&mut self) {
        self.start_rescan(Vec::new());
    }

    /// Rescan the folder at `relative`. Not while the first scan runs (it is reading all of it
    /// anyway), nor when a rescan under way covers it; one that this covers is stopped, as this
    /// brings its folder back too — [`Rescans`] keeps those rules for every viewer.
    pub(super) fn start_rescan(&mut self, relative: Vec<OsString>) {
        if self.scanning {
            return;
        }
        if let Some(rescanner) = &self.rescanner {
            self.rescans.start(rescanner, &self.tree, relative);
        }
    }

    /// What is being rescanned, for a status line; `None` when nothing is.
    pub fn rescanning(&self) -> Option<String> {
        self.rescans.describe(&self.tree.path_in_filesystem)
    }

    /// Stop every rescan, as the window moves on to another folder.
    pub fn cancel_rescans(&mut self) {
        self.rescans.cancel_all();
    }

    /// A rescan has finished: put what it found in the tree. One stopped meanwhile is dropped.
    pub fn rescan_done(&mut self, id: u64, outcome: Outcome) {
        let not_walked = matches!(outcome, Outcome::NotWalked);
        let navigated_to = self.tree.current_folder_names.clone();
        let selection = matches!(outcome, Outcome::Scanned(..) | Outcome::Snapshots(_))
            .then(|| Selection::capture(self));
        let Some(finished) = self.rescans.finish(id, outcome, &mut self.tree) else {
            return;
        };
        if not_walked {
            self.say("That folder is not scanned (another filesystem, or past the depth limit)");
        }
        // The folder replaced is freed off the window's thread; a window lives long enough for
        // leaking it every rescan to add up.
        if let Some(old) = finished.old {
            drop_later(old);
        }
        if let Some((duration, small)) = finished.whole {
            self.scan_took = Some(duration);
            self.entries_scanned = self.tree.get_total_descendants();
            if let Some(refiner) = &mut self.refiner {
                refiner.start(small, self.scan_focus.clone());
            }
        } else if let Some(folder) = finished.refined_folder
            && let Some(refiner) = &mut self.refiner
        {
            refiner.skip(folder);
        }
        // Filling a descendant can change nested tiles and expanded list rows.
        if let Some((filled, left)) = finished.filled {
            let here = self.tree.get_current_path();
            if filled.iter().any(|folder| folder.starts_with(&here)) {
                self.refresh_steady();
            }
            // A fill can take minutes. Hand new ZIPs to the reader as they appear.
            if left.is_none() || !self.tree.archives().is_empty() {
                self.start_idle();
            }
            return;
        }
        if finished.changed {
            if let Some(deletion) = &mut self.deleting {
                if deletion.preparing {
                    deletion.cancel();
                } else {
                    deletion.refreshed.insert(finished.relative);
                }
            }
            self.follow_tree(&navigated_to);
            self.leave_vanished_folders();
            let replaced = selection.is_some_and(|before| before.reconcile(self));
            self.invalidate_preview();
            self.refresh_steady();
            if self.selected.is_none() && !replaced {
                self.select_first();
            }
        }
        // The tree is current now: what the saved scan trimmed is put back behind it, or the
        // volume's snapshots read, if nothing else is under way.
        self.start_idle();
    }

    // ---------------------------------------------------------------- preview

    /// A scan can change a file in place or leave a folder in hand. In the latter case
    /// there will be no new request to clear the old preview and reject its late reply.
    fn invalidate_preview(&mut self) {
        self.preview_for = None;
        self.preview_generation += 1;
        self.preview = Preview::None;
    }

    /// A new preview request, when the file in hand is not the one last asked about. A folder, or
    /// nothing, clears the preview.
    pub fn wanted_preview(&mut self) -> Option<(u64, Target)> {
        self.wanted_preview_sized(None)
    }

    /// [`Viewer::wanted_preview`] for a viewer that prepares the picture at the size it will be
    /// drawn: `pixels` is part of what was asked, so a resize asks again for the same file.
    pub fn wanted_preview_sized(&mut self, pixels: Option<(u32, u32)>) -> Option<(u64, Target)> {
        let target = self
            .shown()
            .filter(|(_, entry)| entry.file_type == FileType::File)
            .map(|(path, _)| (Target::in_tree(&self.tree, path), pixels));
        if target == self.preview_for {
            return None;
        }
        self.preview_for = target.clone();
        self.preview_generation += 1;
        match target {
            Some((path, _)) => {
                self.preview = Preview::Loading;
                Some((self.preview_generation, path))
            }
            None => {
                self.preview = Preview::None;
                None
            }
        }
    }

    /// A preview has been read. Kept only if it answers the latest request.
    pub fn preview_ready(&mut self, generation: u64, preview: Preview) -> bool {
        let current = self.preview_for.is_some() && generation == self.preview_generation;
        if current {
            self.preview = preview;
        }
        current
    }
}
