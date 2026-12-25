//! The context menu every desktop viewer opens on a right-click: which items, in which order,
//! with which words, and which of them can be chosen. A viewer draws the entries with its own
//! toolkit (or by hand), adds its own key hints, and carries out the [`Action`] chosen; what the
//! menu offers is decided here, once, so the three windows offer the same.
//!
//! The menu is about what a command would act on: every marked entry, or else the row in hand —
//! [`Viewer::context_click`] has put the entry under the pointer there first.

use ::std::path::PathBuf;

use libduscape::DisplayCount;
use libduscape::tiles::FileType;

use crate::state::Viewer;

/// What a menu item does. The viewer carries it out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Go into the folder in hand, or open the file with its default app.
    Open,
    /// macOS's Quick Look.
    QuickLook,
    /// Show the targets in the file manager (Finder, Explorer…), selected.
    Reveal,
    /// Their paths, quoted for the shell, relative to the working directory where they can be
    /// ([`Viewer::copied_paths`]).
    CopyPath,
    /// Their paths, quoted for the shell, absolute.
    CopyFullPath,
    /// Their paths as they are, one a line: Finder's Copy as Pathname.
    CopyPathname,
    /// Scan the folder in hand again, or the folder holding the file in hand.
    Rescan,
    RescanAll,
    /// Move the targets to the Trash (the Recycle Bin), after asking.
    Trash,
    /// Delete the targets for good, after asking.
    Delete,
    /// About duscape: `libduscape::about`'s lines. Offered where the window has no other
    /// place for it ([`Platform::about`]).
    About,
    /// The licences in full, `libduscape::about::licenses`, in the system's text viewer.
    Licences,
}

/// A line of the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Item {
        action: Action,
        label: String,
        enabled: bool,
    },
    Separator,
}

impl Entry {
    /// The item's action, if it is an item that can be chosen.
    #[must_use]
    pub fn chosen(&self) -> Option<Action> {
        match self {
            Self::Item {
                action,
                enabled: true,
                ..
            } => Some(*action),
            _ => None,
        }
    }
}

/// What the viewer's platform can do beyond what every viewer does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    /// The file manager's name for [`Action::Reveal`]'s item: `Show in Finder`.
    pub reveal: &'static str,
    pub quick_look: bool,
    /// [`Action::CopyPathname`], Finder's plain path.
    pub pathname: bool,
    /// A Trash to move entries to; without one, deleting is for good.
    pub trash: bool,
    /// About and Licences in this menu, last, and as the whole menu when nothing is targeted:
    /// for a window with no menu bar or window menu to hold them (Linux). Windows has its window
    /// menu, macOS its app menu.
    pub about: bool,
}

impl Viewer {
    /// [`Action::Open`]: go into the folder in hand, or give the file in hand's path for the
    /// viewer to open with its default app. `None` when it went in, or nothing is in hand.
    pub fn open_in_hand(&mut self) -> Option<PathBuf> {
        if self.enter_selected() {
            return None;
        }
        // An entry of an archive is no file to open: the archive is.
        let target = libduscape::preview::Target::in_tree(&self.tree, &self.cursor_entry()?.path);
        target.on_disk().map(PathBuf::from)
    }

    /// What Show in the file manager (and Quick Look) acts on: [`Viewer::target_paths`], an
    /// archive's entry by its archive, which the file manager can select, each once.
    #[must_use]
    pub fn reveal_paths(&self) -> Vec<PathBuf> {
        self.resolve_paths(false)
    }

    /// Finder and Copy default to the current folder only when there was
    /// no target. A rejected archive member must never trigger the fallback.
    #[must_use]
    pub fn reveal_paths_or_folder(&self) -> Vec<PathBuf> {
        self.resolve_paths(true)
    }

    fn resolve_paths(&self, or_folder: bool) -> Vec<PathBuf> {
        // Inside an archive every mark resolves to the current folder's
        // backing file. Avoid copying thousands of marked paths on Ctrl+A.
        let mut rows = if !self.marked.is_empty()
            && self
                .tree
                .archive_depth(&self.tree.current_folder_names)
                .is_some()
        {
            vec![Vec::new()]
        } else {
            self.target_rows()
        };
        if or_folder && rows.is_empty() {
            // Resolve even this folder through the tree. It may itself be in a ZIP.
            rows.push(Vec::new());
        }
        let mut seen = ::std::collections::HashSet::new();
        let mut paths = Vec::new();
        for row in rows {
            let target = libduscape::preview::Target::in_tree(&self.tree, &row);
            if let Some(path) = target.first_on_disk(&mut seen) {
                paths.push(path.to_path_buf());
            }
        }
        paths
    }

