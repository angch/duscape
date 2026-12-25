use ::ratatui::backend::Backend;
use ::std::ffi::{OsStr, OsString};
use ::std::fmt::Write as _;
use ::std::mem::ManuallyDrop;
use ::std::path::PathBuf;
use ::std::sync::mpsc::{Receiver, SyncSender};
use ::std::time::{Duration, Instant};

use ::std::sync::Arc;
use ::std::sync::atomic::{AtomicBool, Ordering};

use libduscape::delete::Tally;
use libduscape::format::{DisplayCount, copied_path, printable};
use libduscape::model::SizeKind;
use libduscape::preview::Target;
use libduscape::tiles::{Board, Direction, FileMetadata, Marks, swept};
use libduscape::{FileOrFolder, FileToDelete, FileTree, Folder};
use ratatui::crossterm::event::MouseButton;

use crate::Event;
use crate::clipboard::{Clipboard, SystemClipboard};
use crate::config::Keybinds;
use crate::messages::{Instruction, handle_instructions};
use crate::preview::{
    Graphics, NoGraphics, Pictures, Placement, Preview, Previewer, Request, placement_in,
};
use crate::state::UiEffects;
use crate::ui::side_panel::{self, picture_area};
use crate::ui::{Display, Strip};
use duscape_scan::Focus as ScanFocus;
use duscape_scan::rescan::{Refiner, Rescanner, Rescans};

mod scan;

/// Which panel the arrow keys, Enter, Esc and delete act on: the list beside the treemap, or the
/// treemap itself. It follows the last click, Tab, and Left off the treemap's left edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Focus {
    Treemap,
    #[default]
    List,
}

/// A jump through the list, from the keys that move by more than a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListJump {
    PageUp,
    PageDown,
    Home,
    End,
}

enum ListCursor {
    Top,
    Named(OsString),
    /// A different kind of entry now has the same path. Wait for a new choice.
    Cleared,
}

#[derive(Clone)]
pub enum UiMode {
    Loading,
    Normal,
    ScreenTooSmall,
    /// The worker checks the selection before it can be confirmed. The flag also identifies
    /// its reply if a new request starts before the previous one has stopped.
    PreparingDelete(Arc<AtomicBool>),
    /// Asking to delete these: the marked entries, or the one in hand.
    DeleteFiles {
        files: Arc<[FileToDelete]>,
        /// Only a key received after the first completed draw may answer this question.
        presented_at: Option<Instant>,
    },
    ErrorMessage(String),
    Exiting {
        app_loaded: bool,
    },
    WarningMessage,
}

pub struct PreparedDelete {
    cancelled: Arc<AtomicBool>,
    result: Result<Arc<[FileToDelete]>, String>,
}

pub struct App<B>
where
    B: Backend,
{
    pub is_running: bool,
    pub loaded: bool,
    pub ui_mode: UiMode,
    board: Board,
    // The live tree is reclaimed by the OS at exit, avoiding a recursive drop on the UI thread.
    file_tree: ManuallyDrop<FileTree>,
    display: Display<B>,
    event_sender: SyncSender<Event>,
    ui_effects: UiEffects,
    pub keybinds: Keybinds,
    /// Sizes are shown as the logical length rather than on-disk usage. Passed to the title so the
    /// reader knows which they see; the scan itself decides the figures.
    show_apparent_size: bool,
    /// When the app was created — a stand-in for the scan's start, which begins moments later — and
    /// how long the scan took once it completed. The title shows the elapsed time when done.
    scan_start: Instant,
    scan_duration: Option<Duration>,
    /// Double clicks must land on the same row or the same tile. Use the time
    /// the input thread saw the press, even if drawing delayed both clicks.
    last_click: Option<(MouseButton, Focus, OsString, Instant, u64)>,
    /// Which panel the keyboard is on. Only [`Focus::List`] while the side panel is showing.
    focus: Focus,
    /// The list's highlighted entry, by name: the list re-sorts as a scan adds to it, and a
    /// position would then point at another entry. Kept by name for the same reason as clicks.
    list_cursor: ListCursor,
    /// A multi-selection, in the order its entries were added: made with Ctrl+click and
    /// Shift+Up/Down, and copied to the clipboard as it changes. Each mark is a path of one name,
    /// an entry of the folder shown.
    marked: Marks,
    /// Whether the entry in hand was chosen — by a plain click, arrow or jump — rather than put
    /// there by the app (the top row of a folder just entered, the neighbour of what was just
    /// deleted). Only a chosen entry is swept into a selection begun with Ctrl+click, so a
    /// selection, and a deletion made from it, never takes in something nobody picked.
    cursor_chosen: bool,
    /// A Shift+Up/Down range in progress: where it started, and what was marked before it.
    /// Reversing direction shrinks the range back towards the anchor, leaving the rest alone.
    mark_range: Option<(OsString, Vec<Vec<OsString>>)>,
    /// The thread that reads files for the preview, once started; without one nothing is read.
    previewer: Option<Previewer>,
    /// How pictures are shown, and what draws them when the terminal does.
    pictures: Pictures,
    graphics: Box<dyn Graphics>,
    /// What the preview was last asked for — the file, the picture area and the cell size — so
    /// it is asked again only when one of them changes.
    preview_key: Option<PreviewKey>,
    /// Counts requests, so an answer to one the selection has since moved past is dropped.
    preview_generation: u64,
    preview: Preview,
    /// Where copied paths go: the system clipboard, or a recorder in tests.
    clipboard: Box<dyn Clipboard>,
    /// The directory duscape was started from, resolved, which copied relative paths start
    /// from. `None` when it cannot be known (it was deleted); relative copies are absolute then.
    working_dir: Option<PathBuf>,
    /// What starts rescans; without one, `r` and `R` do nothing.
    rescanner: Option<Rescanner>,
    /// Rescans under way, oldest first.
    rescans: Rescans,
    /// The last key or mouse press. The help line rests at least [`crate::ui::REST`] from it.
    last_input: Instant,
    /// Set while the help line slides, for the ticker thread to tick at frame rate.
    ticker_fast: Arc<AtomicBool>,
    /// What runs the second pass over small files; without one there is none.
    refiner: Option<Refiner>,
    /// The folder shown, for whatever is still reading the disk: the scan (the walk reads
    /// toward it first, the outline sends what is under it whole) and the second pass.
    scan_focus: ScanFocus,
}

