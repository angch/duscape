//! What a key, a click and the wheel do, for every window: each turns its toolkit's events into
//! these and carries out what comes back, which only it can (a dialog, the clipboard, Quick
//! Look). One map, so a key cannot do one thing on Linux and another on Windows.

use ::std::time::{Duration, Instant};

use libduscape::FileToDelete;

use crate::deleting::{Deletion, DeletionLayout};
use crate::state::{Direction, Hit, Jump, Mods, Rect, Viewer, part_at};

/// Rows of the list a notch of the wheel scrolls.
const WHEEL_ROWS: isize = 3;
/// Two clicks this close together, in time and place, are a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);
const DOUBLE_CLICK_SLOP: f64 = 4.0;

/// A key, whatever the toolkit calls it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Escape,
    Backspace,
    Tab,
    Delete,
    F5,
    /// A key that types a character, as the keyboard's layout and Shift make it.
    Char(char),
}

/// What a key asks of the window, beyond the viewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// Nothing more: the viewer has changed.
    Done,
    CopyPaths {
        absolute: bool,
    },
    Remove {
        permanently: bool,
    },
    /// The key means nothing here.
    NotAKey,
}

/// What a press of the main button asks of the window, beyond the viewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressed {
    /// Nothing was there.
    Nothing,
    /// Nothing more: the viewer has changed.
    Done,
    OpenChooser,
    /// A file was double-clicked, which no folder is entered for.
    File,
}

/// Tells the second click of a double, for a windowing system that reports presses alone.
#[derive(Debug, Default)]
pub struct Clicks {
    last: Option<(Instant, f64, f64)>,
}

impl Clicks {
    /// Whether a press at `(x, y)` is the second click of a double: soon after the last and
    /// where it was. The one after it is a first again.
    pub fn second(&mut self, now: Instant, x: f64, y: f64) -> bool {
        let second = self.last.is_some_and(|(at, last_x, last_y)| {
            now.duration_since(at) < DOUBLE_CLICK
                && (last_x - x).abs() <= DOUBLE_CLICK_SLOP
                && (last_y - y).abs() <= DOUBLE_CLICK_SLOP
        });
        self.last = (!second).then_some((now, x, y));
        second
    }
}

impl Viewer {
    /// A key, with Shift and `command` (Ctrl; on macOS the menu bar has ⌘'s) as held.
    pub fn key(&mut self, key: Key, shift: bool, command: bool) -> Asked {
        match key {
            Key::Left => self.arrow(Direction::Left, shift),
            Key::Right => self.arrow(Direction::Right, shift),
            Key::Up => self.arrow(Direction::Up, shift),
            Key::Down => self.arrow(Direction::Down, shift),
            Key::PageUp => self.jump(Jump::PageUp, shift),
            Key::PageDown => self.jump(Jump::PageDown, shift),
            Key::Home => self.jump(Jump::Home, shift),
            Key::End => self.jump(Jump::End, shift),
            Key::Enter => {
                self.enter_selected();
            }
            Key::Escape | Key::Backspace => {
                self.go_up();
            }
            Key::Tab => self.toggle_focus(),
            Key::Delete => return Asked::Remove { permanently: shift },
            Key::F5 if shift => self.rescan_all(),
            Key::F5 => self.rescan_selected(),
            Key::Char(ch) => return self.character(ch, shift, command),
        }
        Asked::Done
    }

    fn character(&mut self, ch: char, shift: bool, command: bool) -> Asked {
        match (command, ch) {
            (true, 'c' | 'C') => return Asked::CopyPaths { absolute: shift },
            (true, 'a' | 'A') => self.mark_all(),
            (_, 'r') => self.rescan_selected(),
            (_, 'R') => self.rescan_all(),
            (true, _) => return Asked::NotAKey,
            (false, 'a') => self.toggle_size(),
            (false, '+' | '=') => self.zoom_in(),
            (false, '-' | '_') => self.zoom_out(),
            (false, '0') => self.reset_zoom(),
            (false, 's' | 'S') => self.toggle_sidebar(),
            (false, 'd' | 'D') => {
                return Asked::Remove {
                    permanently: ch == 'D',
                };
            }
            _ => return Asked::NotAKey,
        }
        Asked::Done
    }

