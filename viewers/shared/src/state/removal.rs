//! A delete: what is targeted, the prompt's words, the thread that removes, what its ending
//! changes, and a Trash's `removed`.

use crate::deleting::{Deletion, Ended, Failure, Prepared};
use ::std::collections::HashSet;
use ::std::ffi::OsString;
use ::std::path::PathBuf;
use libduscape::delete::Tally;
use libduscape::{DisplayCount, DisplaySize, FileToDelete};

use super::*;

impl Viewer {
    /// The rows acted on, each as its path from the listed folder: every mark — less those
    /// inside another marked folder, which goes with it — or else the row in hand.
    pub fn target_rows(&self) -> Vec<Vec<OsString>> {
        if self.marked.is_empty() {
            return match (&self.cursor, &self.selected) {
                (Some(cursor), _) => vec![cursor.clone()],
                (None, Some(name)) => vec![vec![name.clone()]],
                (None, None) => Vec::new(),
            };
        }
        self.marked.outermost().cloned().collect()
    }

    pub fn target_paths(&self) -> Vec<PathBuf> {
        self.target_rows()
            .iter()
            .map(|path| self.row_path(path))
            .collect()
    }

    /// What a delete would act on. Nothing while the first scan runs: the tree on screen is an
    /// outline, and the finished tree that replaces it would still hold what was deleted.
    pub fn targets(&self) -> Vec<FileToDelete> {
        let mut files = self.unconfirmed_targets();
        for file in &mut files {
            file.capture_identity();
        }
        files
    }

    fn unconfirmed_targets(&self) -> Vec<FileToDelete> {
        if self.scanning {
            return Vec::new();
        }
        // The tree already indexes every row. Borrow marks in their original order
        // so a large selection needs only the one copy for the worker.
        let target = |path: &Vec<OsString>| FileToDelete::unconfirmed(&self.tree, path);
        if self.marked.is_empty() {
            self.target_rows().iter().filter_map(target).collect()
        } else {
            self.marked.outermost().filter_map(target).collect()
        }
    }

    /// The question to ask before deleting `files` for good.
    #[must_use]
    pub fn delete_prompt(files: &[FileToDelete]) -> String {
        let summary = crate::deleting::estimate(files);
        match files {
            [one] => format!(
                "Permanently delete {}?\n\n{summary}",
                libduscape::format::shown_path(&one.full_path()),
            ),
            many => {
                const SHOWN: usize = 10;
                let mut names: Vec<String> = many
                    .iter()
                    .take(SHOWN)
                    .map(|file| format!("  {}", crate::deleting::relative_name(file)))
                    .collect();
                if many.len() > SHOWN {
                    names.push(format!(
                        "  and {} more",
                        DisplayCount((many.len() - SHOWN) as u64)
                    ));
                }
                format!(
                    "Delete these {} entries?\n\n{summary}\nThis is permanent.\n\n{}",
                    DisplayCount(many.len() as u64),
                    names.join("\n"),
                )
            }
        }
    }

    /// Snapshot the selection now, before any filesystem work. The window remains
    /// responsive to cancellation and holds the selection still until the reply.
    pub fn prepare_delete(
        &mut self,
        done: impl FnOnce(Prepared) + Send + 'static,
    ) -> Result<bool, String> {
        if self.scanning {
            self.say("Deleting waits until the scan has finished");
            return Ok(false);
        }
        if self.deleting.is_some() {
            return Ok(false);
        }
        let files = self.unconfirmed_targets();
        if files.is_empty() {
            return Ok(false);
        }
        self.deletions += 1;
        self.deleting = Some(
            Deletion::prepare(self.deletions, self.scan_id, files, done)
                .map_err(|error| format!("Could not start checking the selection: {error}"))?,
        );
        Ok(true)
    }

    /// Only a current, uncancelled request can open the confirmation dialog.
    pub fn prepared(&mut self, reply: Prepared) -> Option<Result<Vec<FileToDelete>, String>> {
        let pending = self.deleting.as_ref()?;
        if reply.scan_id != self.scan_id || !pending.preparing || pending.id != reply.id {
            return None;
        }
        let pending = self.deleting.take()?;
        (!pending.cancelling()).then_some(reply.result)
    }

    /// Start removing `files` — for good when `freed`, else by `remove` to a Trash — on a thread
    /// of its own, going on past any that fail; `done` is called there with the delete's id and
    /// how each went, for the viewer to post back to its own thread and hand to
    /// [`Viewer::delete_done`]. The worker checks the batch before touching any entry.
    pub fn start_delete(
        &mut self,
        files: Vec<FileToDelete>,
        freed: bool,
        remove: impl Fn(&FileToDelete, &Tally) -> Result<(), String> + Send + 'static,
        done: impl FnOnce(u64, Vec<Ended>) + Send + 'static,
    ) -> Result<(), String> {
        if self.deleting.is_some() {
            return Err("A delete is under way already".to_string());
        }
        self.deletions += 1;
        let deletion = Deletion::spawn(self.deletions, files, freed, remove, done)
            .map_err(|error| format!("Could not start deleting: {error}"))?;
        self.deleting = Some(deletion);
        Ok(())
    }

    /// The delete under way, for a window to draw once it is [`Deletion::shown`] and to cancel.
    /// While there is one the window takes no other input: the tree still holds what is going.
    #[must_use]
    pub fn deleting(&self) -> Option<&Deletion> {
        self.deleting.as_ref()
    }