/// Two clicks on one tile within this long are a double click. Terminals pass on presses without
/// the desktop's own double-click setting, so this is the common default.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// How long the title shows what was just copied to the clipboard.
const CLIPBOARD_FLASH: Duration = Duration::from_secs(2);

/// What a preview was asked for: the file, the picture area in cells, and the cell size in pixels.
type PreviewKey = (Target, (u16, u16), (u16, u16));

impl<B> App<B>
where
    B: Backend,
{
    pub fn new(
        terminal_backend: B,
        path_in_filesystem: PathBuf,
        event_sender: SyncSender<Event>,
        keybinds: Keybinds,
        show_apparent_size: bool,
    ) -> Self {
        let display = Display::new(terminal_backend);
        let shown = if show_apparent_size {
            SizeKind::Apparent
        } else {
            SizeKind::Disk
        };
        let mut board = Board::new(&Folder::new(&path_in_filesystem));
        board.show(shown);
        let base_folder = Folder::new(&path_in_filesystem);
        let mut file_tree = ManuallyDrop::new(FileTree::new(base_folder, path_in_filesystem));
        file_tree.shown = shown;
        let ui_effects = UiEffects::new();
        Self {
            is_running: true,
            loaded: false,
            board,
            file_tree,
            display,
            ui_mode: UiMode::Loading,
            event_sender,
            ui_effects,
            keybinds,
            show_apparent_size,
            scan_start: Instant::now(),
            scan_duration: None,
            last_click: None,
            focus: Focus::List,
            list_cursor: ListCursor::Top,
            marked: Marks::default(),
            cursor_chosen: false,
            mark_range: None,
            previewer: None,
            pictures: Pictures::Described,
            graphics: Box::new(NoGraphics),
            preview_key: None,
            preview_generation: 0,
            preview: Preview::None,
            clipboard: Box::new(SystemClipboard),
            // Resolved like the scan root, so that `..` counts real directories on both sides.
            working_dir: ::std::env::current_dir()
                .and_then(|dir| dir.canonicalize())
                .ok(),
            rescanner: None,
            rescans: Rescans::default(),
            last_input: Instant::now(),
            ticker_fast: Arc::new(AtomicBool::new(false)),
            refiner: None,
            scan_focus: ScanFocus::new(),
        }
    }
    /// Start previewing files: `previewer` reads them, and pictures are shown as `pictures`
    /// says — by `graphics` for [`Pictures::Kitty`] and [`Pictures::Sixel`], in the frame
    /// itself for blocks.
    pub fn enable_previews(
        &mut self,
        previewer: Previewer,
        pictures: Pictures,
        graphics: Box<dyn Graphics>,
    ) {
        self.previewer = Some(previewer);
        self.pictures = pictures;
        self.graphics = graphics;
    }
    /// Set while the help line is sliding and wants ticks every frame, rather than a few a second.
    pub fn ticker_pace(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.ticker_fast)
    }
    /// A key or mouse button was pressed: the help line stops where it is for a while.
    pub fn note_input(&mut self) {
        self.last_input = Instant::now();
    }
    /// Move the help line on: another frame of a slide, or the start of one once it has rested.
    pub fn tick(&mut self) {
        self.tick_at(Instant::now());
    }
    fn tick_at(&mut self, now: Instant) {
        if matches!(self.ui_mode, UiMode::ScreenTooSmall) {
            return;
        }
        let strip = Strip::new(&self.keybinds, !self.loaded, self.side_panel_visible());
        // The width the bottom line draws it in.
        let width = self.display.size().width.saturating_sub(2);
        let moved = strip.advance(&mut self.ui_effects.ticker, width, self.last_input, now);
        self.ticker_fast
            .store(self.ui_effects.ticker.sliding(), Ordering::Release);
        if moved {
            self.render();
        }
    }
    /// Switch between sizes on disk and apparent sizes. The tree holds both, so nothing is scanned
    /// again: the board is laid out anew and the entry in hand stays in hand.
    pub fn toggle_size(&mut self) {
        let kind = self.file_tree.shown.other();
        self.file_tree.shown = kind;
        self.show_apparent_size = kind == SizeKind::Apparent;
        self.board.show(kind);
        self.render_and_update_board();
    }
    /// A preview has been read. Kept only if it answers the latest request.
    pub fn preview_ready(&mut self, generation: u64, preview: Preview) {
        if generation == self.preview_generation {
            self.preview = preview;
            self.render();
        }
    }
    /// A single mark takes precedence over the cursor, which may be on the
    /// entry just unmarked. Preview, status, rescan and deletion agree on it.
    fn single_target(&self) -> Option<&OsString> {
        match self.marked.as_slice() {
            [] => match self.focus() {
                Focus::List => Some(&self.board.listing()[self.list_position()?].name),
                Focus::Treemap => Some(&self.board.currently_selected()?.name),
            },
            [path] => path.first(),
            _ => None,
        }
    }
    fn preview_target(&self) -> Option<Target> {
        let name = self.single_target()?;
        let FileOrFolder::File(_) = self.file_tree.item_in_current_folder(name)? else {
            return None;
        };
        Some(Target::in_tree(
            &self.file_tree,
            ::std::slice::from_ref(name),
        ))
    }
    /// Ask for a preview if what should be shown has changed since it was last asked for.
    fn update_preview(&mut self) {
        let cell_pixels = self.display.cell_pixels();
        let key = self
            .display
            .areas()
            .preview
            .map(picture_area)
            .zip(self.preview_target())
            .map(|(area, target)| (target, (area.width, area.height), cell_pixels));
        if key == self.preview_key {
            return;
        }
        self.preview_key = key.clone();
        self.preview_generation += 1;
        self.preview = match (key, &self.previewer) {
            (Some((target, cells, cell_pixels)), Some(previewer)) => {
                previewer.request(Request {
                    generation: self.preview_generation,
                    target,
                    cells,
                    cell_pixels,
                    pictures: self.pictures,
                });
                Preview::Loading
            }
            _ => Preview::None,
        };
    }
    /// The line above the preview: what is in hand, and how big.
    fn preview_caption(&self) -> String {
        if self.marked.len() > 1 {
            // One pass over the listing, as this is asked for every frame.
            let size: u128 = self
                .board
                .listing()
                .iter()
                .filter(|entry| self.marked.contains_name(&entry.name))
                .map(|entry| entry.size)
                .sum();
            return format!(
                "{} marked · {}",
                DisplayCount(self.marked.len() as u64),
                libduscape::format::DisplaySize(size as f64)
            );
        }
        let Some(name) = self.single_target() else {
            return String::new();
        };
        let Some(entry) = self.file_tree.item_in_current_folder(name) else {
            return String::new();
        };
        let mut caption = printable(&name.to_string_lossy());
        if matches!(entry, FileOrFolder::Folder(_)) {
            caption.push('/');
        }
        let _ = write!(
            caption,
            " · {}",
            libduscape::format::DisplaySize(entry.size(self.file_tree.shown) as f64)
        );
        if let Some(description) = self.preview.picture_description() {
            let _ = write!(caption, " · {description}");
        }
        caption
    }
    /// Where the picture goes over the frame, if anywhere. A picture that text would destroy is
    /// taken away while a dialog is up.
    fn picture_placement(&self) -> Option<Placement> {
        let dialog = matches!(
            self.ui_mode,
            UiMode::PreparingDelete(_)
                | UiMode::DeleteFiles { .. }
                | UiMode::ErrorMessage(_)
                | UiMode::Exiting { .. }
                | UiMode::WarningMessage
        );
        match (&self.preview, self.display.areas().preview, &self.ui_mode) {
            (_, _, UiMode::ScreenTooSmall) => None,
            _ if dialog && !self.graphics.stays_under_text() => None,
            (Preview::Image(image), Some(area), _) => Some(placement_in(picture_area(area), image)),
            _ => None,
        }
    }
    /// Send copied paths somewhere other than the system clipboard, for tests.
    #[cfg(test)]
    pub(crate) fn set_clipboard(&mut self, clipboard: Box<dyn Clipboard>) {
        self.clipboard = clipboard;
    }
    /// Pretend duscape was started from `working_dir`, for tests.
    #[cfg(test)]
    pub(crate) fn set_working_dir(&mut self, working_dir: Option<PathBuf>) {
        self.working_dir = working_dir;
    }
    pub fn start(&mut self, receiver: &Receiver<Instruction>) {
        handle_instructions(self, receiver);
        self.display.clear();
    }
    /// Lay the board out for what the tree holds now; the entry in hand stays in hand.
    fn update_board(&mut self) {
        // Wherever the user has gone, the walk and the second pass go there next.
        self.scan_focus.set(Some(self.file_tree.get_current_path()));
        self.board.change_files(self.file_tree.get_current_folder());
    }

    pub fn render_and_update_board(&mut self) {
        self.update_board();
        self.render();
    }
    pub fn increment_loading_progress_indicator(&mut self) {
        self.ui_effects.increment_loading_progress_indicator();
    }
    pub fn render(&mut self) {
        // A second resize during layout invalidates the frame, including any
        // confirmation we were about to show.
        while !self.try_render() {}
    }
    fn try_render(&mut self) -> bool {
        let resized = self.display.prepare_frame(&mut self.board);
        if resized {
            self.last_click = None;
        }
        let full_screen_size = self.display.size();
        if full_screen_size.width < 50 || full_screen_size.height < 15 {
            self.cancel_preparation();
            self.ui_mode = UiMode::ScreenTooSmall;
        }
        // With the list in hand the treemap shows the list's entry, whatever changed under it —
        // a scan re-sorting the list, a folder entered, a relayout.
        if self.focus() == Focus::List {
            self.sync_board_to_list();
        }
        self.want_visible_archives();
        self.update_preview();
        // A new size clears the screen as the frame is drawn.
        if resized {
            self.graphics.cleared();
        }
        let placement = self.picture_placement();
        self.graphics.prepare(placement.as_ref());
        let panel_state = crate::ui::PanelState {
            list_focused: self.focus() == Focus::List,
            highlighted: self.highlighted_listing_index(),
            selected: self.selected_entry(),
            marked: &self.marked,
            preview: self.preview.clone(),
            caption: self.preview_caption(),
        };
        if !self.display.render(
            &self.file_tree,
            &self.board,
            &self.ui_mode,
            &self.ui_effects,
            &self.keybinds,
            crate::ui::ViewStatus {
                title: crate::ui::TitleStatus {
                    apparent_size: self.show_apparent_size,
                    scan_duration: self.scan_duration,
                    refining: self.refiner.as_ref().and_then(Refiner::remaining),
                },
                panel: panel_state,
            },
        ) {
            return false;
        }
        // Drawn over the frame just drawn, or taken away.
        self.graphics.show(placement);
        if let UiMode::DeleteFiles { presented_at, .. } = &mut self.ui_mode {
            presented_at.get_or_insert_with(Instant::now);
        }
        true
    }
    pub fn flash_space_freed(&mut self) {
        self.ui_effects.flash_space_freed = true;
    }
    pub fn unflash_space_freed(&mut self) {
        self.ui_effects.flash_space_freed = false;
    }
    pub fn set_path_to_red(&mut self) {
        self.ui_effects.current_path_is_red = true;
    }
    pub fn reset_current_path_color(&mut self) {
        self.ui_effects.current_path_is_red = false;
    }
    pub fn reset_ui_mode(&mut self) {
        self.cancel_preparation();
        match self.ui_mode {
            UiMode::Loading | UiMode::Normal => {}
            _ => {
                self.ui_mode = {
                    if self.loaded {
                        UiMode::Normal
                    } else {
                        UiMode::Loading
                    }
                }
            }
        }
    }
    pub fn show_warning_modal(&mut self) {
        // While scanning, the warning alone is all we can offer.
        if !self.marked.is_empty() || self.selected_entry().is_some() {
            self.ui_mode = UiMode::WarningMessage;
            self.render();
        }
    }
    pub fn prompt_exit(&mut self) {
        self.ui_mode = UiMode::Exiting {
            app_loaded: self.loaded,
        };
        self.render();
    }
    pub fn exit(&mut self) {
        // The instruction loop returns on this flag. Let dropping the app close the
        // event queue. Sending here could wait on a worker blocked sending back to us.
        self.is_running = false;
    }
    pub fn handle_enter(&mut self) {
        if self.focus() == Focus::List {
            if let Some(index) = self.list_position() {
                let name = self.board.listing()[index].name.clone();
                self.enter_named(&name);
            }
            return;
        }
        if !self.board.has_selected_index() {
            self.board.move_to_largest_folder();
        }
        self.enter_selected();
    }
    pub fn move_selected_right(&mut self) {
        self.move_selected(Direction::Right);
    }
    pub fn move_selected_left(&mut self) {
        self.move_selected(Direction::Left);
    }
    pub fn move_selected_down(&mut self) {
        self.move_selected(Direction::Down);
    }
    pub fn move_selected_up(&mut self) {
        self.move_selected(Direction::Up);
    }
    fn move_selected(&mut self, direction: Direction) {
        match self.focus() {
            Focus::List => match direction {
                Direction::Left => return,
                Direction::Right => self.focus_treemap(),
                Direction::Up => self.move_in_list(-1),
                Direction::Down => self.move_in_list(1),
            },
            Focus::Treemap => {
                // Left off the treemap's left edge would clear the selection; with the list
                // there, it moves into the list instead.
                let before = self.board.get_selected_index();
                self.board.move_selected(direction);
                let after = self.board.get_selected_index();
                if direction == Direction::Left
                    && let (Some(index), None) = (before, after)
                    && self.side_panel_visible()
                {
                    self.board.set_selected_index(&index);
                    self.focus_list();
                } else if before != after {
                    self.clear_marks();
                    self.cursor_chosen = after.is_some();
                    self.list_cursor = self
                        .board
                        .currently_selected()
                        .map_or(ListCursor::Top, |tile| ListCursor::Named(tile.name.clone()));
                }
            }
        }
        self.render();
    }
    /// A plain move starts over. Hitting an edge doesn't choose an automatically placed row.
    fn move_in_list(&mut self, delta: isize) {
        if self.move_list_cursor(delta) {
            self.clear_marks();
            self.cursor_chosen = true;
        }
    }
    /// Page Up, Page Down, Home and End: through the list when it has the keyboard.
    pub fn jump_list(&mut self, jump: ListJump) {
        if self.focus() != Focus::List {
            return;
        }
        let page = isize::try_from(self.list_rows().saturating_sub(1).max(1)).unwrap_or(1);
        self.move_in_list(match jump {
            ListJump::PageUp => -page,
            ListJump::PageDown => page,
            ListJump::Home => isize::MIN,
            ListJump::End => isize::MAX,
        });
        self.render();
    }
    /// Shift+Down (`delta` 1) or Shift+Up (-1) in the list: move the cursor and mark every entry
    /// from where the run of Shift moves began to where the cursor now is, then copy the marked
    /// paths. The treemap has no order to extend a range along, so there it does nothing.
    pub fn extend_selection(&mut self, delta: isize) {
        self.extend_selection_at(delta, Instant::now());
    }
    fn extend_selection_at(&mut self, delta: isize, now: Instant) {
        if self.focus() != Focus::List {
            return;
        }
        let Some(start) = self.list_position() else {
            return;
        };
        if self.mark_range.is_none() {
            let anchor = self.board.listing()[start].name.clone();
            self.mark_range = Some((anchor, self.marked.as_slice().to_vec()));
        }
        let Some((anchor, base)) = self.mark_range.clone() else {
            return;
        };
        self.move_list_cursor(delta);
        let Some(to) = self.list_position() else {
            return;
        };
        self.mark_from(&anchor, base, to, now);
        self.render();
    }
    /// Mark every entry of the listing from `anchor` to the listing's `to`, on top of `base`,
    /// the marks there were when the run began — so reversing it shrinks the range back towards
    /// the anchor — and copy them.
    fn mark_from(&mut self, anchor: &OsStr, base: Vec<Vec<OsString>>, to: usize, now: Instant) {
        let listing = self.board.listing();
        let Some(from) = listing.iter().position(|entry| entry.name == anchor) else {
            return;
        };
        // From the anchor towards the cursor, so the copy lists them in the order swept.
        let range = swept(from, to).map(|index| vec![listing[index].name.clone()]);
        self.last_click = None;
        self.marked.replace(base.into_iter().chain(range));
        self.copy_marked(now);
    }
    /// Shift+click: mark every entry from the one in hand to the one under the pointer, in the
    /// listing's order, in either panel — the treemap's tiles are the listing's entries — as a
    /// desktop file manager does; a further Shift+click moves the range's far end, the anchor
    /// staying. Many terminals keep Shift+click for selecting text (Windows Terminal, xterm,
    /// GNOME's, kitty) and never report it; where one does, this is what it does.
    pub fn shift_click(&mut self, column: u16, row: u16) {
        self.shift_click_at(column, row, Instant::now());
    }
    fn shift_click_at(&mut self, column: u16, row: u16, now: Instant) {
        let Some((clicked_in, tile, name)) = self.target_at(column, row) else {
            return;
        };
        let listing = self.board.listing();
        let Some(to) = listing.iter().position(|entry| entry.name == name) else {
            return;
        };
        if self.mark_range.is_none() {
            let in_hand = match self.focus() {
                Focus::List => self
                    .list_position()
                    .map(|index| listing[index].name.clone()),
                Focus::Treemap => self
                    .board
                    .currently_selected()
                    .map(|tile| tile.name.clone()),
            };
            let anchor = in_hand.unwrap_or_else(|| name.clone());
            self.mark_range = Some((anchor, self.marked.as_slice().to_vec()));
        }
        let Some((anchor, base)) = self.mark_range.clone() else {
            return;
        };
        self.mark_from(&anchor, base, to, now);
        self.cursor_chosen = true;
        self.select_clicked(clicked_in, tile, name);
        self.render();
    }
    /// Ctrl+click: add the entry under the pointer to the multi-selection, or take it out, and
    /// copy what is then marked. Starting a selection this way takes in the entry already in
    /// hand, if one was chosen, as a desktop file manager does.
    pub fn ctrl_click(&mut self, column: u16, row: u16) {
        self.ctrl_click_at(column, row, Instant::now());
    }
    fn ctrl_click_at(&mut self, column: u16, row: u16, now: Instant) {
        let Some((clicked_in, tile, name)) = self.target_at(column, row) else {
            return;
        };
        if self.marked.is_empty() && self.cursor_chosen {
            let chosen = self.selected_entry().map(|entry| entry.name);
            if let Some(chosen) = chosen.filter(|chosen| *chosen != name) {
                self.marked.push(vec![chosen]);
            }
        }
        if !self.marked.remove(::std::slice::from_ref(&name)) {
            self.marked.push(vec![name.clone()]);
        }
        self.mark_range = None;
        self.last_click = None;
        // Toggling the last mark off leaves nothing chosen to start the next selection from.
        self.cursor_chosen = false;
        self.select_clicked(clicked_in, tile, name);
        if !self.marked.is_empty() {
            self.copy_marked(now);
        }
        self.render();
    }
    fn clear_marks(&mut self) {
        // Plain moves and folder changes also end a sequence of mouse clicks.
        self.last_click = None;
        self.marked.clear();
        self.mark_range = None;
    }
    /// Copy the marked entries' paths, quoted, separated by spaces — ready to paste after a
    /// command — and show them in the title.
    fn copy_marked(&mut self, now: Instant) {
        let paths: Vec<String> = self
            .marked
            .iter()
            .map(|path| self.shell_path(&path[0], false).1)
            .collect();
        let count = paths.len();
        let noun = if count == 1 { "path" } else { "paths" };
        self.copy_text(
            &paths.join(" "),
            &format!("{} {noun}:", DisplayCount(count as u64)),
            now,
        );
    }
    /// Move the keyboard to the other panel.
    pub fn switch_focus(&mut self) {
        match self.focus() {
            Focus::List => self.focus_treemap(),
            Focus::Treemap if self.side_panel_visible() => self.focus_list(),
            Focus::Treemap => {}
        }
        self.render();
    }
    /// The panel the keyboard is on. The list can only have it while it is on screen: a
    /// terminal narrowed past the point where the panel shows puts the keyboard back on the
    /// treemap, where arrows can be seen to do something.
    pub fn focus(&self) -> Focus {
        if self.focus == Focus::List && self.side_panel_visible() {
            Focus::List
        } else {
            Focus::Treemap
        }
    }
    fn side_panel_visible(&self) -> bool {
        self.display.areas().side_panel.is_some()
    }
    /// Rows the side panel has for entries.
    fn list_rows(&self) -> usize {
        self.display.areas().side_panel.map_or(0, |panel| {
            usize::from(panel.height.saturating_sub(side_panel::HEADER_ROWS))
        })
    }
    fn focus_list(&mut self) {
        self.last_click = None;
        self.focus = Focus::List;
        // Carry over the selected tile even when the list remembered a different entry.
        if let Some(index) = self.board.selected_listing_index() {
            self.set_list_cursor(index);
        } else if !matches!(self.list_cursor, ListCursor::Cleared)
            && self.list_cursor_index().is_none()
        {
            self.cursor_chosen = false;
            self.set_list_cursor(0);
        }
    }
    fn focus_treemap(&mut self) {
        self.last_click = None;
        self.focus = Focus::Treemap;
        // Carry the list's entry over, if it has a tile to select.
        self.sync_board_to_list();
    }
    /// Where the list's cursor is: the entry moved to, or the top of the list until then.
    fn list_position(&self) -> Option<usize> {
        if matches!(self.list_cursor, ListCursor::Cleared) {
            return None;
        }
        self.list_cursor_index()
            .or((!self.board.listing().is_empty()).then_some(0))
    }
    /// Select the tile of the list's entry, or nothing if it has none.
    fn sync_board_to_list(&mut self) {
        let name = self
            .list_position()
            .map(|index| self.board.listing()[index].name.clone());
        self.board.select_named(name.as_deref());
    }
    /// Where the list's highlighted entry now sits in the listing, if it has been moved.
    fn list_cursor_index(&self) -> Option<usize> {
        let ListCursor::Named(name) = &self.list_cursor else {
            return None;
        };
        self.board
            .listing()
            .iter()
            .position(|entry| &entry.name == name)
    }
    /// The listing entry the side panel highlights: the list's own when it has the keyboard,
    /// the treemap's selection otherwise.
    pub(crate) fn highlighted_listing_index(&self) -> Option<usize> {
        match self.focus() {
            Focus::List => self.list_position(),
            Focus::Treemap => self.board.selected_listing_index(),
        }
    }
    /// Put the list's highlight on entry `index`, and select its tile to match — or nothing, if
    /// it has none, so the treemap does not claim some other entry is the one in hand.
    fn set_list_cursor(&mut self, index: usize) {
        let Some(entry) = self.board.listing().get(index) else {
            return;
        };
        let name = entry.name.clone();
        self.board.select_named(Some(&name));
        self.list_cursor = ListCursor::Named(name);
    }
    /// Move the list's highlight by `delta` rows, reporting whether it moved.
    fn move_list_cursor(&mut self, delta: isize) -> bool {
        let len = self.board.listing().len();
        if len == 0 {
            return false;
        }
        let current = self.list_position();
        let next = current.map_or(0, |index| index.saturating_add_signed(delta).min(len - 1));
        self.set_list_cursor(next);
        Some(next) != current
    }
    #[cfg(test)]
    fn click(&mut self, button: MouseButton, column: u16, row: u16) {
        self.click_at(button, column, row, Instant::now());
    }
    /// What is under a screen cell: a tile, or a row of the list beside the board — either names
    /// an entry of this folder — with the panel it is in and its tile, if it has one.
    fn target_at(&self, column: u16, row: u16) -> Option<(Focus, Option<usize>, OsString)> {
        match self.board.tile_at(column, row) {
            Some(index) => Some((
                Focus::Treemap,
                Some(index),
                self.board.tiles[index].name.clone(),
            )),
            None => self.side_panel_entry_at(column, row).map(|name| {
                let tile = self.board.tiles.iter().position(|tile| tile.name == name);
                (Focus::List, tile, name)
            }),
        }
    }
    /// The keyboard follows the click. Keep both panels on its entry, even when a zoom
    /// leaves the row without a corresponding tile.
    fn select_clicked(&mut self, panel: Focus, tile: Option<usize>, name: OsString) {
        self.focus = panel;
        self.list_cursor = ListCursor::Named(name);
        match tile {
            Some(index) => self.board.set_selected_index(&index),
            None => self.board.reset_selected_index(),
        }
    }
    /// Left selects, double left enters. Right copies a relative path, double
    /// right an absolute one. A press outside the list and tiles breaks a pair.
    pub(crate) fn click_at(
        &mut self,
        button: MouseButton,
        column: u16,
        row: u16,
        received: Instant,
    ) {
        let Some((clicked_in, tile, name)) = self.target_at(column, row) else {
            self.last_click = None;
            return;
        };
        // Keyed on the name, not the tile index: the board is laid out again when the finished
        // tree replaces the scan's outline, and the same index can then be a different entry.
        let double = self.last_click.take().is_some_and(
            |(last_button, last_panel, last_name, at, generation)| {
                generation == self.board.generation()
                    && last_button == button
                    && last_panel == clicked_in
                    && last_name == name
                    && received
                        .checked_duration_since(at)
                        .is_some_and(|elapsed| elapsed <= DOUBLE_CLICK)
            },
        );
        // A plain click starts over, as in any file manager; a right click copies one path and
        // leaves a multi-selection alone.
        match button {
            MouseButton::Left => {
                self.clear_marks();
                if double && self.enter_named(&name) {
                    return;
                }
            }
            MouseButton::Right => self.copy_path(&name, double, Instant::now()),
            MouseButton::Middle => return,
        }
        if !double {
            self.last_click = Some((
                button,
                clicked_in,
                name.clone(),
                received,
                self.board.generation(),
            ));
        }
        self.cursor_chosen = true;
        self.select_clicked(clicked_in, tile, name);
        self.render();
    }
    /// The entry whose row in the side panel is at a screen cell, if the panel is showing.
    fn side_panel_entry_at(&self, column: u16, row: u16) -> Option<OsString> {
        let panel = self.display.areas().side_panel?;
        let listing = self.board.listing();
        let index = side_panel::entry_at(
            listing,
            self.highlighted_listing_index(),
            panel,
            column,
            row,
        )?;
        Some(listing[index].name.clone())
    }
    /// Copy the path of `name`, in the current folder, to the clipboard — relative to the working
    /// directory, or absolute — quoted for the platform's shell, and show what was copied in the
    /// title.
    ///
    /// With no relative path to be had (the working directory is unknown, or on another drive),
    /// a relative copy is absolute, and the title says so.
    fn copy_path(&mut self, name: &OsStr, absolute: bool, now: Instant) {
        let (kind, text) = self.shell_path(name, absolute);
        self.copy_text(&text, &format!("{kind} path:"), now);
    }
    /// The path of `name`, in the current folder, quoted for the platform's shell: relative to
    /// the working directory, or absolute. Says which it is, since with no relative path to be
    /// had (the working directory is unknown, or on another drive) it is absolute either way.
    fn shell_path(&self, name: &OsStr, absolute: bool) -> (&'static str, String) {
        let full: PathBuf = self
            .file_tree
            .current_folder_names
            .iter()
            .map(OsString::as_os_str)
            .chain(Some(name))
            .fold(self.file_tree.path_in_filesystem.clone(), |path, part| {
                path.join(part)
            });
        let (kind, text) = copied_path(&full, self.working_dir.as_deref(), absolute);
        (kind.name(), text)
    }
    /// Put `text` on the clipboard and flash it in the title after `label`.
    fn copy_text(&mut self, text: &str, label: &str, now: Instant) {
        self.clipboard.copy(text);
        self.ui_effects.clipboard_flash = Some((format!("{label} {text}"), now + CLIPBOARD_FLASH));
        let _ = self
            .event_sender
            .try_send(Event::ClipboardFlash(CLIPBOARD_FLASH));
    }
    pub fn enter_selected(&mut self) {
        if let Some(tile) = self.board.currently_selected() {
            let name = tile.name.clone();
            self.enter_named(&name);
        }
    }
    /// Enter the folder `name` in the current folder. A file is not entered, and leaves nothing
    /// for Esc to undo: the place to come back to is recorded only when a folder is entered.
    fn enter_named(&mut self, name: &OsStr) -> bool {
        let Some(FileOrFolder::Folder(_)) = self.file_tree.item_in_current_folder(name) else {
            return false;
        };
        self.clear_marks();
        self.board.record_zoom_level();
        self.file_tree.enter_folder(name);
        self.board.reset_zoom_index();
        self.board.reset_selected_index();
        self.list_cursor = ListCursor::Top;
        self.cursor_chosen = false;
        self.render_and_update_board();
        // Arriving with the list in hand, start at its top, so the highlight is visible.
        if self.focus() == Focus::List && !self.board.listing().is_empty() {
            self.set_list_cursor(0);
            self.render();
        }
        true
    }
    pub fn go_up(&mut self) {
        self.clear_marks();
        self.cursor_chosen = false;
        let left = self.file_tree.current_folder_names.last().cloned();
        let succeeded = self.file_tree.leave_folder();
        if let Some(zoom_level) = self.board.pop_previous_zoom_level() {
            self.board.set_zoom_index(zoom_level);
        }
        self.update_board();
        // Back in the parent, what is in hand is the folder just left, in either panel.
        if let Some(left) = left {
            self.board.select_named(Some(&left));
            self.list_cursor = ListCursor::Named(left);
        }
        self.render();
        if !succeeded {
            let _ = self.event_sender.try_send(Event::PathError);
        }
    }
    /// The lone mark, even if zoom has hidden its tile, otherwise the highlighted
    /// row or tile. Keep the cursor separate so arrows still move from that row.
    pub fn selected_entry(&self) -> Option<FileMetadata> {
        if self.marked.len() == 1 {
            let name = self.single_target()?;
            return self
                .board
                .listing()
                .iter()
                .find(|entry| &entry.name == name)
                .cloned();
        }
        match self.focus() {
            Focus::List => self
                .list_position()
                .map(|index| self.board.listing()[index].clone()),
            Focus::Treemap => self
                .board
                .currently_selected()
                .map(libduscape::tiles::Tile::entry),
        }
    }
    /// What `d` would delete: every marked entry, in the order marked, or else the one in hand.
    pub fn get_files_to_delete(&self) -> Vec<FileToDelete> {
        if self.marked.len() <= 1 {
            return self
                .single_target()
                .and_then(|name| {
                    FileToDelete::unconfirmed(&self.file_tree, ::std::slice::from_ref(name))
                })
                .into_iter()
                .collect();
        }
        self.marked
            .iter()
            .filter_map(|path| FileToDelete::unconfirmed(&self.file_tree, path))
            .collect()
    }
    fn cancel_preparation(&self) {
        if let UiMode::PreparingDelete(cancelled) = &self.ui_mode {
            cancelled.store(true, Ordering::Relaxed);
        }
    }

    /// Snapshot the selection on the UI thread. Checking each path and capturing its
    /// identity can wait on disk, so only the worker does that, before showing a question.
    pub fn prompt_file_deletion(&mut self) {
        let mut files = self.get_files_to_delete();
        if files.is_empty() {
            return;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        self.ui_mode = UiMode::PreparingDelete(Arc::clone(&cancelled));
        let sender = self.event_sender.clone();
        let worker = ::std::thread::Builder::new()
            .name("prepare_delete".into())
            .spawn(move || {
                let checked = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                    libduscape::delete::prepare(&mut files, || cancelled.load(Ordering::Relaxed))
                }))
                .unwrap_or_else(|_| Err("Could not check the selection".into()));
                let result = match checked {
                    Ok(true) => Ok(files.into()),
                    Ok(false) => return,
                    Err(error) => Err(error),
                };
                let _ = sender.send(Event::DeletePrepared(PreparedDelete { cancelled, result }));
            });
        if let Err(error) = worker {
            self.ui_mode = UiMode::ErrorMessage(format!("Could not check the selection: {error}"));
        }
        self.render();
    }

    pub fn delete_prepared(&mut self, prepared: PreparedDelete) {
        let UiMode::PreparingDelete(waiting) = &self.ui_mode else {
            return;
        };
        if !Arc::ptr_eq(waiting, &prepared.cancelled) {
            return;
        }
        self.ui_mode = match prepared.result {
            Ok(files) => UiMode::DeleteFiles {
                files,
                presented_at: None,
            },
            Err(error) => UiMode::ErrorMessage(error),
        };
        self.render();
    }
    /// Out of a modal, back to the board: the scan's if it is still running, where deleting
    /// and rescanning wait, and an error may have been said (deleting NTFS's own files).
    pub fn close_modal(&mut self) {
        self.reset_ui_mode();
        self.render_and_update_board();
    }
    /// Delete `files`, going on past any that fail, then say which did. Only what was actually
    /// removed is counted as freed and taken off the board.
    pub fn delete_files(&mut self, files: &[FileToDelete]) {
        self.ui_effects.deletion_in_progress = true;
        self.render();
        self.ui_effects.deletion_in_progress = false;

        let at = self.list_cursor_index();
        let mut failures = Vec::new();
        let mut partly = Vec::new();
        for file in files {
            let tally = Tally::default();
            match libduscape::delete::remove_counting(file, &tally) {
                Ok(()) => self.remove_file_from_ui(file),
                Err(error) => {
                    if tally.removed() > 0 {
                        partly.push(file.clone());
                    }
                    failures.push((file, error));
                }
            }
        }
        let deleted = files.len() - failures.len();
        if deleted > 0 {
            self.restart_rescans_under(files);
        }
        self.rescan_partly_deleted(&partly);
        self.clear_marks();
        self.cursor_chosen = false;
        self.ui_mode = match failures.as_slice() {
            [] => UiMode::Normal,
            // One entry: the error alone, as it always was.
            [(_, error)] if files.len() == 1 => UiMode::ErrorMessage(format!("{error}")),
            [(file, error), rest @ ..] => {
                let name = file
                    .path_to_file
                    .last()
                    .map_or_default(|name| name.to_string_lossy().into_owned());
                let more = if rest.is_empty() {
                    String::new()
                } else {
                    format!(" (and {} more)", DisplayCount(rest.len() as u64))
                };
                UiMode::ErrorMessage(format!(
                    "Deleted {} of {}; {name}: {error}{more}",
                    DisplayCount(deleted as u64),
                    DisplayCount(files.len() as u64)
                ))
            }
        };
        self.render_and_update_board();
        if deleted > 0 {
            // The list's highlight moves to what took the deleted entries' place.
            if let Some(at) = at
                && self.focus() == Focus::List
                && !self.board.listing().is_empty()
            {
                self.set_list_cursor(at.min(self.board.listing().len() - 1));
                self.render();
            }
            let _ = self.event_sender.try_send(Event::FileDeleted);
        }
    }
    pub fn zoom_in(&mut self) {
        let current_folder = self.file_tree.get_current_folder();
        self.board.zoom_in(current_folder);
        self.render();
    }
    pub fn zoom_out(&mut self) {
        let current_folder = self.file_tree.get_current_folder();
        self.board.zoom_out(current_folder);
        self.render();
    }
    pub fn reset_zoom(&mut self) {
        let current_folder = self.file_tree.get_current_folder();
        self.board.reset_zoom(current_folder);
        self.render();
    }
    fn remove_file_from_ui(&mut self, file_to_delete: &FileToDelete) {
        let before = self.file_tree.total_sizes();
        self.file_tree.delete_file(file_to_delete);
        let charge = before.saturating_sub(self.file_tree.total_sizes());
        self.file_tree.note_removal(file_to_delete.sizes, charge);
        self.board.reset_selected_index();
    }
}

#[cfg(test)]
mod tests;
