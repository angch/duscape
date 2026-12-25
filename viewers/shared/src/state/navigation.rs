//! Moving through the tree: into a folder and up, to a depth, the zoom, and which size is shown.

use ::std::ffi::{OsStr, OsString};
use ::std::time::Instant;
use libduscape::FileOrFolder;
use libduscape::model::SizeKind;
use libduscape::tiles::FileType;

use super::*;

impl Viewer {
    /// Enter the entry in hand, if it is a folder. Returns whether it was.
    pub fn enter_selected(&mut self) -> bool {
        let path = match self.cursor_entry() {
            Some(row) if row.entry.file_type == FileType::Folder => row.path.clone(),
            _ => return false,
        };
        // A row under an open folder: down through each folder above it.
        path.iter().all(|name| self.enter(name))
    }

    pub fn enter(&mut self, name: &OsStr) -> bool {
        if !matches!(
            self.tree.item_in_current_folder(name),
            Some(FileOrFolder::Folder(_))
        ) {
            return false;
        }
        self.zooms.push(self.board.zoom_level);
        self.tree.enter_folder(name);
        self.board.reset_zoom_index();
        self.forget_view();
        self.refresh();
        self.select_first();
        true
    }

    /// Up to the parent folder, with the folder just left in hand. Returns whether there was one.
    pub fn go_up(&mut self) -> bool {
        let Some(left) = self.tree.current_folder_names.last().cloned() else {
            return false;
        };
        self.tree.leave_folder();
        self.board.set_zoom_index(self.zooms.pop().unwrap_or(0));
        self.forget_view();
        self.refresh();
        self.select(Some(left), false);
        true
    }

    /// The folder shown is another one now: what was in hand, marked, opened in place, pointed
    /// at or scrolled to was the last one's. All of it is kept by name, so left behind it lands
    /// on whatever has the same names here — and a delete with it.
    pub(super) fn forget_view(&mut self) {
        self.clear_marks();
        self.expansion.clear();
        self.selected = None;
        self.cursor = None;
        self.anchor = None;
        self.chosen = false;
        self.hover = None;
        self.hover_row = None;
        self.hover_nested = None;
        self.drop_peek();
        self.list_top = 0;
    }

    /// Another tree is in the place of the one shown at the folder `was`, which it may not hold:
    /// the root is shown then, with nothing of the old place carried to it.
    pub(super) fn follow_tree(&mut self, was: &[OsString]) {
        if self.tree.current_folder_names != was {
            self.zooms.clear();
            self.board.reset_zoom_index();
            self.forget_view();
        }
    }

    /// Up to the folder `depth` levels below the root: a breadcrumb.
    pub fn go_to_depth(&mut self, depth: usize) {
        while self.tree.current_folder_names.len() > depth && self.go_up() {}
    }

    pub fn depth(&self) -> usize {
        self.tree.current_folder_names.len()
    }

    /// Before the board is laid out again for a zoom: a slide under way is ended, or it would
    /// put the new tiles where the old ones were going, and the nesting's rows forgotten, since
    /// every folder's tile changes shape.
    pub(super) fn before_zoom(&mut self) {
        self.end_tween();
        self.plans.clear();
    }

    pub fn zoom_in(&mut self) {
        self.before_zoom();
        let started = Instant::now();
        self.board.zoom_in(self.tree.get_current_folder());
        self.after_zoom(started);
    }

    pub fn zoom_out(&mut self) {
        self.before_zoom();
        let started = Instant::now();
        self.board.zoom_out(self.tree.get_current_folder());
        self.after_zoom(started);
    }

    pub fn reset_zoom(&mut self) {
        self.before_zoom();
        let started = Instant::now();
        self.board.reset_zoom(self.tree.get_current_folder());
        self.after_zoom(started);
    }

    fn after_zoom(&mut self, started: Instant) {
        self.rebuild_nested(started);
        self.sync_board();
        self.refresh_hover();
        self.want_visible_archives();
    }

    /// Switch between sizes on disk and apparent sizes. The tree holds both: nothing is scanned.
    pub fn toggle_size(&mut self) {
        let kind = self.tree.shown.other();
        self.tree.shown = kind;
        self.board.show(kind);
        self.refresh();
    }

    pub fn showing_apparent(&self) -> bool {
        self.tree.shown == SizeKind::Apparent
    }
}