    /// A press of the main button. `second` is the second click of a double; `crumbs` are the
    /// breadcrumbs as last drawn, each with the depth it goes up to.
    pub fn press(
        &mut self,
        x: f64,
        y: f64,
        mods: Mods,
        second: bool,
        crumbs: &[(Rect, usize)],
    ) -> Pressed {
        if self.layout.chooser_button.contains(x, y) {
            return Pressed::OpenChooser;
        }
        if self.free_toggle().is_some() && self.layout.free_toggle.contains(x, y) {
            self.toggle_free_space();
            return Pressed::Done;
        }
        if let Some(depth) = part_at(crumbs, x, y) {
            self.go_to_depth(depth);
            return Pressed::Done;
        }
        let hit = self.hit(x, y);
        // A folder row's expander opens it in place, modifiers or not; the second click of a
        // double there is not a second toggle, which shut it again.
        if let Hit::Expander(index) = hit {
            if !second {
                self.toggle_row(index);
            }
            return Pressed::Done;
        }
        if self.click(x, y, mods).is_none() {
            if hit != Hit::SmallFiles {
                return Pressed::Nothing;
            }
            self.say("The entries too small for a tile are all in the list");
        } else if second && mods == Mods::default() && !self.enter_selected() {
            // With Ctrl or Shift held a second click is another mark, not an Enter: taken as
            // one it cleared the marks and opened the entry.
            return Pressed::File;
        }
        Pressed::Done
    }

    /// A notch of the wheel: over the list it scrolls, over the treemap it zooms. Returns
    /// whether it did either.
    pub fn wheel(&mut self, up: bool, x: f64, y: f64) -> bool {
        if self.layout.list.is_some_and(|list| list.contains(x, y)) {
            self.scroll_list(if up { -WHEEL_ROWS } else { WHEEL_ROWS });
        } else if !self.layout.treemap.contains(x, y) {
            return false;
        } else if up {
            self.zoom_in();
        } else {
            self.zoom_out();
        }
        // What is under the pointer has moved, and the pointer has not.
        self.hover_at(x, y);
        true
    }

    /// A press while a delete runs, when no other click is taken: on its box's Cancel, once
    /// that is shown, it stops the delete. Returns whether it did.
    pub fn press_while_deleting(&self, x: f64, y: f64) -> bool {
        let cancel = self.deleting().is_some_and(Deletion::shown)
            && DeletionLayout::new(self.layout.bounds)
                .cancel
                .contains(x, y);
        if cancel {
            self.cancel_delete();
        }
        cancel
    }

    /// What a delete asked for now is of, for the window to confirm; nothing while the scan
    /// runs, which the status bar then says, or with nothing in hand. An error is why it may
    /// not be deleted.
    pub fn removable(&mut self) -> Result<Vec<FileToDelete>, String> {
        let files = self.targets();
        if files.is_empty() && self.scanning {
            self.say("Deleting waits until the scan has finished");
        }
        match Self::refusal(&files) {
            Some(why) => Err(why),
            None => Ok(files),
        }
    }
}

#[cfg(test)]
mod tests {
    use ::std::fs;
    use ::std::path::PathBuf;

    use duscape_scan::scan_into_tree;
    use libduscape::ScanOptions;
    use libduscape::model::SizeKind;

    use super::*;
    use crate::state::{Focus, ROW};

    /// A folder `inner` holding a file, and a smaller file beside it, scanned.
    fn viewer(name: &str) -> (PathBuf, Viewer) {
        let dir = ::std::env::temp_dir().join(format!(
            "duscape-viewer-input-{name}-{}",
            ::std::process::id()
        ));
        fs::create_dir_all(dir.join("inner")).expect("create");
        fs::write(dir.join("inner/big"), vec![0; 30_000]).expect("write");
        fs::write(dir.join("small.txt"), vec![0; 10_000]).expect("write");
        let dir = dir.canonicalize().expect("canonical");
        let options = ScanOptions {
            show_apparent_size: true,
            ..ScanOptions::default()
        };
        let mut viewer = Viewer::new(&dir, SizeKind::Apparent, 0);
        viewer.set_tree_view(true);
        viewer.resize(1000.0, 700.0);
        viewer.finish_scan(scan_into_tree(&dir, options).0);
        (dir, viewer)
    }

    /// Points in the list's row `index`: on its expander, and on its name.
    fn row(viewer: &Viewer, index: usize) -> ((f64, f64), (f64, f64)) {
        let list = viewer.layout.list.expect("a list");
        let y = list.y + ROW * (index as f64 + 0.5);
        ((list.x + 14.0, y), (list.x + 120.0, y))
    }

    const PLAIN: Mods = Mods {
        toggle: false,
        range: false,
    };

    #[test]
    fn a_double_click_is_two_in_the_same_place_and_soon() {
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut clicks = Clicks::default();
        assert!(!clicks.second(start, 100.0, 10.0));
        assert!(clicks.second(after(200), 102.0, 10.0));
        assert!(
            !clicks.second(after(300), 102.0, 10.0),
            "a third is a first"
        );
        // Two buttons' distance apart on a title bar: not a double click, which maximised.
        assert!(!clicks.second(after(400), 300.0, 10.0));
        assert!(!clicks.second(after(1000), 300.0, 10.0), "too late");
    }

