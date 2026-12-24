//! Fitting words into the room there is, where every window fits them alike: the breadcrumbs, and a
//! tile's label. A window measures with its own font and draws what comes back where it says.

use ::std::path::{MAIN_SEPARATOR, Path};

use libduscape::DisplaySize;
use libduscape::tiles::{FileType, Tile};

use crate::state::{LIST_PAD, Rect, Viewer};

/// The path bar's padding, and between the breadcrumbs and what is at its right.
const PAD: f64 = 12.0;
/// The least a tile's name may keep beside its size, in points.
const NAME_ROOM: f64 = 24.0;

/// What a piece of the breadcrumbs is, which says how it is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Crumb {
    Separator,
    /// The `…` in place of the folders hidden to fit.
    Hidden,
    /// A folder above the one shown: a way back up.
    Above,
    /// The folder shown.
    Shown,
}

/// The breadcrumbs laid out along the path bar.
#[derive(Debug, Default)]
pub struct Breadcrumbs {
    /// What to draw: the words, from where and how wide.
    pub pieces: Vec<(Crumb, String, f64, f64)>,
    /// Where a click goes back up, each with the depth it goes up to.
    pub clicks: Vec<(Rect, usize)>,
}

impl Viewer {
    /// The path bar less the free-space toggle at its right, while that is up.
    #[must_use]
    pub fn crumb_bar(&self) -> Rect {
        let mut bar = self.layout.path_bar;
        if self.free_toggle().is_some() {
            bar.w = (self.layout.free_toggle.x - bar.x).max(0.0);
        }
        bar
    }

    /// The breadcrumbs in `bar`, `taken` points at its right being for something else: the scan's
    /// root, called `root`, then each folder down to the one shown. When they do not fit, the
    /// ones nearest the root after it give way to `…`, never the one shown.
    pub fn breadcrumbs(
        &self,
        bar: Rect,
        taken: f64,
        root: String,
        measure: impl Fn(Crumb, &str) -> f64,
    ) -> Breadcrumbs {
        const SEPARATOR: &str = "  ›  ";
        const HIDDEN: &str = "…";
        let folders = &self.tree.current_folder_names;
        let last = folders.len();
        let names: Vec<(Crumb, String, f64)> = ::std::iter::once(root)
            .chain(
                folders
                    .iter()
                    .map(|name| name.to_string_lossy().into_owned()),
            )
            .enumerate()
            .map(|(depth, name)| {
                let kind = if depth == last {
                    Crumb::Shown
                } else {
                    Crumb::Above
                };
                let width = measure(kind, &name) + 1.0;
                (kind, name, width)
            })
            .collect();
        let separator = measure(Crumb::Separator, SEPARATOR);
        // A little over its width, as the names: a toolkit cuts what only just fits.
        let hidden = measure(Crumb::Hidden, HIDDEN) + 2.0;
        let room = (bar.w - taken - 3.0 * PAD).max(0.0);
        let total = |skip: usize| {
            let words: f64 = names[1.min(last)..]
                .iter()
                .skip(skip + usize::from(last == 0))
                .map(|(_, _, width)| separator + width)
                .sum();
            let gap = if skip > 0 { separator + hidden } else { 0.0 };
            names[0].2 + words + gap
        };
        let skip = (0..last).find(|&skip| total(skip) <= room);
        let skip = skip.unwrap_or(last.saturating_sub(1));

        let mut out = Breadcrumbs::default();
        let end = bar.x + PAD + room;
        let mut x = bar.x + PAD;
        // Nothing past the room, whatever does not fit even so.
        let mut put = |kind, text: String, width: f64| {
            let width = width.min((end - x).max(0.0));
            out.pieces.push((kind, text, x, width));
            x += width;
            x - width
        };
        for (depth, (kind, name, width)) in names.into_iter().enumerate() {
            if (2..=skip).contains(&depth) {
                continue;
            }
            if depth > 0 {
                put(Crumb::Separator, SEPARATOR.to_string(), separator);
            }
            if depth > 0 && depth <= skip {
                put(Crumb::Hidden, HIDDEN.to_string(), hidden);
                continue;
            }
            let left = put(kind, name, width);
            if kind == Crumb::Above {
                let click = Rect::new(left - 3.0, bar.y, width + 6.0, bar.h);
                out.clicks.push((click, depth));
            }
        }
        out
    }
}

