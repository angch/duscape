use ::ratatui::Frame;
use ::ratatui::Terminal;
use ::ratatui::backend::Backend;
use ::ratatui::layout::Rect;
use ::std::path::PathBuf;
use ::std::time::Duration;

use libduscape::FileTree;
use libduscape::tiles::{Area, Board, FileMetadata, Grid, Marks, Nested, Nesting, nest_with};

use crate::UiMode;
use crate::config::Keybinds;
use crate::preview::Preview;
use crate::state::UiEffects;
use crate::ui::grid::RectangleGrid;
use crate::ui::modals::{ConfirmBox, ErrorBox, MessageBox, PreparingBox, WarningBox};
use crate::ui::side_panel::{
    DEFAULT_CELL_PIXELS, FolderDetails, PreviewPanel, ScreenAreas, SidePanel, screen_areas,
};
use crate::ui::title::TitleLine;
use crate::ui::{BottomLine, TermTooSmall};

pub struct FolderInfo<'a> {
    pub path: &'a PathBuf,
    pub size: u128,
    pub num_descendants: u64,
}

/// Title metadata that comes from the app rather than the tree: which size the figures are, and how
/// long the scan took once it finished.
pub struct TitleStatus {
    pub apparent_size: bool,
    pub scan_duration: Option<Duration>,
    /// Small files the second pass has still to probe, while it runs.
    pub refining: Option<usize>,
}

/// What the app knows about the side panel that the tree does not: which panel has the keyboard,
/// which entry the list highlights, and the entry in hand for the status line.
pub struct PanelState<'a> {
    pub list_focused: bool,
    pub highlighted: Option<usize>,
    pub selected: Option<FileMetadata>,
    /// The entries in a multi-selection.
    pub marked: &'a Marks,
    /// What the preview below the list shows, and its caption.
    pub preview: Preview,
    pub caption: String,
}

/// Everything the frame needs from the app beyond the tree and the board.
pub struct ViewStatus<'a> {
    pub title: TitleStatus,
    pub panel: PanelState<'a>,
}

fn draw_modal(frame: &mut Frame, mode: &UiMode, keys: &Keybinds, deleting: bool) {
    let area = frame.area();
    match mode {
        UiMode::PreparingDelete(_) => frame.render_widget(PreparingBox(keys), area),
        UiMode::DeleteFiles { files, .. } => {
            frame.render_widget(MessageBox::new(files, deleting, keys), area);
        }
        UiMode::ErrorMessage(message) => frame.render_widget(ErrorBox::new(message, keys), area),
        UiMode::Exiting { .. } => frame.render_widget(ConfirmBox(keys), area),
        UiMode::WarningMessage => frame.render_widget(WarningBox::new(), area),
        UiMode::Loading | UiMode::Normal | UiMode::ScreenTooSmall => {}
    }
}

/// What a mode shows of the chrome every mode has — the title, the treemap and the bottom
/// line — beyond what the tree says: which of the title's and the bottom line's extras are on.
struct Chrome {
    /// The scan is running (or was, when the exit was asked for): its progress indicator in
    /// the title, its last path in the bottom line.
    scanning: bool,
    /// The space freed by the last delete flashes in the title.
    flashes_space: bool,
    /// What was copied flashes in the title.
    flashes_clipboard: bool,
    shows_zoom: bool,
}

impl Chrome {
    fn of(ui_mode: &UiMode) -> Self {
        Self {
            scanning: matches!(
                ui_mode,
                UiMode::Loading | UiMode::WarningMessage | UiMode::Exiting { app_loaded: false }
            ),
            flashes_space: matches!(
                ui_mode,
                UiMode::Normal | UiMode::ErrorMessage(_) | UiMode::Exiting { app_loaded: true }
            ),
            flashes_clipboard: matches!(ui_mode, UiMode::Loading | UiMode::Normal),
            shows_zoom: !matches!(ui_mode, UiMode::WarningMessage),
        }
    }
}

