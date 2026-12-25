//! The pointer: what is under it (`hit`), clicks and right-clicks, hovering, and the peek
//! that shows a rested-on tile's entry in the details panel.

use ::std::ffi::OsString;
use ::std::time::{Duration, Instant};
use libduscape::tiles::{FileMetadata, FileType, entry_in_folder};

use super::*;

impl Viewer {
    pub fn hit(&self, x: f64, y: f64) -> Hit {
        if let Some(list) = self.layout.list
            && list.contains(x, y)
        {
            let row = ((y - list.y) / ROW) as usize;
            let index = self.list_top + row;
            // Past the last whole row is a sliver where no row is drawn.
            if row >= self.layout.list_rows() || index >= self.rows.len() {
                return Hit::Nothing;
            }
            // In the tree view a folder row's expander is its own target.
            let entry = &self.rows[index];
            let expander = list.x + LIST_PAD + entry.depth as f64 * ROW_INDENT;
            if self.tree_view
                && entry.entry.file_type == FileType::Folder
                && (expander..expander + EXPANDER).contains(&x)
            {
                return Hit::Expander(index);
            }
            return Hit::Row(index);
        }
        let Some((col, row)) = self.layout.cell_at(x, y) else {
            return Hit::Nothing;
        };
        if let Some(index) = self.nested_at(col, row) {
            return Hit::Nested(index);
        }
        if let Some(index) = self.board.tile_at(col, row) {
            // The free and unscanned space's tiles are no entries: nothing to take in hand or
            // preview.
            if !self.board.selectable(index) {
                return Hit::Nothing;
            }
            return Hit::Tile(self.board.tiles[index].name.clone());
        }
        match self.board.corner() {
            Some(corner)
                if (corner.x..corner.x + corner.width).contains(&col)
                    && (corner.y..corner.y + corner.height).contains(&row) =>
            {
                Hit::SmallFiles
            }
            _ => Hit::Nothing,
        }
    }

    /// A press of the main button: take the entry under the pointer in hand, with ⌘ (Ctrl)
    /// toggling its mark and ⇧ marking the range to it from the anchor. Returns the entry's name.
    pub fn click(&mut self, x: f64, y: f64, mods: Mods) -> Option<OsString> {
        let (focus, path) = match self.hit(x, y) {
            Hit::Row(index) | Hit::Expander(index) => (Focus::List, self.rows[index].path.clone()),
            Hit::Tile(name) => (Focus::Treemap, vec![name]),
            // A tile inside a folder's: a target like the others — the marks are its top-level
            // folder's — and the folders above it open in the tree so its row is in hand.
            Hit::Nested(index) => (Focus::Treemap, self.nested_path(index)),
            Hit::SmallFiles | Hit::Nothing => return None,
        };
        let name = path[0].clone();
        self.focus = focus;
        if mods.range {
            // Over the rows on show: a nested tile's folders open first, so its row is one.
            self.open_above(&path);
            let to = self.rows.iter().position(|row| row.path == path)?;
            self.extend_to(to);
        } else if mods.toggle {
            // Starting a selection takes in the row already in hand, as a file manager does —
            // but only one the user picked, never one the viewer placed there.
            if self.marked.is_empty()
                && self.chosen
                && let Some(cursor) = self.cursor.clone()
                && cursor != path
            {
                self.marked.push(cursor);
            }
            if !self.marked.remove(&path) {
                self.marked.push(path.clone());
            }
            // Placed, not picked: a click that marks does not choose what a later one adds.
            self.reveal(path, false);
            self.copy_marked();
        } else {
            self.clear_marks();
            self.reveal(path, true);
        }
        Some(name)
    }

    /// Take the entry under the pointer in hand for a context menu, keeping the marks if it is
    /// one of them. Returns whether there is an entry there.
    pub fn context_click(&mut self, x: f64, y: f64) -> bool {
        let path = match self.hit(x, y) {
            Hit::Row(index) | Hit::Expander(index) => self.rows[index].path.clone(),
            Hit::Tile(name) => vec![name],
            Hit::Nested(index) => self.nested_path(index),
            Hit::SmallFiles | Hit::Nothing => return false,
        };
        if !self.is_marked_row(&path) {
            self.clear_marks();
        }
        self.reveal(path, true);
        true
    }

