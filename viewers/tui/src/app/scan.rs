//! Initial scan, rescans and background refinement for the terminal viewer.

use std::cmp::Reverse;
use std::ffi::{OsStr, OsString};
use std::mem::{self, ManuallyDrop};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use duscape_scan::Focus as ScanFocus;
use duscape_scan::refine::{Found, SmallFiles};
use duscape_scan::rescan::{Outcome, Refiner, Rescanner};
use libduscape::model::drop_later;
use libduscape::tiles::FileType;
use libduscape::{DirSummary, FileToDelete, FileTree};
use ratatui::backend::Backend;

use super::{App, Preview, UiMode};
use crate::ui::side_panel;

impl<B: Backend> App<B> {
    /// Allow rescans, which `rescanner` runs.
    pub fn enable_rescans(&mut self, rescanner: Rescanner) {
        self.rescanner = Some(rescanner);
    }

    /// Scan the selected folder again — or the folder shown, when what is selected is a file or
    /// nothing — and put what is on disk now in place of what the tree says.
    pub fn rescan_selected(&mut self) {
        let mut relative = self.file_tree.current_folder_names.clone();
        if let Some(entry) = self.selected_entry()
            && entry.file_type == FileType::Folder
        {
            relative.push(entry.name);
        }
        self.start_rescan(relative);
    }

    /// Scan everything again.
    pub fn rescan_all(&mut self) {
        self.start_rescan(Vec::new());
    }

    /// Start rescanning the folder at `relative`, from the scan root. Not while the first scan
    /// runs, which is reading all of it anyway; and not when a rescan under way already covers
    /// it. One that it covers is stopped, as this one brings that folder back as well.
    fn start_rescan(&mut self, relative: Vec<OsString>) {
        if !self.loaded {
            return;
        }
        let Some(rescanner) = &self.rescanner else {
            return;
        };
        if self.rescans.start(rescanner, &self.file_tree, relative) {
            self.describe_rescans();
            self.render();
        }
    }

    /// Start again every rescan whose folder holds one of `files`: one that listed a file before
    /// it was deleted would otherwise put it back, counted as present and as freed both.
    pub(super) fn restart_rescans_under(&mut self, files: &[FileToDelete]) {
        let Some(rescanner) = &self.rescanner else {
            return;
        };
        let restarted = self
            .rescans
            .restart_under(rescanner, &self.file_tree, files);
        // Deleting a partial archive clears its notice even when no rescan was running.
        self.describe_rescans();
        if restarted {
            self.render();
        }
    }

    /// Read again the folders a delete removed only part of.
    pub(super) fn rescan_partly_deleted(&mut self, files: &[FileToDelete]) {
        let Some(rescanner) = self.rescanner.as_ref().filter(|_| !files.is_empty()) else {
            return;
        };
        self.rescans
            .rescan_partly_deleted(rescanner, &self.file_tree, files);
        self.describe_rescans();
    }

    /// Say in the status line what is being rescanned.
    fn describe_rescans(&mut self) {
        self.ui_effects.rescanning = self.rescans.describe(&self.file_tree.path_in_filesystem);
        self.ui_effects.archive_notice = self.rescans.archive_notice();
    }

    /// Allow the second pass, which `refiner` runs.
    pub fn enable_refining(&mut self, refiner: Refiner) {
        self.refiner = Some(refiner);
    }

    /// Start the second pass over the whole tree's small files, stopping any already under way:
    /// a new whole tree has just replaced the one it was refining.
    pub fn start_refining(&mut self, small: SmallFiles) {
        if let Some(cancel) = self.refine_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.refine_generation += 1;
        self.refine_skip.clear();
        self.refining = None;
        let Some(refiner) = &self.refiner else {
            return;
        };
        if small.is_empty() {
            return;
        }
        self.refining = Some(small.len());
        let cancel = Arc::new(AtomicBool::new(false));
        refiner.spawn(
            self.refine_generation,
            small,
            self.scan_focus.clone(),
            Arc::clone(&cancel),
        );
        self.refine_cancel = Some(cancel);
    }

