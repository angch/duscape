//! The list: its rows (flat, or the tree view's), the entry in hand and the cursor by name,
//! arrows, jumps and scrolling, and keeping the board's selection in step with it.

use ::std::ffi::{OsStr, OsString};
use ::std::path::PathBuf;
use libduscape::tiles::{FileMetadata, FileType, Row};

use super::*;

impl Viewer {
    /// Open the folders above `path` in the tree, so its row is there, and put it in hand.
    pub(super) fn reveal(&mut self, path: Vec<OsString>, chosen: bool) {
        self.open_above(&path);
        self.select_row(path, chosen);
    }

    /// Open the folders above `path` in the tree; a top-level path, or one whose folders are
    /// open already, changes nothing, so the rows are rebuilt only when something opened.
    pub(super) fn open_above(&mut self, path: &[OsString]) {
        let mut opened = false;
        for depth in 1..path.len() {
            opened |= self.expansion.open(&path[..depth]);
        }
        if opened {
            self.rebuild_rows();
            self.want_visible_archives();
        }
    }

    pub(super) fn rebuild_rows(&mut self) {
        self.rows = self
            .expansion
            .rows(self.tree.get_current_folder(), self.tree.shown);
        self.rows_generation += 1;
        self.retain_shown_marks();
    }

    /// Keep the entry in hand and the marks to entries that exist, and put the board's
    /// selection on the tile of the entry in hand, wherever the layout put it.
    pub(super) fn sync_board(&mut self) {
        let listing = self.board.listing();
        let listed = |name: &OsString| listing.iter().any(|entry| &entry.name == name);
        if self.selected.as_ref().is_some_and(|name| !listed(name)) {
            self.selected = None;
            self.chosen = false;
        }
        if !self.marked.is_empty() {
            // A set of the names, not `listed` a mark: after Ctrl+A that was marks × entries.
            let names: ::std::collections::HashSet<&OsString> =
                listing.iter().map(|entry| &entry.name).collect();
            self.marked
                .retain(|path| path.first().is_some_and(|name| names.contains(name)));
        }
        if self.hover.as_ref().is_some_and(|name| !listed(name)) {
            self.hover = None;
        }
        self.retain_shown_marks();
        // A row that has gone (a delete, a rescan, a folder closed over it) leaves the cursor on
        // the entry in hand's own row: placed there, not picked, so a Ctrl+click after it does not
        // sweep a whole folder into the marks for a file that was in it.
        let gone = |path: &[OsString]| !self.rows.iter().any(|row| row.path == path);
        if self.cursor.as_deref().is_some_and(gone) {
            self.cursor = self.selected.clone().map(|name| vec![name]);
            self.chosen = false;
            self.anchor = None;
            self.mark_run = None;
        }
        // Extending or reversing a Shift run replays its original marks. A vanished
        // row must stay out even if a replacement later appears at the same path.
        if self.anchor != self.cursor && self.anchor.as_deref().is_some_and(gone) {
            self.anchor = None;
            self.mark_run = None;
        } else if let Some(base) = &mut self.mark_run {
            base.retain(|path| self.marked.contains(path));
        }
        if self.hover_row.is_some_and(|row| row >= self.rows.len()) {
            self.hover_row = None;
        }
        self.board.select_named(self.selected.as_deref());
    }

    pub(super) fn listing_index(&self, name: Option<&OsStr>) -> Option<usize> {
        let name = name?;
        self.board
            .listing()
            .iter()
            .position(|entry| entry.name == name)
    }

    pub fn selected_listing_index(&self) -> Option<usize> {
        self.listing_index(self.selected.as_deref())
    }

    // ---------------------------------------------------------------- the rows

    /// What the list shows: the folder's entries, and under each folder open in place its
    /// own. With nothing open, the flat listing in its order.
    #[must_use]
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The row in hand, by its index in [`Viewer::rows`].
    #[must_use]
    pub fn cursor_row(&self) -> Option<usize> {
        let cursor = self.cursor.as_ref()?;
        self.rows.iter().position(|row| &row.path == cursor)
    }

    /// The row in hand.
    #[must_use]
    pub fn cursor_entry(&self) -> Option<&Row> {
        self.cursor_row().map(|index| &self.rows[index])
    }

