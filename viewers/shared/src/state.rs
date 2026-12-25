//! What the window shows and how it answers input, with no toolkit in it: the tree and its
//! board, where each panel sits, the entry in hand, marks, navigation, zoom, rescans, and what a
//! delete changes. Each desktop viewer (Win32 on Windows, AppKit on macOS, Wayland or X11 on
//! Linux) turns its events into calls here and draws what is here.
//!
//! It follows the terminal viewer's rules (`docs/features.md`, and "Key Patterns" in
//! `AGENTS.md`): the entry in hand is one *name*, which the list highlights and the treemap
//! selects; a plain move, jump, click or folder change clears the marks; a Shift run keeps the
//! marks it started from and shrinks when reversed; Ctrl+click takes in the entry already in
//! hand only if the user picked it (`chosen`), so nothing unchosen is ever deleted; every change
//! to the marks copies their paths, when the viewer has given it a clipboard; a rescan covered by
//! one under way is not started, and a delete inside a folder being rescanned restarts it.
//!
//! Kept free of any toolkit so that its tests run on the Linux CI like the rest of the workspace.

use ::std::ffi::OsString;
use ::std::fmt::Write as _;
use ::std::mem::ManuallyDrop;
use ::std::path::{Path, PathBuf};
use ::std::sync::Arc;
use ::std::sync::atomic::{AtomicBool, Ordering};
use ::std::time::{Duration, Instant};

use duscape_scan::Focus as ScanFocus;
use duscape_scan::rescan::{Refiner, Rescanner, Rescans};
use libduscape::model::SizeKind;
pub use libduscape::model::drop_later;
use libduscape::tiles::{Board, Expansion, FileMetadata, Inside, NestedTile, Nesting, Plans, Row};
pub use libduscape::tiles::{Direction, Marks};
use libduscape::{FileTree, Folder};

use crate::deleting::Deletion;

pub use layout::{
    CELL_H, CELL_W, CHOOSER_BUTTON, EXPANDER, FREE_TOGGLE, LIST_PAD, Layout, PATH_BAR, ROW,
    ROW_INDENT, Rect, STATUS_BAR, part_at,
};

/// Told the screen's pixels per point ([`Viewer::set_pixel_scale`]), the treemap is laid out in
/// square cells of one pixel instead, and an entry gets a tile of its own once it would be
/// this many pixels either way: a frame with colour inside. So the nesting goes on down to
/// whatever the screen can show, however big the window or fine its pixels.
pub const MIN_TILE_PIXELS: u16 = 4;
/// The band at the top of a folder's tile for its label, and the margin its entries are kept
/// in from its sides and bottom, in points.
pub const TILE_LABEL: f64 = 18.0;
pub const TILE_MARGIN: f64 = 2.0;
/// What a relayout may take and still leave a 60 Hz frame room to paint: past it, the deeper
/// nesting and the specks of the "small files" corners wait for a second pass
/// ([`Viewer::defer_to_second_pass`]).
pub const LAYOUT_BUDGET: Duration = Duration::from_millis(10);
/// How long input must have stopped before a viewer runs that second pass
/// ([`Viewer::finish_second_pass`]), and paints in full what a first paint left out: long
/// enough that a drag of the window's edge is not held up.
pub const IDLE: Duration = Duration::from_millis(60);
/// How long the pointer rests on a treemap tile before the details panel shows that entry in
/// the entry in hand's place, and how long after it leaves before the entry in hand is shown
/// again ([`Viewer::peek_due`], [`Viewer::peek_tick`]).
pub const PEEK: Duration = Duration::from_millis(100);
/// Entries a folder lays out at most in a first pass: the largest, so it is the smallest that
/// wait. A Windows component store (27k entries) took 10–16 ms alone laid out whole.
pub const FIRST_PASS_ROOM: usize = 1000;
/// How long a message (copied, deleted) holds the status bar.
pub const MESSAGE_TIME: Duration = Duration::from_secs(4);

/// Which panel the arrow keys drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    List,
    Treemap,
}