    /// The delete numbered `id` has ended, each of its entries as `ended` says: what left the
    /// disk comes off the tree, a folder that went only in part is rescanned (the tree's copy is
    /// no longer what is on disk), and the status bar says what was freed. Returns what to tell
    /// the user if anything failed — not what Cancel stopped. A report from another delete than
    /// the one under way is dropped.
    pub fn delete_done(&mut self, id: u64, ended: &[Ended]) -> Option<Failure> {
        if self
            .deleting
            .as_ref()
            .is_none_or(|deletion| deletion.preparing || deletion.id != id)
        {
            return None;
        }
        let deletion = self.deleting.take()?;
        let files = &deletion.files;
        let mut removed = Vec::new();
        let mut failures = Vec::new();
        let mut partly = Vec::new();
        for (file, ended) in files.iter().zip(ended) {
            match ended {
                Ended::Removed => removed.push(file.clone()),
                Ended::Failed {
                    error,
                    partly: some,
                } => {
                    if *some {
                        partly.push(file.clone());
                    }
                    if let Some(error) = error {
                        failures.push((file, error.clone()));
                    }
                }
            }
        }
        self.volume_dirty |= !partly.is_empty();
        self.apply_removed(&removed, deletion.freed, &deletion.refreshed);
        if let Some(rescanner) = &self.rescanner {
            self.rescans
                .rescan_partly_deleted(rescanner, &self.tree, &partly);
        }
        if !removed.is_empty() {
            let size: u128 = removed.iter().map(|file| file.size).sum();
            let items = match removed.len() {
                1 => "1 item".to_string(),
                n => format!("{} items", DisplayCount(n as u64)),
            };
            self.say(if deletion.freed {
                format!("Deleted {items}, freeing {}", DisplaySize(size as f64))
            } else {
                format!("Moved {items} ({}) to the Trash", DisplaySize(size as f64))
            });
        }
        let (file, error) = failures.first()?;
        let more = match failures.len() {
            1 => String::new(),
            n => format!(
                "\n\n{} more could not be removed either.",
                DisplayCount(n as u64 - 1)
            ),
        };
        let done = match removed.len() {
            0 => String::new(),
            n => format!(
                "\n\n{} of {} were removed.",
                DisplayCount(n as u64),
                DisplayCount(files.len() as u64)
            ),
        };
        Some(Failure {
            title: format!(
                "Could not remove {}",
                libduscape::format::shown_path(&file.full_path())
            ),
            detail: format!("{error}{more}{done}"),
        })
    }

    /// Cancel the delete under way, after the entry it is on; what it removed comes off the
    /// tree when it reports.
    pub fn cancel_delete(&self) {
        if let Some(deletion) = &self.deleting {
            deletion.cancel();
        }
    }

    /// Take entries that have left the disk off the tree. `freed` says whether their space came
    /// back (a delete), or only moved elsewhere (to the Trash). What took the first one's place
    /// in the list is put in hand, placed rather than picked. A rescan under way of a folder one
    /// of them was in is started again, or it would put the entry back.
    pub fn removed(&mut self, files: &[FileToDelete], freed: bool) {
        self.apply_removed(files, freed, &HashSet::new());
    }

    fn apply_removed(
        &mut self,
        files: &[FileToDelete],
        freed: bool,
        refreshed: &HashSet<Vec<OsString>>,
    ) {
        let at = self.cursor_row();
        let had = self.cursor.clone();
        let mut retry = HashSet::new();
        let mut refresh_volume = false;
        let whole_refreshed = refreshed.contains(&[] as &[OsString]);
        for file in files {
            let path = &file.path_to_file;
            let mut charge = libduscape::model::Sizes::ZERO;
            // A rescan may have observed the successful removal before the
            // worker's report. Credit it once. If the name still exists, let
            // a fresh listing distinguish an old row from a new occupant.
            if !refreshed.is_empty()
                && let Some(depth) =
                    (0..=path.len()).find(|&depth| refreshed.contains(&path[..depth]))
            {
                if freed && !whole_refreshed && self.tree.volume_used.is_some() {
                    // The local graft may already have changed the charge.
                    // Measure the volume again rather than crediting the entry twice.
                    refresh_volume = true;
                }
                if self.tree.contains_path(path) {
                    // Coalesce a batch under each overlapping rescan. When
                    // that folder itself went, list its parent instead.
                    retry.insert(&path[..depth.min(path.len().saturating_sub(1))]);
                }
            } else {
                let before = self.tree.total_sizes();
                if !self.tree.remove_path(path) {
                    continue;
                }
                charge = before.saturating_sub(self.tree.total_sizes());
            }
            if freed {
                // A refreshed row has no directly observed change to charge.
                self.tree.note_removal(file.sizes, charge);
            }
        }
        if !files.is_empty()
            && let Some(rescanner) = &self.rescanner
        {
            self.rescans.restart_under(rescanner, &self.tree, files);
            if refresh_volume {
                self.rescans
                    .start_followup(rescanner, &self.tree, Vec::new());
            } else {
                for parent in retry {
                    self.rescans
                        .start_followup(rescanner, &self.tree, parent.to_vec());
                }
            }
        }
        self.volume_dirty |= !files.is_empty();
        self.clear_marks();
        self.leave_vanished_folders();
        self.refresh_steady();
        // The row in hand went with them: the row now where it was — its neighbour, or with a
        // folder re-sorted by what it lost, whatever came down to there — is put in hand.
        let gone = had.is_some_and(|had| !self.rows.iter().any(|row| row.path == had));
        if gone
            && let Some(at) = at
            && !self.rows.is_empty()
        {
            let path = self.rows[at.min(self.rows.len() - 1)].path.clone();
            self.select_row(path, false);
        }
    }

    /// Out of a folder that is no longer in the tree, to the nearest one that is.
    pub(super) fn leave_vanished_folders(&mut self) {
        while !self.tree.current_folder_exists() && self.tree.leave_folder() {
            self.zooms.pop();
            self.board.reset_zoom_index();
            self.forget_view();
        }
    }
}
