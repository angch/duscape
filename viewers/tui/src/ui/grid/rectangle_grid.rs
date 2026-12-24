use ::ratatui::buffer::Buffer;
use ::ratatui::layout::Rect;
use ::ratatui::style::{Color, Style};
use ::ratatui::widgets::Widget;

use crate::ui::grid::{
    draw_folder_header_on_grid, draw_rect_on_grid, draw_tile_text_on_grid, frame_on_grid,
};
use libduscape::tiles::{Area, Marks, Nested, Nesting, Tile};

/// The mark filling the "small files" corner: a small box one cell wide in every terminal.
/// `□` is East Asian "ambiguous" width, drawn two cells wide by many terminals, which pushed
/// the rest of the row out; `▫` is "neutral", and shown as text, not an emoji, unless asked.
pub(crate) const SMALL_FILE: &str = "▫";

/// The "small files" corner: a box filled with [`SMALL_FILE`]s in the terminal's own colours, one a
/// cell. Drawn over what is there: pulled in from the edge to stay visible, the corner can lie
/// over the last tile's cells.
fn draw_small_files_rect_on_grid(buf: &mut Buffer, rect: Rect) {
    for x in rect.x + 1..rect.x + rect.width {
        for y in rect.y + 1..rect.y + rect.height {
            buf[(x, y)].set_symbol(SMALL_FILE).set_style(Style::reset());
        }
    }
    draw_rect_on_grid(buf, (rect.x, rect.y), (rect.width, rect.height));
}

/// A folder with nothing to draw: empty — or, while the scan runs, not read yet, or read but
/// holding only files, which the outline does not carry: either way it is being scanned, and
/// what it holds shows as the walk reaches it and when the scan ends.
fn draw_empty_folder(buf: &mut Buffer, area: Rect, scanning: bool) {
    for x in area.x + 1..area.x + area.width {
        for y in area.y + 1..area.y + area.height {
            let cell = &mut buf[(x, y)];
            cell.set_symbol("█");
            cell.set_style(Style::default().bg(Color::White).fg(Color::Black));
        }
    }
    let empty_folder_line = if scanning {
        "Scanning this folder…"
    } else {
        "Folder is empty"
    };
    let text_length = empty_folder_line.chars().count();
    let text_style = Style::default();
    let text_start_position =
        (f64::from(area.width - text_length as u16) / 2.0).ceil() as u16 + area.x;
    buf.set_string(
        text_start_position,
        (area.height / 2) + area.y - 1,
        empty_folder_line,
        text_style,
    );
    draw_rect_on_grid(buf, (area.x, area.y), (area.width, area.height));
}

/// Whether every cell `draw_rect_on_grid` will touch for this tile is inside the buffer.
///
/// The borders are drawn *on* `x + width` and `y + height`, so those are the last cells used and
/// have to be addressable, not just the interior.
fn fits(buf: &Buffer, tile: &Tile) -> bool {
    let area = buf.area();
    u32::from(tile.x) + u32::from(tile.width) < u32::from(area.x) + u32::from(area.width)
        && u32::from(tile.y) + u32::from(tile.height) < u32::from(area.y) + u32::from(area.height)
}

/// The nesting, parents before children so each is drawn over its folder; then each folder's
/// own "small files" corner, as the board's is drawn.
fn draw_nested(buf: &mut Buffer, nested: &Nested, nesting: &Nesting) {
    for tile in &nested.tiles {
        if !fits(buf, &tile.tile) {
            continue;
        }
        if tile.inside.is_some() {
            // A folder too short for its header row has its entries right under its border:
            // a header there would be drawn over, and leave its colour on their borders.
            if nesting.labelled(&tile.tile) {
                draw_folder_header_on_grid(buf, &tile.tile, false, false, false);
            }
        } else {
            draw_tile_text_on_grid(buf, &tile.tile, false, false, false);
        }
        let t = &tile.tile;
        draw_rect_on_grid(buf, (t.x, t.y), (t.width, t.height));
    }
    let insides = nested.tops.iter().flatten();
    for inside in insides.chain(nested.tiles.iter().filter_map(|tile| tile.inside.as_ref())) {
        let Area {
            x,
            y,
            width,
            height,
        } = inside.corner;
        let corner = Rect {
            x,
            y,
            width,
            height,
        };
        let area = buf.area();
        if width > 0
            && height > 0
            && x + width < area.x + area.width
            && y + height < area.y + area.height
        {
            draw_small_files_rect_on_grid(buf, corner);
        }
    }
}