/// A jump through the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jump {
    PageUp,
    PageDown,
    Home,
    End,
}

/// What is under the pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hit {
    /// A row of the list: its index in the listing.
    Row(usize),
    /// A tile: its entry's name.
    Tile(OsString),
    /// The corner the entries too small for a tile of their own are folded into.
    SmallFiles,
    /// A folder row's expander, in the tree view: its index in the rows.
    Expander(usize),
    /// A tile inside a folder's tile, in the tree view: its index in [`Viewer::nested`].
    Nested(usize),
    Nothing,
}

/// Modifier keys held during a click.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    /// ⌘ (Ctrl on Linux): add or take away one entry from the marks.
    pub toggle: bool,
    /// ⇧: mark every entry from the anchor to this one.
    pub range: bool,
}

/// What the preview shows for the entry in hand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Preview {
    /// Nothing asked for: a folder, or nothing in hand.
    None,
    Loading,
    /// A line instead of the contents: empty, binary, unreadable.
    Info(String),
    Text(Vec<String>),
    /// A binary file: what can be said about it (`binary file · 1.7M`, then where its blocks
    /// are) and its first bytes as a hex dump (`libduscape::preview::hex_dump`) — sixteen
    /// bytes a line, the characters beside them.
    Hex {
        info: Vec<String>,
        dump: Vec<String>,
    },
    /// A picture; the image itself is the viewer's, which decodes it. This is its caption.
    Picture(String),
}

/// Where copied paths go. A viewer that copies through the toolkit itself leaves it unset.
type Clipboard = Box<dyn FnMut(&str) -> bool + Send>;
type VolumeSample = Option<(u64, u64)>;
type VolumeReply = Arc<dyn Fn(VolumeSample) + Send + Sync>;