    /// The pointer moved. Returns whether what it is over changed. A treemap tile it comes to
    /// rest on is what the details panel shows after [`PEEK`] (a viewer wakes for
    /// [`Viewer::peek_tick`] when [`Viewer::peek_due`] says).
    pub fn hover_at(&mut self, x: f64, y: f64) -> bool {
        self.pointer = Some((x, y));
        let (hover, hover_row, hover_nested, target) = match self.hit(x, y) {
            Hit::Row(index) | Hit::Expander(index) => (
                Some(self.rows[index].path[0].clone()),
                Some(index),
                None,
                None,
            ),
            Hit::Tile(name) => (Some(name.clone()), None, None, Some(vec![name])),
            Hit::Nested(index) => (None, None, Some(index), Some(self.nested_path(index))),
            Hit::SmallFiles | Hit::Nothing => (None, None, None, None),
        };
        let changed =
            hover != self.hover || hover_row != self.hover_row || hover_nested != self.hover_nested;
        self.hover = hover;
        self.hover_row = hover_row;
        self.hover_nested = hover_nested;
        match target {
            Some(path) => {
                if self
                    .hover_target
                    .as_ref()
                    .is_none_or(|(there, _)| *there != path)
                {
                    self.hover_target = Some((path, Instant::now()));
                }
                self.peek_left = None;
            }
            None => {
                self.hover_target = None;
                if self.peek.is_some() && self.peek_left.is_none() {
                    self.peek_left = Some(Instant::now());
                }
            }
        }
        changed
    }

    /// A relayout moves the tiles even when the pointer does not move.
    /// Stop showing the old tile immediately and let the new one earn its delay.
    pub(super) fn refresh_hover(&mut self) {
        if let Some((x, y)) = self.pointer {
            self.hover_at(x, y);
            if let Some((path, _)) = self.peek.take()
                && self
                    .hover_target
                    .as_ref()
                    .is_some_and(|(hit, _)| *hit == path)
                && let Some(entry) = self.entry_at(&path)
            {
                self.peek = Some((path, entry));
            }
        }
    }

    /// How long until [`Viewer::peek_tick`] has something to do: the pointer's rest on a tile
    /// reaching [`PEEK`], or its absence from one; none when neither is pending.
    #[must_use]
    pub fn peek_due(&self) -> Option<Duration> {
        let since = match (&self.hover_target, &self.peek_left) {
            (Some((path, since)), _) => {
                if self.peek.as_ref().is_some_and(|(shown, _)| shown == path) {
                    return None;
                }
                *since
            }
            (None, Some(left)) if self.peek.is_some() => *left,
            _ => return None,
        };
        Some(PEEK.saturating_sub(since.elapsed()))
    }

    /// The time [`Viewer::peek_due`] named has come: the details panel takes the tile the
    /// pointer rests on, or goes back to the entry in hand. Returns whether what it shows
    /// changed (then the viewer asks for the preview again, as after any change).
    pub fn peek_tick(&mut self) -> bool {
        if let Some((path, since)) = &self.hover_target {
            if since.elapsed() < PEEK || self.peek.as_ref().is_some_and(|(shown, _)| shown == path)
            {
                return false;
            }
            let path = path.clone();
            match self.entry_at(&path) {
                Some(entry) => {
                    self.peek = Some((path, entry));
                    self.peek_left = None;
                    return true;
                }
                // Gone (a delete, a rescan): nothing to show, and nothing to wait for.
                None => self.hover_target = None,
            }
        }
        if self.peek.is_some() && self.peek_left.is_some_and(|left| left.elapsed() >= PEEK) {
            self.drop_peek();
            return true;
        }
        false
    }

    /// The details panel back on the entry in hand at once.
    pub(super) fn drop_peek(&mut self) {
        self.pointer = None;
        self.peek = None;
        self.peek_left = None;
        self.hover_target = None;
    }

    /// The details follow the resting pointer, then a lone mark, then the cursor.
    /// Toggling a mark off leaves the cursor on the row just unmarked.
    #[must_use]
    pub fn shown(&self) -> Option<(&[OsString], &FileMetadata)> {
        self.peek
            .as_ref()
            .map(|(path, entry)| (path.as_slice(), entry))
            .or_else(|| {
                self.sole_marked_row()
                    .or_else(|| self.cursor_entry())
                    .map(|row| (row.path.as_slice(), &row.entry))
            })
    }

    /// [`Viewer::shown`]'s entry.
    #[must_use]
    pub fn shown_entry(&self) -> Option<&FileMetadata> {
        self.shown().map(|(_, entry)| entry)
    }

    /// The entry at `path` from the listed folder, as the list would give it.
    pub(super) fn entry_at(&self, path: &[OsString]) -> Option<FileMetadata> {
        let (last, parents) = path.split_last()?;
        let folder = self.tree.get_current_folder().folder_at(parents)?;
        entry_in_folder(folder, last, self.tree.shown)
    }
}