#[derive(Clone)]
pub struct RectangleGrid<'a> {
    rectangles: &'a [Tile],
    small_files_coordinates: Option<(u16, u16)>,
    selected_rect_index: Option<usize>,
    /// Names of the entries in a multi-selection, drawn marked.
    marked: Option<&'a Marks>,
    /// Whether the treemap has the keyboard: the tile in hand is a bar in its colour, else only
    /// marked out, as the list's row is ([`crate::ui::highlight::highlight`]).
    focused: bool,
    /// The tiles inside the folder tiles, drawn in them, and the nesting that laid them out.
    nested: Option<(&'a Nested, &'a Nesting)>,
    /// Whether the first scan is still running: a folder with nothing to draw is being
    /// scanned, not empty.
    scanning: bool,
}

impl<'a> RectangleGrid<'a> {
    pub fn new(
        rectangles: &'a [Tile],
        small_files_coordinates: Option<(u16, u16)>,
        selected_rect_index: Option<usize>,
    ) -> Self {
        RectangleGrid {
            rectangles,
            small_files_coordinates,
            selected_rect_index,
            marked: None,
            focused: true,
            nested: None,
            scanning: false,
        }
    }
    /// Whether the first scan is still running (it is not unless told).
    pub fn scanning(mut self, scanning: bool) -> Self {
        self.scanning = scanning;
        self
    }
    /// Whether the treemap has the keyboard (it does unless told).
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }
    /// Draw `nested`, the nesting of these tiles by `nesting`, inside them.
    pub fn nested(mut self, nested: &'a Nested, nesting: &'a Nesting) -> Self {
        self.nested = Some((nested, nesting));
        self
    }
    pub fn marked(mut self, marked: &'a Marks) -> Self {
        self.marked = Some(marked);
        self
    }
}

impl<'a> Widget for RectangleGrid<'a> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        // Every selected or marked tile, framed in its colour once all else is drawn: the same
        // look for a file, a folder, and a folder holding its entries (filled only around them).
        let mut framed = Vec::new();
        if self.rectangles.is_empty() {
            draw_empty_folder(buf, area, self.scanning);
        } else {
            for (index, tile) in self.rectangles.iter().enumerate() {
                // Everything below indexes the buffer directly, so a tile reaching past the edge
                // takes the whole app down rather than drawing wrong. The layout is float
                // arithmetic over sizes that do not have to add up — shared blocks make a folder
                // smaller than its contents — so treat "this tile does not fit" as a thing that
                // can happen and skip it, not as an invariant worth crashing over.
                if !fits(buf, tile) {
                    continue;
                }
                let selected = if let Some(selected_rect_index) = self.selected_rect_index {
                    index == selected_rect_index
                } else {
                    false
                };
                let marked = self
                    .marked
                    .is_some_and(|marks| marks.contains_name(&tile.name));
                let holds = self
                    .nested
                    .filter(|(nested, _)| nested.tops.get(index).is_some_and(Option::is_some));
                if let Some((_, nesting)) = holds {
                    if nesting.labelled(tile) {
                        draw_folder_header_on_grid(buf, tile, selected, marked, self.focused);
                    }
                } else {
                    draw_tile_text_on_grid(buf, tile, selected, marked, self.focused);
                }
                if selected || marked {
                    framed.push((tile, selected, marked));
                }
                draw_rect_on_grid(buf, (tile.x, tile.y), (tile.width, tile.height));
            }
            if let Some((nested, nesting)) = self.nested {
                draw_nested(buf, nested, nesting);
            }
        }
        if let Some(coords) = self.small_files_coordinates {
            let (x, y) = coords;
            let width = (area.x + area.width) - x;
            let height = (area.y + area.height) - y;
            let small_files_rect = Rect {
                x,
                y,
                width,
                height,
            };
            draw_small_files_rect_on_grid(buf, small_files_rect);
        }
        for (tile, selected, marked) in framed {
            frame_on_grid(buf, tile, selected, marked, self.focused);
        }
    }
}