/// The list beside the treemap and, when there is room, the preview under it.
fn render_side_panel(
    f: &mut Frame,
    areas: &ScreenAreas,
    ui_mode: &UiMode,
    file_tree: &FileTree,
    board: &Board,
    panel_state: &PanelState,
    current: &FolderInfo,
) {
    let Some(panel) = areas.side_panel else {
        return;
    };
    let at_root = file_tree.current_folder_names.is_empty();
    let scanned = !matches!(
        ui_mode,
        UiMode::Loading | UiMode::Exiting { app_loaded: false }
    );
    let details = FolderDetails {
        path: current.path,
        size: current.size,
        descendants: current.num_descendants,
        scan_total: (!at_root).then_some(file_tree.get_total_size()),
        disk: file_tree
            .volume_used
            .zip(file_tree.outside_scan())
            .filter(|_| at_root && scanned),
        over: file_tree
            .counted_beyond_volume()
            .filter(|_| at_root && scanned),
    };
    f.render_widget(
        SidePanel::new(
            details,
            board.listing(),
            panel_state.highlighted,
            &board.tiles,
        )
        .focused(panel_state.list_focused)
        .marked(panel_state.marked),
        panel,
    );
    if let Some(preview) = areas.preview {
        f.render_widget(
            PreviewPanel::new(&panel_state.caption, &panel_state.preview),
            preview,
        );
    }
}

pub struct Display<B>
where
    B: Backend,
{
    terminal: Terminal<B>,
    /// Use the size we drew at for hit testing until the next frame, even if the
    /// backend has already reported a resize.
    frame_size: Rect,
    /// The terminal's cell size in pixels, from the last frame; it sizes the 16:9 preview.
    cell_pixels: (u16, u16),
    /// The treemap nested inside the board's folder tiles, and the board's layout it was
    /// made for: laid out again only when the board is, not on every frame.
    nested: Option<(u64, Nested)>,
}

/// The nesting in character cells: a folder's name on the row under its top border, and its
/// entries' tiles from the row after as a block of their own inside the folder's border (a
/// margin of one cell), so each level reads as a box within a box.
pub(crate) const NESTING: Nesting = Nesting {
    max_depth: 64,
    label_rows: 2,
    margin: 1,
    max_tiles: 100_000,
    grid: Grid::TERMINAL,
    dust: false,
    deadline: None,
    dust_deadline: None,
    room_cap: usize::MAX,
};

/// The nesting for `board`'s tiles of `file_tree`'s current folder, from `cache` while the
/// board's layout is the one it was made for.
fn nesting<'a>(
    cache: &'a mut Option<(u64, Nested)>,
    file_tree: &FileTree,
    board: &Board,
) -> &'a Nested {
    if cache
        .as_ref()
        .is_none_or(|(generation, _)| *generation != board.generation())
    {
        let nested = nest_with(
            file_tree.get_current_folder(),
            &board.tiles,
            file_tree.shown,
            &NESTING,
            &mut |_| {},
        );
        *cache = Some((board.generation(), nested));
    }
    &cache.as_ref().expect("filled above").1
}

