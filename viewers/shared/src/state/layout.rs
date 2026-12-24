//! Desktop panel geometry and conversion between treemap cells and window points.

use libduscape::tiles::{Inside, Tile};

/// A layout cell, in points. The treemap lays tiles out in cells 2.5 times taller than wide (its
/// `HEIGHT_WIDTH_RATIO`: a terminal's cell), so cells this shape come out as square-looking
/// tiles, and its 8×3-cell minimum tile becomes about 19×18 points.
pub const CELL_W: f64 = 2.4;
pub const CELL_H: f64 = 6.0;
/// Most cells the treemap has either way; past that a cell is more than a pixel.
const MAX_CELLS: f64 = 4096.0;
/// The breadcrumb bar across the top, and the status bar across the bottom.
pub const PATH_BAR: f64 = 30.0;
/// The button at the path bar's left that opens the chooser (what else to scan): a square.
pub const CHOOSER_BUTTON: f64 = PATH_BAR;
/// The width of the free-space toggle at the path bar's right ([`Layout::free_toggle`]).
pub const FREE_TOGGLE: f64 = 120.0;
pub const STATUS_BAR: f64 = 24.0;
/// One row of the list.
pub const ROW: f64 = 22.0;
/// The list's left padding, a level of indentation in the tree view, and the expander's column.
pub const LIST_PAD: f64 = 6.0;
pub const ROW_INDENT: f64 = 14.0;
pub const EXPANDER: f64 = 16.0;
/// The side panel is shown only in a window at least this wide, so the treemap keeps room.
const SIDEBAR_MIN_WIDTH: f64 = 640.0;
/// Below this height the side panel is all list, with no room for the entry's details.
const INFO_MIN_HEIGHT: f64 = 320.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(&self) -> f64 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn inset(&self, dx: f64, dy: f64) -> Self {
        Self::new(
            self.x + dx,
            self.y + dy,
            (self.w - 2.0 * dx).max(0.0),
            (self.h - 2.0 * dy).max(0.0),
        )
    }
}

/// What was drawn under a point, of `parts` as last painted: a breadcrumb, a button, a row.
pub fn part_at<T: Copy>(parts: &[(Rect, T)], x: f64, y: f64) -> Option<T> {
    parts
        .iter()
        .find(|(rect, _)| rect.contains(x, y))
        .map(|&(_, part)| part)
}

/// Where each part of the window is, in points from the top left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Layout {
    pub bounds: Rect,
    /// At the path bar's left: the button that opens the chooser over the scan.
    pub chooser_button: Rect,
    /// The breadcrumbs, from the button to the right edge.
    pub path_bar: Rect,
    /// At the path bar's right end, over it: the toggle for the volume's free space
    /// ([`super::Viewer::free_toggle`]), drawn there only while the root of a volume is shown — a
    /// painter then keeps the breadcrumbs and the size out from under it.
    pub free_toggle: Rect,
    /// The list of the folder's entries, when the window is wide enough for a side panel.
    pub list: Option<Rect>,
    /// Under the list: the entry in hand, and its preview.
    pub info: Option<Rect>,
    pub treemap: Rect,
    pub status: Rect,
    /// The treemap's size in layout cells.
    pub cols: u16,
    pub rows: u16,
}

impl Layout {
    pub fn new(width: f64, height: f64, sidebar: bool) -> Self {
        Self::with_top(width, height, sidebar, 0.0)
    }

    /// A layout that leaves the top `top` points to the viewer — a title bar it draws itself,
    /// where the windowing system draws none (Wayland without server-side decorations).
    pub fn with_top(width: f64, height: f64, sidebar: bool, top: f64) -> Self {
        Self::with_cells(width, height, sidebar, top, None)
    }