    /// Findings of the second pass: fold them in and redraw, keeping the entry in hand.
    pub fn refined(&mut self, generation: u64, mut found: Vec<Found>, left: Option<usize>) {
        if generation != self.refine_generation {
            return;
        }
        self.refining = left;
        if left.is_none() {
            self.refine_cancel = None;
        }
        found.retain(|found| {
            !self
                .refine_skip
                .iter()
                .any(|skipped| found.dir.starts_with(skipped))
        });
        let here = self.file_tree.get_current_path();
        let on_screen = found.iter().any(|found| found.dir.starts_with(&here));
        // Findings elsewhere change only totals above the folder shown, which the title draws.
        if self.file_tree.apply_found(&found) > 0 && on_screen {
            self.update_board();
        }
        self.render();
    }

    /// A rescan has finished: put what it found in the tree. One stopped in the meantime is
    /// dropped.
    pub fn rescan_done(&mut self, id: u64, outcome: Outcome) {
        let navigated_to = self.file_tree.current_folder_names.clone();
        let Some(finished) = self.rescans.finish(id, outcome, &mut self.file_tree) else {
            return;
        };
        if let Some(old) = finished.old {
            drop_later(old);
        }
        self.describe_rescans();
        // A fill's batch changes no size and moves nothing: only the folder shown, if it was
        // among those filled, is laid out again, and the file in hand is left as it is.
        if let Some((filled, left)) = finished.filled {
            let here = self.file_tree.get_current_path();
            // The last batch is the fill's end, and the snapshots' folder may come next.
            let idle = left.is_none() && self.start_idle();
            if filled.contains(&here) || idle {
                self.update_board();
            }
            self.render();
            return;
        }
        if let Some((duration, small)) = finished.whole {
            self.scan_duration = Some(duration);
            self.start_refining(small);
        }
        if let Some(folder) = finished.refined_folder {
            self.refine_skip.push(folder);
        }
        // The tree is current now: what the saved scan trimmed is put back behind it, or the
        // volume's snapshots read, if nothing else is under way.
        if self.start_idle() || finished.changed {
            self.follow_tree(&navigated_to);
            // Out of a folder that is no longer there, to the nearest one that is.
            while !self.file_tree.current_folder_exists() && self.file_tree.leave_folder() {
                self.board.pop_previous_zoom_level();
                self.forget_view();
            }
            self.reconcile_selection();
            self.update_board();
        }
        self.render();
    }

    /// Another tree is in the place of the one shown at the folder `was`. One that does not hold
    /// it puts the user back at the root; what was chosen there, and the way back up from it,
    /// belong to the old place.
    fn follow_tree(&mut self, was: &[OsString]) {
        if self.file_tree.current_folder_names != was {
            self.board.previous_zoom_levels.clear();
            self.forget_view();
        }
    }

    /// Keep the rows that survived the scan, including any marks a reversing Shift
    /// range can restore. The folder already indexes its entries by name.
    fn reconcile_selection(&mut self) {
        if matches!(self.ui_mode, UiMode::PreparingDelete(_)) {
            self.reset_ui_mode();
        }
        let folder = self.file_tree.get_current_folder();
        let present = |name: &OsString| folder.contents.contains_key(name.as_os_str());
        if self.list_cursor.as_ref().is_some_and(|name| !present(name)) {
            self.list_cursor = None;
            self.cursor_chosen = false;
            self.mark_range = None;
        }
        self.marked.retain(|path| folder.path(path).is_some());
        if let Some((anchor, base)) = &mut self.mark_range {
            if present(anchor) {
                base.retain(|path| folder.path(path).is_some());
            } else {
                self.mark_range = None;
            }
        }

        // The file in hand may have changed or vanished. A folder or an empty list
        // will issue no new preview request to invalidate the previous reply.
        self.preview_key = None;
        self.preview_generation += 1;
        self.preview = Preview::None;
    }

    /// The folder shown is another one now, and what was in hand and marked is kept by name: left
    /// behind, it would land on whatever has the same names here.
    fn forget_view(&mut self) {
        self.board.reset_zoom_index();
        self.board.reset_selected_index();
        self.list_cursor = None;
        self.cursor_chosen = false;
        self.clear_marks();
    }

    /// The folder shown, as the scan and the second pass follow it.
    #[must_use]
    pub fn scan_focus(&self) -> ScanFocus {
        self.scan_focus.clone()
    }