impl<B> Display<B>
where
    B: Backend,
{
    pub fn new(terminal_backend: B) -> Self {
        let mut terminal = Terminal::new(terminal_backend).expect("failed to create terminal");
        terminal.clear().expect("failed to clear terminal");
        terminal.hide_cursor().expect("failed to hide cursor");
        Self {
            frame_size: terminal.get_frame().area(),
            terminal,
            cell_pixels: DEFAULT_CELL_PIXELS,
            nested: None,
        }
    }
    /// The cell size in pixels, as the system reports it, else as the terminal said when asked,
    /// else the usual 1:2.
    fn measure_cell_pixels(&mut self) -> (u16, u16) {
        match self.terminal.backend_mut().window_size() {
            Ok(size)
                if size.pixels.width > 0
                    && size.pixels.height > 0
                    && size.columns_rows.width > 0
                    && size.columns_rows.height > 0 =>
            {
                (
                    (size.pixels.width / size.columns_rows.width).max(1),
                    (size.pixels.height / size.columns_rows.height).max(1),
                )
            }
            _ => crate::preview::queried_cell_pixels().unwrap_or(DEFAULT_CELL_PIXELS),
        }
    }
    pub fn cell_pixels(&self) -> (u16, u16) {
        self.cell_pixels
    }
    /// Lay out the board before resolving the selection for the list, preview
    /// and status line. A resize may have taken away the selected tile.
    pub fn prepare_frame(&mut self, board: &mut Board) -> bool {
        let size = self.terminal.size().expect("could not get terminal size");
        let previous = self.frame_size;
        self.frame_size = Rect::new(0, 0, size.width, size.height);
        self.cell_pixels = self.measure_cell_pixels();
        let grid = self.areas().grid;
        board.change_area(&Area {
            x: grid.x,
            y: grid.y,
            width: grid.width,
            height: grid.height,
        });
        self.frame_size != previous
    }
    pub fn areas(&self) -> ScreenAreas {
        screen_areas(self.frame_size, self.cell_pixels)
    }
    pub fn size(&self) -> Rect {
        self.frame_size
    }
    /// Return false if the terminal resized again between layout and drawing.
    pub fn render(
        &mut self,
        file_tree: &FileTree,
        board: &Board,
        ui_mode: &UiMode,
        ui_effects: &UiEffects,
        keybinds: &Keybinds,
        status: ViewStatus,
    ) -> bool {
        let ViewStatus {
            title:
                TitleStatus {
                    apparent_size,
                    scan_duration,
                    refining,
                },
            panel: panel_state,
        } = status;
        let clipboard_flash = ui_effects.clipboard_flash_at(::std::time::Instant::now());
        let areas = self.areas();
        let mut resized = false;
        let cache = &mut self.nested;
        self.terminal
            .draw(|f| {
                let full_screen = f.area();
                if full_screen != self.frame_size {
                    resized = true;
                    return;
                }
                if matches!(ui_mode, UiMode::ScreenTooSmall) {
                    f.render_widget(TermTooSmall::new(), full_screen);
                    return;
                }
                let current_path = file_tree.get_current_path();
                let current = FolderInfo {
                    path: &current_path,
                    size: file_tree.get_current_folder_size(),
                    num_descendants: file_tree.get_current_folder().num_descendants,
                };
                let base = FolderInfo {
                    path: &file_tree.path_in_filesystem,
                    size: file_tree.get_total_size(),
                    num_descendants: file_tree.get_total_descendants(),
                };
                let chrome = Chrome::of(ui_mode);
                render_side_panel(f, &areas, ui_mode, file_tree, board, &panel_state, &current);
                let mut title =
                    TitleLine::new(base, current, file_tree.space_freed.get(file_tree.shown))
                        .apparent_size(apparent_size)
                        .scan_duration(scan_duration)
                        .refining(refining)
                        .path_error(ui_effects.current_path_is_red)
                        .read_errors(file_tree.failed_to_read)
                        .volume_usage(file_tree.volume_used.zip(file_tree.outside_scan()));
                if chrome.scanning {
                    title = title
                        .progress_indicator(ui_effects.loading_progress_indicator)
                        .show_loading();
                }
                if chrome.flashes_space {
                    title = title.flash_space(ui_effects.flash_space_freed);
                }
                if chrome.flashes_clipboard {
                    title = title.clipboard_flash(clipboard_flash);
                }
                if chrome.shows_zoom {
                    title = title.zoom_level(board.zoom_level);
                }
                f.render_widget(title, areas.title);
                let nested = nesting(cache, file_tree, board);
                f.render_widget(
                    RectangleGrid::new(
                        &board.tiles,
                        board.unrenderable_tile_coordinates,
                        board.selected_index,
                    )
                    .marked(panel_state.marked)
                    .focused(!panel_state.list_focused)
                    .nested(nested, &NESTING)
                    .scanning(chrome.scanning),
                    areas.grid,
                );
                let mut bottom = BottomLine::new(keybinds, ui_effects)
                    .currently_selected(panel_state.selected.as_ref())
                    .switch_panel_hint(areas.side_panel.is_some());
                if chrome.scanning {
                    bottom = bottom
                        .last_read_path(ui_effects.last_read_path.as_ref())
                        .scanning();
                }
                f.render_widget(bottom, areas.bottom);
                draw_modal(f, ui_mode, keybinds, ui_effects.deletion_in_progress);
            })
            .expect("failed to draw");
        !resized
    }
    pub fn clear(&mut self) {
        self.terminal.clear().expect("failed to clear terminal");
        self.terminal.show_cursor().expect("failed to show cursor");
    }
}

#[cfg(test)]
impl Display<::ratatui::backend::TestBackend> {
    pub fn resize(&mut self, width: u16, height: u16) {
        self.terminal.backend_mut().resize(width, height);
    }

    /// The last frame drawn, as text, one line per row.
    pub fn screen_text(&self) -> Vec<String> {
        let buffer = self.terminal.backend().buffer();
        let area = buffer.area;
        (area.y..area.y + area.height)
            .map(|y| {
                (area.x..area.x + area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect()
            })
            .collect()
    }
}
