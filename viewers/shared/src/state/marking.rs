//! The marks: a Ctrl+click or a Shift run, Ctrl+A, what they weigh, and the copy of their
//! paths to the clipboard that every change makes.

use ::std::ffi::{OsStr, OsString};
use libduscape::DisplayCount;
use libduscape::format::copied_path;
use libduscape::tiles::swept;

use super::*;

/// Keep a single target's row with the totals so the details panel can find
/// it without searching all the marks or all the rows on every paint.
#[derive(Clone, Copy, Default)]
pub(super) struct MarkedRows {
    count: usize,
    size: u128,
    sole: Option<usize>,
}

impl Viewer {
    /// Keep the marks to rows on show: one under a folder just closed goes with its row, as a
    /// tree view deselects what it hides — a delete never takes what the user cannot see is
    /// marked. A top-level mark stays while its entry is listed (the treemap shows it).
    pub(super) fn retain_shown_marks(&mut self) {
        if !self.marked.has_deep() {
            return;
        }
        let shown: ::std::collections::HashSet<&[OsString]> =
            self.rows.iter().map(|row| row.path.as_slice()).collect();
        self.marked
            .retain(|path| path.len() == 1 || shown.contains(path));
    }

    /// Whether the folder's own entry `name` is marked (a board tile, a top-level row).
    pub fn is_marked(&self, name: &OsStr) -> bool {
        self.marked.contains_name(name)
    }

    /// Whether the row at `path` (from the listed folder) is marked.
    #[must_use]
    pub fn is_marked_row(&self, path: &[OsString]) -> bool {
        self.marked.contains(path)
    }

    /// Which nested tiles are marked rows', by index: for a painter, once a frame. Empty when
    /// no mark is below the folder's own entries (`get` gives `None`: none marked). One pass
    /// in the nesting's order, parents before children, a tile's path made only where it is on
    /// the way to a mark — a path a tile was half the nesting's time, and asking each tile of
    /// each mark (`nested_path_is`) would be tiles × marks after a Ctrl+A.
    #[must_use]
    pub fn marked_nested(&self) -> Vec<bool> {
        use ::std::collections::HashSet;
        // Asked every frame: no pass over the marks when none is nested (after Ctrl+A, 87k).
        if !self.marked.has_deep() {
            return Vec::new();
        }
        let deep: Vec<&[OsString]> = self
            .marked
            .iter()
            .filter(|path| path.len() > 1)
            .map(Vec::as_slice)
            .collect();
        if deep.is_empty() {
            return Vec::new();
        }
        let ways: HashSet<&[OsString]> = deep
            .iter()
            .flat_map(|path| (1..=path.len()).map(move |len| &path[..len]))
            .collect();
        let marks: HashSet<&[OsString]> = deep.iter().copied().collect();
        let mut paths: Vec<Option<Vec<OsString>>> = vec![None; self.nested.len()];
        let mut marked = vec![false; self.nested.len()];
        for (index, nested) in self.nested.iter().enumerate() {
            let mut path = match nested.parent {
                Some(parent) => match &paths[parent] {
                    Some(path) => path.clone(),
                    None => continue,
                },
                None => {
                    let top = &self.board.tiles[nested.top].name;
                    if !ways.contains(::std::slice::from_ref(top)) {
                        continue;
                    }
                    vec![top.clone()]
                }
            };
            path.push(nested.tile.name.clone());
            if !ways.contains(path.as_slice()) {
                continue;
            }
            marked[index] = marks.contains(path.as_slice());
            paths[index] = Some(path);
        }
        marked
    }

    /// How many entries the marks are — a folder marked with rows inside it once — and what
    /// they weigh, as shown: kept until the marks or the rows change. Every mark is a row on
    /// show (`retain_shown_marks`), so one pass over the rows finds them all.
    fn marks_weighed(&self) -> MarkedRows {
        let key = (self.marked.generation(), self.rows_generation);
        if let Some((marks, rows, weighed)) = self.marks_weighed.get()
            && (marks, rows) == key
        {
            return weighed;
        }
        let mut weighed = MarkedRows::default();
        if !self.marked.is_empty() {
            for (index, row) in self.rows.iter().enumerate() {
                if self.marked.is_outermost(&row.path) {
                    weighed.count += 1;
                    weighed.size += row.entry.size;
                    weighed.sole = (weighed.count == 1).then_some(index);
                }
            }
        }
        self.marks_weighed.set(Some((key.0, key.1, weighed)));
        weighed
    }