    #[test]
    fn a_double_click_enters_a_folder_and_hands_back_a_file() {
        let (dir, mut viewer) = viewer("double");
        let ((ex, ey), (x, y)) = row(&viewer, 0);
        assert_eq!(viewer.press(ex, ey, PLAIN, false, &[]), Pressed::Done);
        assert_eq!(viewer.rows().len(), 3, "opened in place");
        viewer.press(ex, ey, PLAIN, true, &[]);
        assert_eq!(viewer.rows().len(), 3, "the double's second click left it");
        viewer.press(ex, ey, PLAIN, false, &[]);

        let toggle = Mods {
            toggle: true,
            range: false,
        };
        viewer.press(x, y, PLAIN, false, &[]);
        viewer.press(x, y, toggle, true, &[]);
        assert_eq!(viewer.depth(), 0, "a second click with Ctrl is a mark");

        let (_, (fx, fy)) = row(&viewer, 1);
        assert_eq!(viewer.press(fx, fy, PLAIN, true, &[]), Pressed::File);
        assert_eq!(viewer.press(x, y, PLAIN, true, &[]), Pressed::Done);
        assert_eq!(viewer.depth(), 1);

        let crumb = [(Rect::new(40.0, 0.0, 30.0, 30.0), 0)];
        assert_eq!(
            viewer.press(50.0, 10.0, PLAIN, false, &crumb),
            Pressed::Done
        );
        assert_eq!(viewer.depth(), 0);
        assert_eq!(
            viewer.press(5.0, 5.0, PLAIN, false, &[]),
            Pressed::OpenChooser
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_key_the_windows_share_does_what_the_docs_say() {
        let (dir, mut viewer) = viewer("keys");
        let mut press = |key, shift, command| viewer.key(key, shift, command);
        for (key, shift, command, asked) in [
            (
                Key::Delete,
                false,
                false,
                Asked::Remove { permanently: false },
            ),
            (
                Key::Delete,
                true,
                false,
                Asked::Remove { permanently: true },
            ),
            (
                Key::Char('d'),
                false,
                false,
                Asked::Remove { permanently: false },
            ),
            (
                Key::Char('D'),
                true,
                false,
                Asked::Remove { permanently: true },
            ),
            (
                Key::Char('c'),
                false,
                true,
                Asked::CopyPaths { absolute: false },
            ),
            (
                Key::Char('C'),
                true,
                true,
                Asked::CopyPaths { absolute: true },
            ),
            (Key::Char('c'), false, false, Asked::NotAKey),
            (Key::Char('d'), false, true, Asked::NotAKey),
            (Key::F5, false, false, Asked::Done),
        ] {
            assert_eq!(
                press(key, shift, command),
                asked,
                "{key:?} {shift} {command}"
            );
        }
        viewer.key(Key::Char('s'), false, false);
        assert!(!viewer.sidebar);
        viewer.key(Key::Char('s'), false, false);
        viewer.key(Key::Char('+'), false, false);
        assert_eq!(viewer.board.zoom_level, 1);
        viewer.key(Key::Char('_'), true, false);
        assert_eq!(viewer.board.zoom_level, 0);
        viewer.key(Key::Char('a'), false, false);
        assert!(!viewer.showing_apparent());
        viewer.key(Key::Tab, false, false);
        assert_eq!(viewer.focus(), Focus::Treemap);
        viewer.key(Key::Char('a'), false, true);
        assert_eq!(viewer.marked_count(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_wheel_scrolls_the_list_and_zooms_the_treemap() {
        let (dir, mut viewer) = viewer("wheel");
        let map = viewer.layout.treemap;
        assert!(viewer.wheel(true, map.x + 5.0, map.y + 5.0));
        assert_eq!(viewer.board.zoom_level, 1);
        let (_, (x, y)) = row(&viewer, 0);
        assert!(viewer.wheel(false, x, y));
        assert_eq!(viewer.board.zoom_level, 1);
        assert!(!viewer.wheel(true, 200.0, 5.0), "over the path bar");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_waits_for_the_scan_and_says_so() {
        let mut viewer = Viewer::new(::std::path::Path::new("/duscape-x"), SizeKind::Disk, 0);
        assert_eq!(viewer.removable().map(|files| files.len()), Ok(0));
        assert!(viewer.status().0.contains("until the scan has finished"));
    }
}