pub struct Viewer {
    /// The outline while the first scan runs; the finished tree after. Never dropped here: a
    /// tree's destructor walks every folder in it, so an old tree goes to [`drop_later`].
    pub tree: ManuallyDrop<FileTree>,
    pub board: Board,
    pub layout: Layout,
    pub sidebar: bool,
    /// Whether the volume's free space is shown as a tile beside its root's entries, where the
    /// root of a volume is what is shown (on by default; `toggle_free_space`).
    pub free_space: bool,
    /// Last worker sample for this scan root. The drawing thread only uses the cache.
    free_bytes: VolumeSample,
    volume_free: fn(&Path) -> VolumeSample,
    volume_reply: Option<VolumeReply>,
    volume_checked: bool,
    volume_pending: bool,
    volume_dirty: bool,
    /// The scan root is on another machine: its volume is the server's, so the used space the
    /// scan has not found is the server's other shares, and no "not seen by the scan" strip is
    /// shown — on a NAS of several shares it took nearly all the board. Asked once, of the root.
    network_root: bool,
    /// Points at the top left to the viewer for a title bar of its own; see [`Layout::with_top`].
    pub top_inset: f64,
    /// Pixels per point, when the viewer has said: the treemap is then in pixel cells.
    pixel_scale: Option<f64>,
    /// How the folder tiles hold their entries, in the board's cells.
    nesting: Nesting,
    /// The panel the keyboard was last given to; [`Viewer::focus`] is the one it drives.
    focus: Focus,
    /// The entry in hand, by name, so that it stays in hand when the tiles are laid out again —
    /// a resize, a zoom, or new sizes arriving during a scan. Both panels show it.
    pub selected: Option<OsString>,
    /// Whether the entry in hand was picked by the user (an arrow, a jump, a click), rather than
    /// placed by the viewer (the top of a folder just entered, the folder just left, what took a
    /// deleted entry's place). Only a picked one is taken into a selection begun with a modified
    /// click, so nothing unchosen is ever deleted.
    pub chosen: bool,
    /// Marked entries, in the order marked, each as its row's path from the listed folder —
    /// `[name]` for one of the folder's own entries, deeper for a row of a folder opened in
    /// place, so a range or a Ctrl+click among a folder's rows marks those rows and not the
    /// folder. When there are any, they are what a delete, a copy or Show in Finder acts on;
    /// otherwise the entry in hand is.
    pub marked: Marks,
    /// How many outermost marks there are and what they weigh ([`Viewer::marked_count`],
    /// [`Viewer::marked_size`]), for the marks' and the rows' generations: the status bar asks
    /// on every paint, and worked out afresh it was a pass over the rows each time.
    marks_weighed: ::std::cell::Cell<Option<(u64, u64, marking::MarkedRows)>>,
    /// Counts the rows rebuilt, so what is kept from them knows when it is stale.
    rows_generation: u64,
    /// Where a ⇧ range starts: a row's path.
    anchor: Option<Vec<OsString>>,
    /// The marks there were when the run of ⇧ moves began: the range is added to them, so
    /// reversing the run shrinks it back towards its start rather than taking earlier marks out.
    mark_run: Option<Vec<Vec<OsString>>>,
    /// Where copied paths go, if the viewer has said; see [`Viewer::set_clipboard`].
    clipboard: Option<Clipboard>,
    /// What copied paths are relative to: the working directory the viewer started in.
    working_dir: Option<PathBuf>,
    /// The listing's first row on screen.
    pub list_top: usize,
    pub hover: Option<OsString>,
    /// The list as a tree, WizTree's: folders open in place and their entries follow, indented.
    /// Only a viewer that draws rows with their depth and an expander turns it on; the others
    /// see the flat listing, since nothing opens.
    pub tree_view: bool,
    expansion: Expansion,
    rows: Vec<Row>,
    /// The row in hand, as its path from the listed folder — `[name]` for a top-level row. Its
    /// first name is `selected`, what the treemap and the marks know.
    cursor: Option<Vec<OsString>>,
    /// The row under the pointer.
    pub hover_row: Option<usize>,
    /// The treemap nested, in the tree view: the tiles inside the board's folder tiles.
    nested: Vec<NestedTile>,
    /// What each board tile's nested entries cover, by the tile's index; see
    /// [`Viewer::board_inside`].
    board_insides: Vec<Option<Inside>>,
    /// How the nesting's folders were cut, for a relayout with new sizes to keep; emptied by
    /// any other.
    plans: Plans,
    /// The folder the plans were made in: a delete or a rescan can leave the view in another.
    plans_for: Vec<OsString>,
    /// Whether new sizes keep the layout's rows ([`Viewer::set_steady`]), and whether the
    /// relayout under way is one that does: the finished tree's follows the outline's plans
    /// though the scan is over.
    steady: bool,
    following: bool,
    /// Whether tiles slide to a new layout of new sizes ([`Viewer::set_animation`]), and the
    /// slide under way.
    animation: bool,
    tween: Option<tween::Tween>,
    /// The "small files" corner filled in, in pixel cells; see [`Viewer::dust`].
    dust: Vec<Dust>,
    /// Whether what would make a relayout slow may wait for a second pass; see
    /// [`Viewer::defer_to_second_pass`].
    second_pass: bool,
    /// The second pass is owed: the first stopped at its deadline, or left the specks out.
    second_pass_owed: bool,
    /// What the last complete layout with the specks took — from the relayout's start where
    /// there was one — and over how many cells.
    dust_cost: Option<(Duration, u32)>,
    /// Counts the nestings laid out, so a viewer can tell a paint of a new layout from another
    /// of the same one ([`Viewer::layout_generation`]).
    layout_generation: u64,
    /// The nested tile under the pointer.
    pub hover_nested: Option<usize>,
    /// Last pointer position while a hover preview is active or pending.
    pointer: Option<(f64, f64)>,
    /// The treemap entry under the pointer, as its path from the listed folder, and since when:
    /// after [`PEEK`] the details panel shows it.
    hover_target: Option<(Vec<OsString>, Instant)>,
    /// The entry the details panel shows in the entry in hand's place while the pointer rests
    /// on its tile, and when the pointer left it — [`PEEK`] later the panel goes back.
    peek: Option<(Vec<OsString>, FileMetadata)>,
    peek_left: Option<Instant>,
    /// The zoom level of each folder above this one, to restore on the way back up.
    zooms: Vec<usize>,
    /// The folder shown, for the scan under way: the walk reads toward it first, and the
    /// outline sends what is under it whole.
    scan_focus: ScanFocus,
    pub scanning: bool,
    /// Counts scans started in this window, so that a scan's findings arriving after another
    /// scan has replaced it are dropped.
    pub scan_id: u64,
    pub entries_scanned: u64,
    pub last_read: Option<PathBuf>,
    /// Cleared to stop the scan and its rescans: when another folder is scanned, or the window
    /// closes ([`Viewer::stop_scan`]).
    pub(crate) running: Arc<AtomicBool>,
    scan_started: Instant,
    pub scan_took: Option<Duration>,
    /// A message for the status bar, and when it was posted.
    message: Option<(String, Instant)>,
    rescanner: Option<Rescanner>,
    rescans: Rescans,
    pub(crate) refiner: Option<Refiner>,
    /// The delete under way, if one is: while it runs a window takes no input but its box's
    /// Cancel ([`Viewer::deleting`]).
    deleting: Option<Deletion>,
    /// Counts deletes, so the report of one that was replaced (by another scan's viewer) is
    /// known.
    deletions: u64,
    /// The file the preview was last asked for (and the pixels it may take, when the viewer says
    /// — see [`Viewer::wanted_preview_sized`]), and the request's number: an answer to an older
    /// one is dropped.
    preview_for: Option<(libduscape::preview::Target, Option<(u32, u32)>)>,
    pub preview_generation: u64,
    pub preview: Preview,
}