    pub(super) fn sole_marked_row(&self) -> Option<&Row> {
        self.marks_weighed().sole.map(|index| &self.rows[index])
    }

    /// How many entries a delete or a copy of the marks acts on: a folder marked with rows
    /// inside it counts once, as it goes once.
    #[must_use]
    pub fn marked_count(&self) -> usize {
        self.marks_weighed().count
    }

    /// What the marks weigh, as shown: a mark inside another marked folder counted once, in it.
    #[must_use]
    pub fn marked_size(&self) -> u128 {
        self.marks_weighed().size
    }

    /// Take every mark off, and with them the ⇧ run they were part of — a later ⇧ move starts a
    /// range from nothing, and never brings back marks the user saw cleared.
    pub(super) fn clear_marks(&mut self) {
        self.marked.clear();
        self.mark_run = None;
    }

    /// Mark every row from `anchor` (a row's path) to the row `to`, swept in that order, on
    /// top of the marks there were when the ⇧ run began — so reversing the run shrinks the
    /// range back towards the anchor and no earlier mark is lost. Then copy them. An anchor no
    /// longer on show (its folder closed) starts the range at `to`.
    pub(super) fn mark_range(&mut self, anchor: Option<&[OsString]>, to: usize) {
        let base: Vec<Vec<OsString>> = self
            .mark_run
            .get_or_insert_with(|| self.marked.as_slice().to_vec())
            .clone();
        let rows = &self.rows;
        let from = anchor
            .and_then(|anchor| rows.iter().position(|row| row.path.as_slice() == anchor))
            .unwrap_or(to);
        let swept = swept(from, to).map(|row| rows[row].path.clone());
        // Each once, by the set: `contains` on the list was quadratic in a range to the end.
        self.marked.replace(base.into_iter().chain(swept));
        // Marks from the run's start that have since gone (a delete, a rescan, a folder
        // closed) stay gone.
        self.sync_board();
        self.copy_marked();
    }

    /// Mark every entry in the folder.
    pub fn mark_all(&mut self) {
        let all: Vec<Vec<OsString>> = self
            .board
            .listing()
            .iter()
            .map(|entry| vec![entry.name.clone()])
            .collect();
        self.marked.replace(all);
        self.mark_run = None;
        self.copy_marked();
    }

    // ---------------------------------------------------------------- copying paths

    /// Copy the path of every marked entry, or else of the one in hand: relative to the working
    /// directory unless `absolute` (or there is no relative path), quoted for the shell and
    /// separated by spaces, ready to paste after a command. Says what was copied. `false` if
    /// there is no clipboard, or nothing to copy.
    pub fn copy_paths(&mut self, absolute: bool) -> bool {
        let Some((text, label)) = self.copied_paths(absolute) else {
            return false;
        };
        self.copy_text(&text, &label)
    }

    /// What [`Viewer::copy_paths`] would copy, and the words to say it with, for a viewer that
    /// puts it on the clipboard itself: the marked entries' paths, or the row in hand's —
    /// nested in the tree or not — quoted for the shell, relative to the working directory or
    /// `absolute`. `None` with nothing to copy.
    #[must_use]
    pub fn copied_paths(&self, absolute: bool) -> Option<(String, String)> {
        let full = self.target_paths();
        let paths: Vec<(_, String)> = full
            .iter()
            .map(|path| copied_path(path, self.working_dir.as_deref(), absolute))
            .collect();
        let label = match paths.as_slice() {
            [] => return None,
            [(kind, _)] if self.marked.is_empty() => format!("Copied {} path:", kind.name()),
            [_] => "Copied 1 path:".to_string(),
            many => format!("Copied {} paths:", DisplayCount(many.len() as u64)),
        };
        let text = paths
            .iter()
            .map(|(_, path)| path.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        Some((text, label))
    }

    /// The marks changed: copy their paths, if there is a clipboard to copy to.
    pub(super) fn copy_marked(&mut self) {
        if self.clipboard.is_some() && !self.marked.is_empty() {
            self.copy_paths(false);
        }
    }

    pub(super) fn copy_text(&mut self, text: &str, label: &str) -> bool {
        let Some(clipboard) = self.clipboard.as_mut() else {
            return false;
        };
        if clipboard(text) {
            self.say(format!("{label} {text}"));
            true
        } else {
            self.say("Could not reach the clipboard");
            false
        }
    }
}