    /// Where a row's entry is on disk.
    #[must_use]
    pub fn row_path(&self, relative: &[OsString]) -> PathBuf {
        relative
            .iter()
            .fold(self.tree.get_current_path(), |path, name| path.join(name))
    }

    /// Open a folder's row in place, or close it. The row stays in hand.
    pub fn toggle_row(&mut self, index: usize) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        if row.entry.file_type != FileType::Folder {
            return;
        }
        let path = row.path.clone();
        self.expansion.toggle(&path);
        self.rebuild_rows();
        self.select_row(path, true);
        // A different set of rows can be visible even when the top stays put.
        self.want_visible_archives();
    }

    pub(super) fn clamp_list_top(&mut self) {
        let rows = self.layout.list_rows().max(1);
        let most = self.rows.len().saturating_sub(rows);
        self.list_top = self.list_top.min(most);
    }

    pub(super) fn scroll_to_selected(&mut self) {
        let before = self.list_top;
        if let Some(index) = self.cursor_row() {
            let rows = self.layout.list_rows().max(1);
            if index < self.list_top {
                self.list_top = index;
            } else if index >= self.list_top + rows {
                self.list_top = index + 1 - rows;
            }
        }
        self.clamp_list_top();
        if before != self.list_top {
            self.want_visible_archives();
        }
    }

    /// Scroll the list by `rows`, without moving what is in hand.
    pub fn scroll_list(&mut self, rows: isize) {
        self.list_top = self.list_top.saturating_add_signed(rows);
        self.clamp_list_top();
        // Rows scrolled into view may be archives to read.
        self.want_visible_archives();
    }

    // ---------------------------------------------------------------- what is in hand

    pub fn selected_entry(&self) -> Option<&FileMetadata> {
        let index = self.selected_listing_index()?;
        self.board.listing().get(index)
    }

    pub fn entry_named(&self, name: &OsStr) -> Option<&FileMetadata> {
        self.board.listing().iter().find(|entry| entry.name == name)
    }

    pub fn path_of(&self, name: &OsStr) -> PathBuf {
        self.tree.get_current_path().join(name)
    }

    /// Put `name` in hand: `chosen` says whether the user picked it or the viewer placed it. A
    /// plain selection ends any ⇧ run and starts the next range here.
    pub(super) fn select(&mut self, name: Option<OsString>, chosen: bool) {
        self.take_in_hand(name.map(|name| vec![name]), chosen);
    }

    /// Put a row in hand by its path; its top-level entry is what the treemap selects.
    pub(super) fn select_row(&mut self, path: Vec<OsString>, chosen: bool) {
        self.take_in_hand(Some(path), chosen);
    }

    fn take_in_hand(&mut self, path: Option<Vec<OsString>>, chosen: bool) {
        // Every way of putting an entry in hand ends the peek, or the details panel stays on the
        // file the pointer rested on — in a folder since left.
        self.drop_peek();
        self.selected = path.as_ref().and_then(|path| path.first().cloned());
        self.chosen = chosen && self.selected.is_some();
        self.anchor.clone_from(&path);
        self.cursor = path;
        self.mark_run = None;
        self.sync_board();
        self.scroll_to_selected();
    }

    /// Bring the ⇧ range's far end to the row `index`, its other end staying where it began: at
    /// the row last picked, or the one in hand.
    pub(super) fn extend_to(&mut self, index: usize) {
        let anchor = self.anchor.clone().or_else(|| self.cursor.clone());
        let path = self.rows[index].path.clone();
        self.selected = path.first().cloned();
        self.chosen = true;
        self.cursor = Some(path);
        self.anchor.clone_from(&anchor);
        self.mark_range(anchor.as_deref(), index);
        self.scroll_to_selected();
    }

    /// The top of the list comes into hand, placed rather than picked.
    pub(super) fn select_first(&mut self) {
        let first = self.board.listing().first().map(|entry| entry.name.clone());
        self.select(first, false);
    }

    /// Move the entry in hand. In the list, ↑ and ↓ go by row (with `extend`, marking the range
    /// from the anchor) and → crosses to the treemap. In the treemap the tile beside it in that
    /// direction is taken; ← off its left edge crosses to the list.
    pub fn arrow(&mut self, direction: Direction, extend: bool) {
        match (self.focus(), direction) {
            (Focus::List, Direction::Up | Direction::Down) => {
                let delta = if direction == Direction::Up { -1 } else { 1 };
                let next = match self.cursor_row() {
                    Some(index) => index.saturating_add_signed(delta),
                    None => 0,
                };
                self.move_list_to(next, extend);
            }
            // In the tree view → opens the folder in hand in place, and once open goes down
            // into it; on a file it crosses to the treemap, as ever. ← closes the folder in
            // hand, or goes up to the row it is under.
            (Focus::List, Direction::Right) => match self.cursor_entry() {
                Some(row) if self.tree_view && row.entry.file_type == FileType::Folder => {
                    let index = self.cursor_row().unwrap_or(0);
                    if !row.open {
                        self.toggle_row(index);
                    } else if self
                        .rows
                        .get(index + 1)
                        .is_some_and(|next| next.depth > row.depth)
                    {
                        self.move_list_to(index + 1, false);
                    }
                }
                _ => self.focus = Focus::Treemap,
            },
            (Focus::List, Direction::Left) => {
                if let Some(row) = self.cursor_entry().filter(|_| self.tree_view) {
                    if row.open {
                        let index = self.cursor_row().unwrap_or(0);
                        self.toggle_row(index);
                    } else if row.depth > 0 {
                        let parent = row.path[..row.depth].to_vec();
                        self.clear_marks();
                        self.select_row(parent, true);
                    }
                }
            }
            (Focus::Treemap, _) => {
                self.clear_marks();
                let before = self.board.get_selected_index();
                self.board.move_selected(direction);
                match self.board.currently_selected() {
                    Some(tile) => {
                        let name = tile.name.clone();
                        self.select(Some(name), true);
                    }
                    // Off the edge: stay on the tile, or cross to the list beside it.
                    None => {
                        if let Some(index) = before {
                            self.board.set_selected_index(&index);
                        }
                        if direction == Direction::Left && self.layout.list.is_some() {
                            self.focus = Focus::List;
                        }
                    }
                }
            }
        }
    }

    /// Jump through the list, which takes the keyboard.
    pub fn jump(&mut self, jump: Jump, extend: bool) {
        if self.layout.list.is_some() {
            self.focus = Focus::List;
        }
        let page = self.layout.list_rows().saturating_sub(1).max(1);
        let current = self.cursor_row().unwrap_or(0);
        let last = self.rows.len().saturating_sub(1);
        let next = match jump {
            Jump::PageUp => current.saturating_sub(page),
            Jump::PageDown => current.saturating_add(page),
            Jump::Home => 0,
            Jump::End => last,
        };
        self.move_list_to(next, extend);
    }

    pub(super) fn move_list_to(&mut self, index: usize, extend: bool) {
        let len = self.rows.len();
        if len == 0 {
            return;
        }
        let index = index.min(len - 1);
        // Hitting the edge does not turn a row placed by the viewer into a
        // choice that the next Ctrl+click would add to the batch.
        let moved = self.cursor.as_ref() != Some(&self.rows[index].path);
        if !extend {
            // A plain jump still ends a range, even at the first or last row.
            self.clear_marks();
            self.select_row(self.rows[index].path.clone(), moved || self.chosen);
        } else if moved {
            // A ⇧ range runs over the rows as they are on show, a folder's opened in place
            // with the rest: the marks are the rows'.
            self.extend_to(index);
        } else {
            self.scroll_to_selected();
        }
    }

    /// The panel the keyboard drives: the one it was last given to, but always the treemap
    /// while the layout has no room for the list — and the list again when it has.
    #[must_use]
    pub fn focus(&self) -> Focus {
        if self.layout.list.is_some() {
            self.focus
        } else {
            Focus::Treemap
        }
    }

    pub fn toggle_focus(&mut self) {
        self.focus = match self.focus() {
            Focus::List => Focus::Treemap,
            Focus::Treemap => Focus::List,
        };
    }
}