impl Viewer {
    /// A window on `root`, about to be scanned: the tree is empty until outlines arrive.
    pub fn new(root: &Path, kind: SizeKind, scan_id: u64) -> Self {
        let mut tree = FileTree::new(Folder::new(root), root);
        tree.shown = kind;
        let mut board = Board::new(tree.get_current_folder());
        board.show(kind);
        Self {
            tree: ManuallyDrop::new(tree),
            board,
            layout: Layout::default(),
            sidebar: true,
            free_space: true,
            free_bytes: None,
            volume_free: volume_space,
            volume_reply: None,
            volume_checked: false,
            volume_pending: false,
            volume_dirty: true,
            network_root: duscape_scan::is_network(root),
            top_inset: 0.0,
            pixel_scale: None,
            nesting: Nesting::default(),
            focus: Focus::List,
            selected: None,
            chosen: false,
            marked: Marks::default(),
            marks_weighed: ::std::cell::Cell::new(None),
            rows_generation: 0,
            anchor: None,
            mark_run: None,
            clipboard: None,
            // Resolved like a scan root is, so that `..` counts real directories on both sides.
            // Not the filesystem's root, which is where a window started from the desktop (the
            // Finder, the Dock) finds itself: paths relative to it are no use to paste.
            working_dir: ::std::env::current_dir()
                .and_then(|dir| dir.canonicalize())
                .ok()
                .filter(|dir| dir.parent().is_some()),
            list_top: 0,
            hover: None,
            tree_view: false,
            expansion: Expansion::default(),
            rows: Vec::new(),
            cursor: None,
            hover_row: None,
            nested: Vec::new(),
            board_insides: Vec::new(),
            plans: Plans::default(),
            plans_for: Vec::new(),
            steady: true,
            following: false,
            animation: false,
            tween: None,
            dust: Vec::new(),
            second_pass: false,
            second_pass_owed: false,
            dust_cost: None,
            layout_generation: 0,
            hover_nested: None,
            pointer: None,
            hover_target: None,
            peek: None,
            peek_left: None,
            zooms: Vec::new(),
            scan_focus: ScanFocus::new(),
            scanning: true,
            scan_id,
            entries_scanned: 0,
            last_read: None,
            running: Arc::new(AtomicBool::new(true)),
            scan_started: Instant::now(),
            scan_took: None,
            message: None,
            rescanner: None,
            rescans: Rescans::default(),
            refiner: None,
            deleting: None,
            deletions: 0,
            preview_for: None,
            preview_generation: 0,
            preview: Preview::None,
        }
    }

