//! The words every window draws: the title, subtitle, status bar, totals, a message, and the
//! details panel's description of an entry.

use ::std::time::{Duration, Instant};
use libduscape::tiles::{FileMetadata, FileType};
use libduscape::{DisplayCount, DisplaySize, FileToDelete};

use super::*;

impl Viewer {
    pub fn say(&mut self, message: impl Into<String>) {
        self.message = Some((message.into(), Instant::now()));
    }

    /// How long the status bar's message has left, if one is showing: a viewer without a timer
    /// of its own arranges a redraw for then.
    pub fn message_left(&self) -> Option<Duration> {
        let (_, at) = self.message.as_ref()?;
        MESSAGE_TIME
            .checked_sub(at.elapsed())
            .filter(|left| !left.is_zero())
    }

    /// The window's title: the folder shown.
    pub fn title(&self) -> String {
        let path = self.tree.get_current_path();
        path.file_name().map_or_else(
            || libduscape::format::shown_path(&path),
            |name| name.to_string_lossy().into_owned(),
        )
    }

    /// The title and the subtitle on one line, for a window with one line for both.
    pub fn window_title(&self) -> String {
        format!("{} — {} — duscape", self.title(), self.subtitle())
    }

    /// Under the title: its size, and the whole scan's.
    pub fn subtitle(&self) -> String {
        let mut words = format!(
            "{} · {}",
            DisplaySize(self.tree.get_current_folder_size() as f64),
            if self.showing_apparent() {
                "apparent size"
            } else {
                "on disk"
            }
        );
        if self.depth() > 0 {
            let _ = write!(
                words,
                " · {} scanned",
                DisplaySize(self.tree.get_total_size() as f64)
            );
        }
        words
    }

    /// The status bar: on the left a message while it lasts (what was copied, say), else the
    /// marks' count and size, else what the pointer or the keyboard is on; on the right what the
    /// scan found.
    pub fn status(&self) -> (String, String) {
        let left = match &self.message {
            Some((message, at)) if at.elapsed() < MESSAGE_TIME => message.clone(),
            _ if !self.marked.is_empty() && self.hover.is_none() && self.hover_nested.is_none() => {
                format!(
                    "{} marked, {}",
                    DisplayCount(self.marked_count() as u64),
                    DisplaySize(self.marked_size() as f64)
                )
            }
            _ => {
                let nested = self.hover_nested.and_then(|index| self.nested.get(index));
                let entry = self
                    .hover_row
                    .and_then(|index| self.rows.get(index))
                    .map(|row| &row.entry)
                    .or_else(|| self.hover.as_ref().and_then(|name| self.entry_named(name)))
                    .or_else(|| self.cursor_entry().map(|row| &row.entry));
                match (nested, entry) {
                    (Some(nested), _) => describe(&nested.tile.entry()),
                    (None, Some(entry)) => describe(entry),
                    (None, None) if self.scanning => "Scanning…".to_string(),
                    (None, None) => String::new(),
                }
            }
        };
        (left, self.totals())
    }

    pub(super) fn totals(&self) -> String {
        let mut words = Vec::new();
        if let Some(error) = self.rescans.launch_error() {
            words.push(error.to_string());
        }
        if let Some(error) = self
            .refiner
            .as_ref()
            .and_then(duscape_scan::rescan::Refiner::launch_error)
        {
            words.push(error.to_string());
        }
        if let Some(error) = self.rescans.snapshot_error() {
            words.push(error.to_string());
        }
        if let Some(notice) = self.rescans.archive_notice() {
            words.push(notice);
        }
        if self.scanning {
            words.push(format!("scanning, {}", entries(self.entries_scanned)));
        } else if let Some(took) = self.scan_took {
            words.push(format!(
                "{} in {:.1}s",
                entries(self.entries_scanned),
                took.as_secs_f64()
            ));
        }
        if self.tree.failed_to_read > 0 {
            words.push(format!(
                "{} unreadable",
                DisplayCount(self.tree.failed_to_read)
            ));
        }
        if let Some(outside) = self.tree.outside_scan().filter(|&bytes| bytes > 0) {
            words.push(format!(
                "{} not found by the scan",
                DisplaySize(outside as f64)
            ));
        }
        // The volume's local snapshots hold some of what no walk finds (the treemap's "Not
        // seen by the scan"), and only root can read them.
        if let Some(noted) = self
            .tree
            .snapshots
            .filter(|noted| noted.count > 0 && !noted.read)
            && !duscape_scan::snapshots::can_read()
        {
            words.push(format!(
                "{} local snapshots, read as root",
                DisplayCount(noted.count as u64)
            ));
        }
        if let Some(over) = self.tree.counted_beyond_volume() {
            words.push(format!(
                "{} more than the volume holds: blocks shared or compressed, counted in full",
                DisplaySize(over as f64)
            ));
        }
        let freed = self.tree.space_freed.get(self.tree.shown);
        if freed > 0 {
            words.push(format!("{} freed", DisplaySize(freed as f64)));
        }
        if self.board.zoom_level > 0 {
            words.push(format!("zoom ×{}", self.board.zoom_level));
        }
        match self.rescans.len() {
            0 => {}
            1 => words.push("rescanning 1 folder".to_string()),
            n => words.push(format!("rescanning {} folders", DisplayCount(n as u64))),
        }
        words.join(" · ")
    }
}

/// An entry's own name, from its path in the tree.
pub(crate) fn last_name(file: &FileToDelete) -> String {
    file.path_to_file
        .last()
        .map_or_default(|name| name.to_string_lossy().into_owned())
}

/// The line under an entry's name in the details panel: what is in it, its size and share.
pub fn summary(entry: &FileMetadata) -> String {
    let contents = match (entry.file_type, entry.descendants) {
        (FileType::Folder, Some(count)) => {
            format!("Folder · {} · ", libduscape::format::items(count))
        }
        _ => String::new(),
    };
    format!(
        "{contents}{} · {:.1}%",
        DisplaySize(entry.size as f64),
        entry.percentage * 100.0
    )
}

/// One line on an entry: name, size, share of its folder, and what it is.
pub fn describe(entry: &FileMetadata) -> String {
    let kind = match (entry.file_type, entry.descendants) {
        (FileType::Folder, Some(count)) => {
            format!("folder, {}", libduscape::format::items(count))
        }
        (FileType::Folder, None) => "folder".to_string(),
        (FileType::File, _) => "file".to_string(),
    };
    // What a system keeps the folder for; a file of the name is just a file.
    let nas = (entry.file_type == FileType::Folder)
        .then(|| libduscape::nas::describe(&entry.name))
        .flatten()
        .map_or_default(|words| format!(" · {words}"));
    format!(
        "{} — {} ({:.1}%) · {kind}{nas}",
        entry.name.to_string_lossy(),
        DisplaySize(entry.size as f64),
        entry.percentage * 100.0
    )
}

/// `count` entries, as words: `1 entry`, `12,140 entries`.
pub(super) fn entries(count: u64) -> String {
    match count {
        1 => "1 entry".to_string(),
        count => format!("{} entries", DisplayCount(count)),
    }
}