/// `/home/me/Music` as `~/Music`.
#[must_use]
pub fn abbreviate_home(path: &Path) -> String {
    match crate::chooser::home()
        .and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf))
    {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// A tile's label: its name, and its size where there is room for one, each with where it goes.
#[derive(Debug, PartialEq)]
pub struct TileLabel {
    pub name: (String, Rect),
    pub size: Option<(String, Rect)>,
}

/// The label of `tile`, on `line` at its top. A folder's is that one line, its name (with its
/// separator) at the left and its size at the right, since its entries take the rest of the
/// tile; a file's name has the whole of it and its size goes `below`, when the tile has room for
/// that, since the name is the longer and the one to read. Beside a name, a size is left out
/// where the name would keep too little room. `measure` is asked for a size's width only where
/// it may go beside the name.
#[must_use]
pub fn tile_label(
    tile: &Tile,
    line: Rect,
    below: Option<Rect>,
    measure: impl Fn(&str) -> f64,
) -> TileLabel {
    let mut name = tile.name.to_string_lossy().into_owned();
    let size = DisplaySize(tile.size as f64).to_string();
    if tile.file_type == FileType::Folder {
        name.push(MAIN_SEPARATOR);
    } else if below.is_some() {
        return TileLabel {
            name: (name, line),
            size: below.map(|below| (size, below)),
        };
    }
    let width = measure(&size);
    let left = line.w - width - LIST_PAD;
    if left < NAME_ROOM {
        return TileLabel {
            name: (name, line),
            size: None,
        };
    }
    TileLabel {
        name: (name, Rect { w: left, ..line }),
        size: Some((
            size,
            Rect {
                x: line.right() - width,
                w: width,
                ..line
            },
        )),
    }
}

#[cfg(test)]
mod tests {
    use libduscape::model::SizeKind;

    use super::*;

    /// Ten points a character.
    fn measure(_: Crumb, text: &str) -> f64 {
        text.chars().count() as f64 * 10.0
    }

    fn viewer_in(folders: &[&str]) -> Viewer {
        let mut viewer = Viewer::new(Path::new("/data"), SizeKind::Disk, 0);
        viewer.tree.current_folder_names = folders.iter().map(Into::into).collect();
        viewer
    }

    fn words(crumbs: &Breadcrumbs) -> String {
        crumbs
            .pieces
            .iter()
            .map(|(_, text, ..)| text.trim())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn breadcrumbs_that_do_not_fit_hide_those_after_the_root_never_the_one_shown() {
        let viewer = viewer_in(&["alpha", "beta", "gamma"]);
        let fitted = |width| {
            let bar = Rect::new(30.0, 0.0, width, 30.0);
            let crumbs = viewer.breadcrumbs(bar, 50.0, "/data".to_string(), measure);
            for (_, text, x, w) in &crumbs.pieces {
                assert!(x + w <= bar.right() - 50.0, "{text} in {width}");
            }
            crumbs
        };
        let whole = fitted(600.0);
        assert_eq!(words(&whole), "/data › alpha › beta › gamma");
        let depths: Vec<usize> = whole.clicks.iter().map(|&(_, depth)| depth).collect();
        assert_eq!(depths, [0, 1, 2], "the one shown is no way up");
        assert_eq!(words(&fitted(400.0)), "/data › … › beta › gamma");
        assert_eq!(words(&fitted(350.0)), "/data › … › gamma");
        assert_eq!(
            words(&fitted(200.0)),
            "/data › … › gamma",
            "cut, still there"
        );

        let root = viewer_in(&[]);
        let bar = Rect::new(0.0, 0.0, 300.0, 30.0);
        let crumbs = root.breadcrumbs(bar, 0.0, "/data".to_string(), measure);
        assert_eq!(words(&crumbs), "/data");
        assert!(crumbs.clicks.is_empty());
    }

    #[test]
    fn a_size_goes_below_a_files_name_beside_a_folders_or_nowhere() {
        let tile = |file_type| Tile {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            name: "name".into(),
            size: 1024,
            descendants: None,
            percentage: 0.5,
            file_type,
        };
        let line = Rect::new(3.0, 0.0, 100.0, 18.0);
        let below = Rect::new(3.0, 40.0, 100.0, 14.0);
        let by_chars = |text: &str| text.len() as f64 * 6.0;
        let file = tile_label(&tile(FileType::File), line, Some(below), by_chars);
        assert_eq!(file.name, ("name".to_string(), line));
        assert_eq!(file.size, Some(("1.0K".to_string(), below)));
        let folder = tile_label(&tile(FileType::Folder), line, Some(below), by_chars);
        assert_eq!(folder.name.0, format!("name{MAIN_SEPARATOR}"));
        let size = folder.size.expect("room for it").1;
        assert_eq!((size.right(), size.y), (line.right(), line.y));
        assert_eq!(folder.name.1.right() + LIST_PAD, size.x);
        let narrow = Rect { w: 40.0, ..line };
        assert_eq!(
            tile_label(&tile(FileType::File), narrow, None, by_chars).size,
            None
        );
    }
}