    /// A layout whose treemap is in square cells of one pixel at `pixel_scale` pixels per
    /// point (fewer, if the treemap would be more than `MAX_CELLS` of them), or in the
    /// terminal-shaped `CELL_W`×`CELL_H` cells without one.
    pub fn with_cells(
        width: f64,
        height: f64,
        sidebar: bool,
        top: f64,
        pixel_scale: Option<f64>,
    ) -> Self {
        let width = width.max(0.0);
        let height = height.max(0.0);
        let top = top.clamp(0.0, height);
        let body = Rect::new(
            0.0,
            top + PATH_BAR,
            width,
            (height - top - PATH_BAR - STATUS_BAR).max(0.0),
        );
        let (list, info, treemap) = if sidebar && width >= SIDEBAR_MIN_WIDTH {
            let panel = (width / 3.0).clamp(240.0, 420.0);
            let info_h = if body.h >= INFO_MIN_HEIGHT {
                (body.h * 0.4).round()
            } else {
                0.0
            };
            let list = Rect::new(0.0, body.y, panel, body.h - info_h);
            let info = (info_h > 0.0).then(|| Rect::new(0.0, list.bottom(), panel, info_h));
            // One point for the line between the panel and the treemap.
            let treemap = Rect::new(panel + 1.0, body.y, width - panel - 1.0, body.h);
            (Some(list), info, treemap)
        } else {
            (None, None, body)
        };
        let cells = |points: f64, cell: f64| (points / cell).floor().clamp(1.0, MAX_CELLS) as u16;
        let (cell_w, cell_h) = match pixel_scale {
            Some(scale) => {
                let cell = (1.0 / scale)
                    .max(treemap.w / MAX_CELLS)
                    .max(treemap.h / MAX_CELLS);
                (cell, cell)
            }
            None => (CELL_W, CELL_H),
        };
        Self {
            bounds: Rect::new(0.0, 0.0, width, height),
            chooser_button: Rect::new(0.0, top, CHOOSER_BUTTON.min(width), PATH_BAR),
            path_bar: Rect::new(
                CHOOSER_BUTTON.min(width),
                top,
                (width - CHOOSER_BUTTON).max(0.0),
                PATH_BAR,
            ),
            free_toggle: Rect::new(
                (width - FREE_TOGGLE).max(CHOOSER_BUTTON.min(width)),
                top,
                FREE_TOGGLE.min((width - CHOOSER_BUTTON).max(0.0)),
                PATH_BAR,
            ),
            list,
            info,
            treemap,
            status: Rect::new(0.0, (height - STATUS_BAR).max(0.0), width, STATUS_BAR),
            cols: cells(treemap.w, cell_w),
            rows: cells(treemap.h, cell_h),
        }
    }

    /// A span of layout cells in points. The cells are stretched to fill the treemap exactly, so
    /// the tiles meet its edges whatever the window's size.
    pub fn cells_to_rect(&self, x: u16, y: u16, width: u16, height: u16) -> Rect {
        let sx = self.treemap.w / f64::from(self.cols);
        let sy = self.treemap.h / f64::from(self.rows);
        Rect::new(
            self.treemap.x + f64::from(x) * sx,
            self.treemap.y + f64::from(y) * sy,
            f64::from(width) * sx,
            f64::from(height) * sy,
        )
    }

    /// The parts of `tile` to fill, in points within `clip` (the tile, or it inset): the whole
    /// of it, or where entries were laid out in it (`inside`) only around what they cover,
    /// since they are drawn over the rest — filled whole, each level painted its parent's
    /// area again.
    pub fn fill_parts(
        &self,
        tile: &Tile,
        inside: Option<&Inside>,
        clip: Rect,
    ) -> impl Iterator<Item = Rect> + '_ {
        let parts = inside.map(|inside| inside.around(&tile.area()));
        let whole = parts.is_none().then_some(clip);
        parts
            .into_iter()
            .flatten()
            .filter(|part| part.width > 0 && part.height > 0)
            .map(move |part| {
                let part = self.cells_to_rect(part.x, part.y, part.width, part.height);
                let (x, y) = (part.x.max(clip.x), part.y.max(clip.y));
                let (right, bottom) = (
                    part.right().min(clip.right()),
                    part.bottom().min(clip.bottom()),
                );
                Rect::new(x, y, (right - x).max(0.0), (bottom - y).max(0.0))
            })
            .chain(whole)
    }

    /// The layout cell under a point in the treemap.
    pub fn cell_at(&self, x: f64, y: f64) -> Option<(u16, u16)> {
        if !self.treemap.contains(x, y) {
            return None;
        }
        let sx = self.treemap.w / f64::from(self.cols);
        let sy = self.treemap.h / f64::from(self.rows);
        Some((
            ((x - self.treemap.x) / sx) as u16,
            ((y - self.treemap.y) / sy) as u16,
        ))
    }

    /// How many whole rows the list shows.
    pub fn list_rows(&self) -> usize {
        self.list.map_or(0, |list| (list.h / ROW).floor() as usize)
    }
}