    /// The context menu for what is targeted now: nothing when nothing is, the scan still
    /// running greys out what would change the tree.
    #[must_use]
    pub fn context_menu(&self, platform: &Platform) -> Vec<Entry> {
        // What the commands act on: a folder marked with rows inside it is one.
        let marked = self.marked_count();
        let in_hand = self.cursor_entry().map(|row| &row.entry);
        if marked == 0 && in_hand.is_none() {
            return if platform.about {
                about_items()
            } else {
                Vec::new()
            };
        }
        let many = (marked > 1).then(|| DisplayCount(marked as u64).to_string());
        let loaded = !self.scanning;
        let item = |action, label: String, enabled| Entry::Item {
            action,
            label,
            enabled,
        };
        let mut menu = vec![
            // One thing opens; several would be a window each.
            item(Action::Open, "Open".to_string(), many.is_none()),
        ];
        if platform.quick_look {
            menu.push(item(Action::QuickLook, "Quick Look".to_string(), true));
        }
        menu.push(item(Action::Reveal, platform.reveal.to_string(), true));
        menu.push(Entry::Separator);
        let (path, full) = match &many {
            Some(count) => (
                format!("Copy {count} Paths"),
                format!("Copy {count} Full Paths"),
            ),
            None => ("Copy Path".to_string(), "Copy Full Path".to_string()),
        };
        menu.push(item(Action::CopyPath, path, true));
        menu.push(item(Action::CopyFullPath, full, true));
        if platform.pathname {
            menu.push(item(
                Action::CopyPathname,
                "Copy as Pathname".to_string(),
                true,
            ));
        }
        menu.push(Entry::Separator);
        // The folder `rescan_selected` would scan: the one in hand, or the one holding the file.
        let rescan = match in_hand {
            Some(entry) if entry.file_type == FileType::Folder => "Rescan Folder",
            _ => "Rescan Enclosing Folder",
        };
        let can_rescan = self.can_rescan();
        menu.push(item(Action::Rescan, rescan.to_string(), can_rescan));
        menu.push(item(
            Action::RescanAll,
            "Rescan Everything".to_string(),
            can_rescan,
        ));
        menu.push(Entry::Separator);
        let what = match &many {
            Some(count) => format!(" {count} Items"),
            None => String::new(),
        };
        if platform.trash {
            menu.push(item(Action::Trash, format!("Move{what} to Trash"), loaded));
            menu.push(item(
                Action::Delete,
                format!("Delete{what} Immediately…"),
                loaded,
            ));
        } else {
            menu.push(item(Action::Delete, format!("Delete{what}…"), loaded));
        }
        if platform.about {
            menu.push(Entry::Separator);
            menu.extend(about_items());
        }
        menu
    }
}

/// About duscape… and Licences…, always there to choose.
fn about_items() -> Vec<Entry> {
    [
        (Action::About, "About duscape…"),
        (Action::Licences, "Licences…"),
    ]
    .into_iter()
    .map(|(action, label)| Entry::Item {
        action,
        label: label.to_string(),
        enabled: true,
    })
    .collect()
}

#[cfg(test)]
mod about_tests {
    use super::{Action, Entry, Platform};
    use crate::state::Viewer;

    fn platform(about: bool) -> Platform {
        Platform {
            reveal: "Show in File Manager",
            quick_look: false,
            pathname: false,
            trash: true,
            about,
        }
    }

    fn actions(entries: &[Entry]) -> Vec<Action> {
        entries.iter().filter_map(Entry::chosen).collect()
    }

    /// With nothing targeted the menu is About and Licences alone where the platform asks for
    /// them (the Linux window: no other place to hold them), and nothing where it does not.
    #[test]
    fn about_and_licences_are_the_menu_when_nothing_is_targeted() {
        // Nothing scanned yet, so nothing in hand or marked.
        let viewer = Viewer::new(
            &::std::env::temp_dir(),
            libduscape::model::SizeKind::Apparent,
            1,
        );
        assert_eq!(
            actions(&viewer.context_menu(&platform(true))),
            [Action::About, Action::Licences]
        );
        assert!(viewer.context_menu(&platform(false)).is_empty());
    }
}