    /// This viewer on `root` instead, about to be scanned: a new one, with what the user and the
    /// window had set up, the old scan stopped and its tree freed off this thread. The numbers
    /// go on from the old ones' — the scan's, the deletes', the previews' — so that no answer
    /// still on its way from before is taken for one asked now.
    pub(crate) fn start_over(&mut self, root: &Path) {
        self.stop_scan();
        self.cancel_rescans();
        let mut fresh = Self::new(root, self.tree.shown, self.scan_id + 1);
        fresh.sidebar = self.sidebar;
        fresh.free_space = self.free_space;
        fresh.volume_free = self.volume_free;
        fresh.tree_view = self.tree_view;
        fresh.top_inset = self.top_inset;
        fresh.steady = self.steady;
        fresh.animation = self.animation;
        fresh.second_pass = self.second_pass;
        fresh.clipboard = self.clipboard.take();
        fresh.deletions = self.deletions;
        fresh.preview_generation = self.preview_generation;
        if let Some(scale) = self.pixel_scale {
            fresh.set_pixel_scale(scale);
        }
        let bounds = self.layout.bounds;
        fresh.resize(bounds.w, bounds.h);
        let old = ::std::mem::replace(self, fresh);
        drop_later(ManuallyDrop::into_inner(old.tree));
    }

    /// Stop the scan and every rescan, as the window closes.
    pub fn stop_scan(&self) {
        if let Some(check) = self.deleting().filter(|active| active.preparing) {
            check.cancel();
        }
        self.running.store(false, Ordering::Release);
    }

    /// The list as a tree and the treemap nested, for a viewer that draws rows with their
    /// depth and tiles inside tiles.
    pub fn set_tree_view(&mut self, on: bool) {
        self.tree_view = on;
        if !on {
            self.expansion.clear();
            self.rebuild_rows();
        }
        self.rebuild_nested(Instant::now());
        self.sync_board();
        self.want_visible_archives();
    }

    /// Allow rescans, which `rescanner` runs.
    pub fn enable_rescans(&mut self, rescanner: Rescanner) {
        self.rescanner = Some(rescanner);
    }

    /// Copy paths through `clipboard` — [`libduscape::clipboard::copy`], or a record in a
    /// test. Once set, every change to the marks copies their paths, as the terminal viewer
    /// does; a viewer that copies through its toolkit instead leaves this unset and asks for
    /// [`Viewer::target_paths`].
    pub fn set_clipboard(&mut self, clipboard: impl FnMut(&str) -> bool + Send + 'static) {
        self.clipboard = Some(Box::new(clipboard));
    }

    /// What copied paths are relative to; the working directory unless told otherwise.
    pub fn set_working_dir(&mut self, working_dir: Option<PathBuf>) {
        self.working_dir = working_dir;
    }

    pub fn root(&self) -> &Path {
        &self.tree.path_in_filesystem
    }

    /// The folder shown, as the scan follows it: for [`crate::scan::spawn`].
    #[must_use]
    pub fn scan_focus(&self) -> ScanFocus {
        self.scan_focus.clone()
    }
}

mod layout;
mod list;
mod marking;
mod navigation;
mod pointer;
mod relayout;
mod removal;
mod scanning;
#[cfg(test)]
mod tests;
mod tween;
mod words;
pub use relayout::{
    Dust, FREE_SPACE_COLOR, PURGEABLE_COLOR, SPECK_SHADE, UNSCANNED_COLOR, darker, depth_shade,
    entry_color, folder_color, lighter, tile_color,
};
pub use tween::TWEEN;
pub(crate) use words::last_name;
pub use words::{describe, summary};

/// The volume whose root is `path`: its free bytes and its used, or `None` when `path` is no
/// volume's root. Both are asked, the used for the share of it the scan has not found yet.
fn volume_space(path: &Path) -> Option<(u64, u64)> {
    Some((
        libduscape::os::volume_free(path)?,
        libduscape::os::volume_used(path)?,
    ))
}