    pub fn start_ui(&mut self) {
        self.loaded = true;
        match &mut self.ui_mode {
            // A question or an error on screen stays until it is answered: the scan ending
            // under it is no answer.
            UiMode::Exiting { app_loaded } => *app_loaded = true,
            UiMode::ErrorMessage(_) => {}
            mode => *mode = UiMode::Normal,
        }
        // The volume's snapshots, named before the first frame with the tree.
        self.start_idle();
        self.render_and_update_board();
        // A tree read from the saved scan as it was is brought up to date behind itself.
        if self.file_tree.from_saved_scan {
            self.start_catch_up();
        }
    }

    /// The saved scan the tree came from, brought up to date by the volume's change log on a
    /// thread of its own; its tree replaces this one when it lands (`rescan_done`).
    fn start_catch_up(&mut self) {
        let Some(rescanner) = &self.rescanner else {
            return;
        };
        if self.rescans.start_catch_up(rescanner, &self.file_tree) {
            self.describe_rescans();
        }
    }

    /// Tell the archive pass which unread archives are on screen, the biggest tile first: one of
    /// at least 18×9 cells — room inside for two of the least (8×3) tiles each way, under the
    /// nesting's label rows and within its margin — then a row of the list on screen. Only those
    /// are read; the rest wait for a folder, a zoom or the list to show them.
    pub(super) fn want_visible_archives(&self) {
        if !self.rescans.has_unread_archives() {
            return;
        }
        let here: PathBuf = self.file_tree.current_folder_names.iter().collect();
        let is_archive =
            |name: &OsStr| libduscape::archive::is_archive_name(name.as_encoded_bytes());
        let mut wanted: Vec<(u32, PathBuf)> = self
            .board
            .tiles
            .iter()
            .filter(|tile| {
                tile.file_type == FileType::File
                    && tile.width >= 18
                    && tile.height >= 9
                    && is_archive(&tile.name)
            })
            .map(|tile| {
                (
                    u32::from(tile.width) * u32::from(tile.height),
                    here.join(&tile.name),
                )
            })
            .collect();
        if let Some(panel) = self.display.areas().side_panel {
            let listing = self.board.listing();
            let shown =
                side_panel::shown_entries(listing.len(), self.highlighted_listing_index(), panel);
            for entry in &listing[shown] {
                if entry.file_type == FileType::File && is_archive(&entry.name) {
                    wanted.push((0, here.join(&entry.name)));
                }
            }
        }
        wanted.sort_by_key(|(area, _)| Reverse(*area));
        self.rescans
            .want_archives(wanted.into_iter().map(|(_, path)| path));
    }

    /// What is owed once nothing else reads the disk ([`duscape_scan::rescan::Rescans::start_idle`]): the fill of
    /// what a saved scan trimmed, the folder in view first, or the volume's local snapshots.
    /// Returns whether the tree changed, for the caller to lay out again.
    fn start_idle(&mut self) -> bool {
        let Some(rescanner) = &self.rescanner else {
            return false;
        };
        let changed =
            self.rescans
                .start_idle(rescanner, &mut self.file_tree, self.scan_focus.clone());
        self.describe_rescans();
        changed
    }

    /// Add the outlines of several scanned directories to the live view.
    pub fn add_scanned_summaries(&mut self, summaries: Vec<DirSummary>) {
        let mut failed = 0;
        let mut last_path = None;
        for summary in summaries {
            failed += summary.dirs.failed;
            last_path = Some(Arc::clone(&summary.dirs.path));
            self.file_tree.add_summary(summary);
        }
        self.file_tree.failed_to_read += failed;
        if let Some(path) = last_path {
            self.ui_effects.last_read_path = Some(path.to_path_buf());
        }
    }

    /// Replace the live view's outline with the finished tree, keeping the user where they are.
    pub fn finish_scan(&mut self, mut tree: FileTree) {
        tree.adopt_navigation_from(&self.file_tree);
        let was = self.file_tree.current_folder_names.clone();
        let outline = mem::replace(&mut self.file_tree, ManuallyDrop::new(tree));
        drop_later(ManuallyDrop::into_inner(outline));
        self.follow_tree(&was);
        self.reconcile_selection();
        self.scan_duration = Some(self.scan_start.elapsed());
    }
}
