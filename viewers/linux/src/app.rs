//! The window's controller: one loop over messages from the X server, the scan, rescans and the
//! previewer, each turned into a call on the shared `Viewer` and, when something changed, one
//! frame drawn and put up.

use ::std::io::Cursor;
use ::std::path::{Path, PathBuf};
use ::std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use ::std::time::{Duration, Instant};

use crate::backend::{self, Backend, Button, Input, Mods, keys};
use crate::canvas::{Canvas, Rgba};
use crate::draw::{self, TitleButton};
use crate::font::Fonts;
use crate::trash;
use duscape_viewer::chooser::{Answer, Chooser, Target};
use duscape_viewer::deleting::{self, Ended, Question, REDRAW_EVERY};
use duscape_viewer::input::{Asked, Clicks, Key, Pressed};
use duscape_viewer::menu::{Action, Entry, Platform};
use duscape_viewer::passes::{Paints, paint_times};
use duscape_viewer::preview::Previewer;
use duscape_viewer::scan::{self, Report};
use duscape_viewer::state::{IDLE, Preview, Rect, Viewer, part_at};
use libduscape::model::SizeKind;
use libduscape::{FileToDelete, ScanOptions};

/// The window's starting size and its minimum, in points.
const WINDOW_SIZE: (f64, f64) = (1180.0, 760.0);
const MIN_SIZE: (f64, f64) = (520.0, 340.0);
/// Pictures are shrunk to this many pixels a side once decoded, so that drawing one is cheap.
const PICTURE_SIDE: u32 = 1024;
/// The title bar the app draws where the windowing system draws none, in points.
pub const TITLE_BAR: f64 = 32.0;

/// What comes to the loop.
pub enum Msg {
    Input(Input, Instant),
    /// From the scan of this number, or a rescan of what it found.
    Scan(u64, Report),
    Preview(u64, Preview, Option<Rgba>),
    Prepared(bool, deleting::Prepared),
    /// A delete has ended: the scan it was started under, the delete's id, how each entry went.
    Deleted(u64, u64, Vec<Ended>),
    /// Time to draw again: a status message has run its course.
    Tick,
    /// Write the window to `DUSCAPE_SNAPSHOT` and quit.
    Snapshot,
}

/// What is over the window, if anything.
enum Dialog {
    None,
    /// A question before removing files: answered by the buttons, Enter/`y`, or Esc/`n`.
    Confirm {
        files: Vec<FileToDelete>,
        permanently: bool,
        question: Question,
        presented: Option<Instant>,
    },
    Notice {
        title: String,
        detail: String,
    },
}

impl Dialog {
    fn confirm(files: Vec<FileToDelete>, permanently: bool) -> Self {
        Self::Confirm {
            question: deleting::confirmation(&files, permanently),
            files,
            permanently,
            presented: None,
        }
    }

    fn presented(&mut self, at: Instant) {
        if let Self::Confirm { presented, .. } = self {
            presented.get_or_insert(at);
        }
    }

    /// Input may already be queued when preparation finishes, or arrive during the paint.
    /// Only an affirmative answer received after this question's first frame counts.
    fn response(&self, input: Input, received: Instant, buttons: &[(Rect, bool)]) -> Option<bool> {
        let yes = match input {
            Input::Key { keysym, repeat, .. } => match (keysym, char::from_u32(keysym)) {
                (keys::RETURN | keys::KP_ENTER, _) | (_, Some('y' | 'Y')) if !repeat => true,
                (keys::ESCAPE, _) | (_, Some('n' | 'N' | 'q')) => false,
                _ => return None,
            },
            Input::Button {
                button: Button::Left,
                x,
                y,
                ..
            } => part_at(buttons, x, y)?,
            _ => return None,
        };
        match self {
            Self::None => None,
            Self::Confirm { presented, .. } if yes => presented
                .is_some_and(|shown| received > shown)
                .then_some(true),
            _ => Some(yes),
        }
    }
}

/// The context menu, while it is open: where it was opened, what it offers (from
/// `Viewer::context_menu`), and the item under the pointer or the keyboard.
struct Popup {
    at: (f64, f64),
    entries: Vec<Entry>,
    hover: Option<usize>,
    targets: Vec<(libduscape::preview::Target, bool)>,
}

impl Popup {
    // Include the cursor too: Open acts on it while Copy and Delete use
    // the marks. A rescan can replace either without any more user input.
    fn targets(viewer: &Viewer) -> Vec<(libduscape::preview::Target, bool)> {
        let mut rows = viewer.target_rows();
        if let Some(cursor) = viewer.cursor_entry() {
            rows.push(cursor.path.clone());
        }
        rows.iter()
            .map(|row| {
                let folder = matches!(
                    viewer.tree.get_current_folder().path(row),
                    Some(libduscape::model::FileOrFolder::Folder(_))
                );
                (
                    libduscape::preview::Target::in_tree(&viewer.tree, row),
                    folder,
                )
            })
            .collect()
    }

    fn chosen(&self, viewer: &Viewer, index: usize) -> Option<Action> {
        let action = self.entries.get(index)?.chosen()?;
        (self.targets == Self::targets(viewer)).then_some(action)
    }
}

/// What the context menu offers here beyond every viewer's items.
const PLATFORM: Platform = Platform {
    reveal: "Show in File Manager",
    quick_look: false,
    pathname: false,
    trash: true,
    // No menu bar or window menu to hold them: the context menu does (and F1, About).
    about: true,
};

/// The key that does what a menu item does, shown beside it.
fn key_hint(action: Action) -> Option<&'static str> {
    Some(match action {
        Action::Open => "Enter",
        Action::CopyPath => "Ctrl+C",
        Action::CopyFullPath => "Ctrl+Shift+C",
        Action::Rescan => "r",
        Action::RescanAll => "R",
        Action::Trash => "d",
        Action::Delete => "D",
        _ => return None,
    })
}

pub struct App {
    /// Which layout was last drawn in full, and so whether a frame may hurry.
    paints: Paints,
    backend: Box<dyn Backend>,
    canvas: Canvas,
    fonts: Fonts,
    viewer: Viewer,
    /// Opened with no folder, or from the path bar's button: the volumes to choose from,
    /// until one is chosen or, over a scan, the chooser is cancelled. The viewer meanwhile is
    /// an empty one on the home folder, for the layout's sake, or the scan the button was on.
    chooser: Option<Chooser>,
    /// Where the last frame drew the chooser's rows, for clicks.
    chooser_rows: Vec<(Rect, usize)>,
    picture: Option<Rgba>,
    dialog: Dialog,
    /// Where the last frame drew the breadcrumbs, the dialog's buttons and the title bar's, for
    /// clicks.
    crumbs: Vec<(Rect, usize)>,
    buttons: draw::Buttons,
    title_buttons: Vec<(Rect, TitleButton)>,
    popup: Option<Popup>,
    /// Where the last frame drew the menu's items, and each one's index in its entries.
    popup_rows: Vec<(Rect, usize)>,
    options: ScanOptions,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    previewer: Previewer,
    clicks: Clicks,
    focused: bool,
    dirty: bool,
    /// Outline batches taken into the tree and not yet laid out: done once for all that
    /// arrived together, since a relayout (the nesting with it) costs more than a batch.
    outline_behind: bool,
    quit: bool,
    title: String,
    /// When a `Tick` is already on its way.
    tick_due: Option<Instant>,
    snapshot: Option<PathBuf>,
}

impl App {
    /// The window: on `root`, scanning at once, or with no folder offering the volumes.
    pub fn new(root: Option<&Path>, options: ScanOptions) -> Result<Self, String> {
        let fonts = Fonts::system()?;
        let (tx, rx) = channel();
        let events = tx.clone();
        let backend = backend::open("duscape", WINDOW_SIZE, MIN_SIZE, move |input| {
            let _ = events.send(Msg::Input(input, Instant::now()));
        })?;
        let (width, height, scale) = backend.size();
        let canvas = Canvas::new(
            (width * scale).round() as usize,
            (height * scale).round() as usize,
            scale,
        );
        let deliver = tx.clone();
        let previewer = Previewer::spawn(move |generation, loaded| {
            let (preview, picture) = loaded.shown(decode_picture);
            let _ = deliver.send(Msg::Preview(generation, preview, picture));
        });
        let kind = if options.show_apparent_size {
            SizeKind::Apparent
        } else {
            SizeKind::Disk
        };
        let placeholder = duscape_viewer::chooser::home().unwrap_or_else(|| PathBuf::from("/"));
        let mut viewer = Viewer::new(root.unwrap_or(&placeholder), kind, 0);
        if !backend.decorated() {
            viewer.top_inset = TITLE_BAR;
        }
        // The treemap in the screen's pixels: every entry big enough to see gets a tile.
        viewer.set_pixel_scale(scale);
        viewer.defer_to_second_pass(true);
        viewer.set_tree_view(true);
        viewer.resize(width, height);
        let mut app = Self {
            viewer,
            chooser: root.is_none().then(|| Chooser::new(false)),
            chooser_rows: Vec::new(),
            backend,
            canvas,
            fonts,
            picture: None,
            dialog: Dialog::None,
            crumbs: Vec::new(),
            buttons: Vec::new(),
            title_buttons: Vec::new(),
            popup: None,
            popup_rows: Vec::new(),
            options,
            tx,
            rx,
            previewer,
            clicks: Clicks::default(),
            focused: true,
            dirty: true,
            paints: Paints::default(),
            outline_behind: false,
            quit: false,
            title: String::new(),
            tick_due: None,
            snapshot: ::std::env::var_os("DUSCAPE_SNAPSHOT").map(PathBuf::from),
        };
        if let Some(root) = root {
            app.start_scan(root);
        }
        Ok(app)
    }

    /// The loop. Returns when the window is closed.
    pub fn run(mut self) -> Result<(), String> {
        self.render()?;
        // `DUSCAPE_SNAPSHOT` with no folder: the chooser is the frame to write.
        if self.chooser.is_some() && self.snapshot.is_some() {
            let _ = self.tx.send(Msg::Snapshot);
        }
        // When what is shown last changed: the second pass waits for `IDLE` after it, as the
        // other windows' timers do, each change putting it off again — not each message, since
        // one that changes nothing is no reason to wait longer.
        let mut changed_at = Instant::now();
        loop {
            // While the second pass is owed, the wait is only until changes have stopped: then
            // the second pass, and a frame with it in full. And while the pointer rests on a
            // tile, or has just left one, until the details panel is to follow it.
            let second_pass = self
                .paints
                .owed(&self.viewer)
                .then(|| IDLE.saturating_sub(changed_at.elapsed()));
            // And while a delete runs, until its box is shown and then each time it moves.
            let deleting = self
                .viewer
                .deleting()
                .map(|deletion| deletion.shown_in().unwrap_or(REDRAW_EVERY));
            let wait = [second_pass, self.viewer.peek_due(), deleting]
                .into_iter()
                .flatten()
                .min();
            let msg = if let Some(wait) = wait {
                match self.rx.recv_timeout(wait) {
                    Ok(msg) => msg,
                    Err(RecvTimeoutError::Timeout) => {
                        if second_pass.is_some()
                            && changed_at.elapsed() >= IDLE
                            && self.paints.owed(&self.viewer)
                        {
                            self.paints.second_pass(&mut self.viewer);
                            self.changed();
                        }
                        if self.viewer.peek_tick() {
                            self.changed();
                        }
                        if self
                            .viewer
                            .deleting()
                            .is_some_and(duscape_viewer::deleting::Deletion::shown)
                        {
                            self.dirty = true;
                        }
                        if self.dirty {
                            self.render()?;
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match self.rx.recv() {
                    Ok(msg) => msg,
                    Err(_) => break,
                }
            };
            self.handle(msg);
            // Whatever else has arrived meanwhile, before drawing once for all of it.
            while let Ok(msg) = self.rx.try_recv() {
                self.handle(msg);
            }
            if ::std::mem::take(&mut self.outline_behind) {
                self.viewer.catch_up();
                self.changed();
            }
            if self.quit {
                break;
            }
            if self.dirty {
                changed_at = Instant::now();
                self.render()?;
            }
        }
        self.viewer.stop_scan();
        Ok(())
    }

    /// A frame's time and what it drew, on stderr (`DUSCAPE_PAINT_TIMES`).
    fn report_paint(&self, started: Instant, complete: bool) {
        eprintln!(
            "paint {:.2} ms, {} tiles, {} nested, {} specks{}",
            started.elapsed().as_secs_f64() * 1000.0,
            self.viewer.board.tiles.len(),
            self.viewer.nested().len(),
            self.viewer.dust().len(),
            if complete { "" } else { ", labels cut" }
        );
    }

    fn render(&mut self) -> Result<(), String> {
        self.dirty = false;
        if let Some(chooser) = &self.chooser {
            let below = self.chooser_bounds();
            self.chooser_rows = draw::chooser(&mut self.canvas, &self.fonts, below, chooser);
            self.crumbs = Vec::new();
            self.popup_rows = Vec::new();
            self.draw_dialog();
            return self.finish_frame("duscape");
        }
        let started = Instant::now();
        let (crumbs, complete) = draw::frame(
            &mut self.canvas,
            &self.fonts,
            &self.viewer,
            self.picture.as_ref(),
            self.focused,
            self.paints.in_full(&self.viewer),
        );
        self.crumbs = crumbs;
        self.paints.painted(&self.viewer, complete);
        if paint_times() {
            self.report_paint(started, complete);
        }
        let bounds = self.viewer.layout.bounds;
        self.popup_rows = match &self.popup {
            Some(popup) => {
                let entries: Vec<_> = popup
                    .entries
                    .iter()
                    .map(|entry| {
                        let hint = match entry {
                            Entry::Item { action, .. } => key_hint(*action),
                            Entry::Separator => None,
                        };
                        (entry.clone(), hint)
                    })
                    .collect();
                draw::menu(
                    &mut self.canvas,
                    &self.fonts,
                    bounds,
                    popup.at,
                    &entries,
                    popup.hover,
                )
            }
            None => Vec::new(),
        };
        self.draw_dialog();
        if let Some(deletion) = self.viewer.deleting().filter(|deletion| deletion.shown()) {
            draw::deletion(&mut self.canvas, &self.fonts, bounds, deletion);
        }
        self.finish_frame(&self.viewer.window_title())
    }

    /// The question or notice over whatever else is drawn, the chooser too: a row of it may be
    /// a volume since unplugged.
    fn draw_dialog(&mut self) {
        let bounds = self.viewer.layout.bounds;
        self.buttons = match &self.dialog {
            Dialog::None => Vec::new(),
            Dialog::Confirm {
                permanently,
                question,
                ..
            } => draw::dialog(
                &mut self.canvas,
                &self.fonts,
                bounds,
                &question.title,
                &question.detail,
                Some(question.verb),
                *permanently,
            ),
            Dialog::Notice { title, detail } => draw::dialog(
                &mut self.canvas,
                &self.fonts,
                bounds,
                title,
                detail,
                None,
                false,
            ),
        };
    }

    /// The title bar if the app draws one, the frame presented, and the title set.
    fn finish_frame(&mut self, title: &str) -> Result<(), String> {
        let bounds = self.viewer.layout.bounds;
        self.title_buttons = if self.viewer.top_inset > 0.0 {
            draw::title_bar(
                &mut self.canvas,
                &self.fonts,
                Rect::new(0.0, 0.0, bounds.w, self.viewer.top_inset),
                title,
                self.focused,
            )
        } else {
            Vec::new()
        };
        self.backend.present(&self.canvas)?;
        if self.canvas.width > 0 && self.canvas.height > 0 {
            self.dialog.presented(Instant::now());
        }
        if title != self.title {
            self.backend.set_title(title)?;
            self.title = title.to_string();
        }
        if let Some(left) = self.viewer.message_left() {
            self.tick_in(left + Duration::from_millis(30));
        }
        Ok(())
    }

    /// Arrange a `Tick` in `after`, unless one is due sooner.
    fn tick_in(&mut self, after: Duration) {
        let due = Instant::now() + after;
        if self.tick_due.is_some_and(|already| already <= due) {
            return;
        }
        self.tick_due = Some(due);
        let tx = self.tx.clone();
        let _ = ::std::thread::Builder::new()
            .name("ticker".to_string())
            .spawn(move || {
                ::std::thread::sleep(after);
                let _ = tx.send(Msg::Tick);
            });
    }

    // ---------------------------------------------------------------- messages

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Input(input, received) => self.input(input, received),
            Msg::Scan(scan_id, report) => self.scan_report(scan_id, report),
            Msg::Preview(generation, preview, picture) => {
                if self.viewer.preview_ready(generation, preview) {
                    self.picture = picture;
                    self.dirty = true;
                }
            }
            Msg::Prepared(permanently, reply) => {
                self.dirty = true;
                if let Some(result) = self.viewer.prepared(reply) {
                    self.dialog = match result {
                        Ok(files) => Dialog::confirm(files, permanently),
                        Err(detail) => Dialog::Notice {
                            title: "This cannot be deleted".to_string(),
                            detail,
                        },
                    };
                }
            }
            Msg::Deleted(scan_id, id, ended) => {
                if scan_id != self.viewer.scan_id {
                    return;
                }
                if let Some(failure) = self.viewer.delete_done(id, &ended) {
                    self.dialog = Dialog::Notice {
                        title: failure.title,
                        detail: failure.detail,
                    };
                }
                self.changed();
            }
            Msg::Tick => {
                self.tick_due = None;
                self.dirty = true;
            }
            Msg::Snapshot => {
                if let Some(path) = self.snapshot.take() {
                    if let Err(error) = self.render().and_then(|()| self.write_snapshot(&path)) {
                        eprintln!("duscape-linux: snapshot: {error}");
                    }
                    self.quit = true;
                }
            }
        }
    }

    /// After the viewer changed: ask for the preview of what is now in hand, and draw.
    fn changed(&mut self) {
        if let Some((generation, path)) = self.viewer.wanted_preview() {
            self.picture = None;
            self.previewer.request(generation, path);
        } else if matches!(self.viewer.preview, Preview::None) {
            self.picture = None;
        }
        self.dirty = true;
    }

    fn input(&mut self, input: Input, received: Instant) {
        // While a delete runs, Esc or the box's Cancel stops it and no other key or click is
        // taken: the tree still holds what is going. The window's own events go on.
        if self.viewer.deleting().is_some() {
            let cancel = match input {
                // The app's own title bar stays the window's: close, minimise, drag.
                Input::Button { y, .. } if y < self.viewer.top_inset => {
                    return self.window_input(input);
                }
                Input::Key {
                    keysym: keys::ESCAPE,
                    ..
                } => {
                    self.viewer.cancel_delete();
                    true
                }
                Input::Button {
                    button: Button::Left,
                    x,
                    y,
                    ..
                } => self.viewer.press_while_deleting(x, y),
                Input::Key { .. } | Input::Button { .. } | Input::Motion { .. } => false,
                _ => return self.window_input(input),
            };
            self.dirty |= cancel;
            return;
        }
        if !matches!(self.dialog, Dialog::None)
            && matches!(input, Input::Key { .. } | Input::Button { .. })
        {
            if let Some(confirmed) = self.dialog.response(input, received, &self.buttons) {
                self.answer(confirmed);
            }
            return;
        }
        self.window_input(input);
    }

    fn window_input(&mut self, input: Input) {
        match input {
            Input::Redraw => self.dirty = true,
            Input::Resized {
                width,
                height,
                scale,
            } => {
                let (w, h) = (
                    (width * scale).round() as usize,
                    (height * scale).round() as usize,
                );
                if (w, h) != (self.canvas.width, self.canvas.height) || scale != self.canvas.scale {
                    self.canvas.scale = scale;
                    self.canvas.resize(w, h);
                }
                self.viewer.set_pixel_scale(scale);
                let started = Instant::now();
                self.viewer.resize(width, height);
                if paint_times() {
                    eprintln!(
                        "layout {:.2} ms, second pass owed: {}",
                        started.elapsed().as_secs_f64() * 1000.0,
                        self.viewer.second_pass_owed()
                    );
                }
                self.dirty = true;
            }
            Input::Decorated(decorated) => {
                self.viewer.top_inset = if decorated { 0.0 } else { TITLE_BAR };
                let bounds = self.viewer.layout.bounds;
                self.viewer.resize(bounds.w, bounds.h);
                self.dirty = true;
            }
            Input::Key { keysym, mods, .. } => self.key(keysym, mods),
            Input::Button { button, x, y, mods } => self.button(button, x, y, mods),
            Input::Motion { x, y } if self.popup.is_some() => self.popup_hover(x, y),
            Input::Motion { x, y } if self.chooser.is_some() => {
                let bounds = self.chooser_bounds();
                if let Some(chooser) = &mut self.chooser
                    && chooser.hover_at(bounds, x, y)
                {
                    self.dirty = true;
                }
            }
            Input::Motion { x, y } => {
                if matches!(self.dialog, Dialog::None) && self.viewer.hover_at(x, y) {
                    self.dirty = true;
                }
            }
            Input::Leave => {
                // Nothing is under a pointer that has gone: the row, the tile and the nested
                // tile it was over all let go.
                if self.viewer.hover_at(-1.0, -1.0) {
                    self.dirty = true;
                }
            }
            Input::Focus(focused) => {
                self.focused = focused;
                // A menu closes when its window loses the keyboard, as a toolkit's does.
                if !focused {
                    self.popup = None;
                }
                self.dirty = true;
            }
            Input::Close => self.quit = true,
        }
    }

    // ---------------------------------------------------------------- keys

    fn key(&mut self, keysym: u32, mods: Mods) {
        let (shift, control) = (mods.shift, mods.control);
        let ch = char::from_u32(keysym).filter(|_| keysym < 0x100);
        if self.popup.is_some() {
            return self.popup_key(keysym);
        }
        if self.chooser.is_some() {
            return self.chooser_key(keysym, ch);
        }
        match (keysym, control, ch) {
            (keys::F1, ..) => return self.show_about(),
            (_, true, Some('q' | 'Q' | 'w' | 'W')) | (_, false, Some('q')) => {
                self.quit = true;
                return;
            }
            _ => {}
        }
        let Some(key) = shared_key(keysym) else {
            return;
        };
        match self.viewer.key(key, shift, control) {
            Asked::Done => self.changed(),
            Asked::CopyPaths { absolute } => self.copy_paths(absolute),
            Asked::Remove { permanently } => self.remove(permanently),
            Asked::NotAKey => {}
        }
    }

    // ---------------------------------------------------------------- the mouse

    fn button(&mut self, button: Button, x: f64, y: f64, mods: Mods) {
        if self.popup.is_some() {
            return self.popup_click(button, x, y, mods);
        }
        if y < self.viewer.top_inset {
            self.title_bar_click(button, x, y);
            return;
        }
        if self.chooser.is_some() {
            if button == Button::Left
                && let Some(index) = part_at(&self.chooser_rows, x, y)
            {
                self.choose_row(index);
            }
            return;
        }
        match button {
            Button::Left => self.left_click(x, y, mods),
            Button::Right => self.open_popup(x, y),
            Button::WheelUp | Button::WheelDown => {
                if self.viewer.wheel(button == Button::WheelUp, x, y) {
                    self.changed();
                }
            }
            Button::Back if self.viewer.go_up() => self.changed(),
            Button::Back | Button::Other => {}
        }
    }

    /// The chooser's keys, and `q` to quit from it as from the scan.
    fn chooser_key(&mut self, keysym: u32, ch: Option<char>) {
        let bounds = self.chooser_bounds();
        let Some(chooser) = &mut self.chooser else {
            return;
        };
        let answer = shared_key(keysym).map_or(Answer::NotAKey, |key| chooser.key(key, bounds));
        match answer {
            Answer::Moved => self.dirty = true,
            Answer::Row(row) => self.choose_row(row),
            Answer::Cancel => self.close_chooser(),
            Answer::Close => self.quit = true,
            Answer::NotAKey => self.quit |= ch == Some('q'),
        }
    }

    /// The path bar's button: the chooser over the scan, with a way back to it.
    fn open_chooser(&mut self) {
        self.chooser = Some(Chooser::new(false).with_cancel(self.viewer.root()));
        self.dirty = true;
    }

    /// Back from the chooser to the scan under it.
    fn close_chooser(&mut self) {
        self.chooser = None;
        self.changed();
    }

    /// Where the chooser is drawn: the window under the app's title bar, if it draws one.
    fn chooser_bounds(&self) -> Rect {
        let bounds = self.viewer.layout.bounds;
        Rect::new(
            bounds.x,
            bounds.y + self.viewer.top_inset,
            bounds.w,
            (bounds.h - self.viewer.top_inset).max(0.0),
        )
    }

    /// The chooser's row `index` chosen: scan it.
    fn choose_row(&mut self, index: usize) {
        let target = self
            .chooser
            .as_ref()
            .and_then(|chooser| chooser.target(index))
            .cloned();
        match target {
            Some(Target::Scan(path)) => self.start_scan(&path),
            Some(Target::Cancel) => self.close_chooser(),
            // No dialog here: the Linux window lists no such row.
            Some(Target::Dialog) | None => {}
        }
    }

    fn left_click(&mut self, x: f64, y: f64, mods: Mods) {
        let second = self.clicks.second(Instant::now(), x, y);
        let mods = duscape_viewer::state::Mods {
            toggle: mods.control,
            range: mods.shift,
        };
        match self.viewer.press(x, y, mods, second, &self.crumbs) {
            Pressed::OpenChooser => self.open_chooser(),
            Pressed::Done | Pressed::File => self.changed(),
            Pressed::Nothing => {}
        }
    }

    /// The title bar the app draws: its buttons, a drag to move, a double-click to maximise.
    fn title_bar_click(&mut self, button: Button, x: f64, y: f64) {
        if button != Button::Left {
            return;
        }
        if let Some(which) = part_at(&self.title_buttons, x, y) {
            match which {
                TitleButton::Close => self.quit = true,
                TitleButton::Maximize => self.backend.toggle_maximize(),
                TitleButton::Minimize => self.backend.minimize(),
            }
            return;
        }
        if self.clicks.second(Instant::now(), x, y) {
            self.backend.toggle_maximize();
        } else {
            self.backend.begin_move();
        }
    }

    // ---------------------------------------------------------------- scanning

    fn start_scan(&mut self, root: &Path) {
        let root = match scan::folder(root) {
            Ok(root) => root,
            Err(path) => {
                self.dialog = Dialog::Notice {
                    title: "This is not a folder".to_string(),
                    detail: path,
                };
                self.dirty = true;
                return;
            }
        };
        self.chooser = None;
        let tx = self.tx.clone();
        self.viewer
            .scan(&root, self.options, move |scan_id, report| {
                let _ = tx.send(Msg::Scan(scan_id, report));
            });
        self.changed();
    }

    fn scan_report(&mut self, scan_id: u64, report: Report) {
        match self.viewer.current(scan_id, report) {
            Some(Report::Batch(summaries)) => {
                self.viewer.absorb_summaries(summaries);
                self.outline_behind = true;
            }
            Some(Report::Refined(generation, found, left)) => {
                self.viewer.refined(generation, found, left);
                self.changed();
            }
            Some(Report::Done(tree, small)) => {
                self.viewer.finish_scan_with(*tree, small);
                self.changed();
                if self.snapshot.is_some() {
                    // Long enough for the preview of what is in hand to arrive.
                    let tx = self.tx.clone();
                    ::std::thread::spawn(move || {
                        ::std::thread::sleep(Duration::from_millis(500));
                        let _ = tx.send(Msg::Snapshot);
                    });
                }
            }
            Some(Report::Rescanned(id, outcome)) => {
                self.viewer.rescan_done(id, outcome);
                self.changed();
            }
            None => {}
        }
    }

    /// The canvas as a PNG at `path`: a way to look at the drawing without a screen.
    fn write_snapshot(&self, path: &Path) -> Result<(), String> {
        let (w, h) = (self.canvas.width as u32, self.canvas.height as u32);
        let image = image::RgbImage::from_fn(w, h, |x, y| {
            let pixel = self.canvas.pixels[y as usize * self.canvas.width + x as usize];
            image::Rgb([(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8])
        });
        image.save(path).map_err(|error| error.to_string())
    }

    // ---------------------------------------------------------------- acting on entries

    /// Copy the marked entries' paths, or the one in hand's, quoted for the shell — relative to
    /// the working directory unless `absolute` (`Viewer::copied_paths`): through a clipboard
    /// tool if there is one, else this window holds the selection.
    fn copy_paths(&mut self, absolute: bool) {
        let Some((text, label)) = self.viewer.copied_paths(absolute) else {
            return;
        };
        let copied = libduscape::clipboard::copy(&text) || self.backend.copy(&text);
        self.viewer.say(if copied {
            format!("{label} {text}")
        } else {
            "Could not copy to the clipboard".to_string()
        });
        self.dirty = true;
    }

    /// Ask before moving the targets to the Trash, or deleting them for good.
    fn remove(&mut self, permanently: bool) {
        self.dirty = true;
        let tx = self.tx.clone();
        if let Err(detail) = self.viewer.prepare_delete(move |reply| {
            let _ = tx.send(Msg::Prepared(permanently, reply));
        }) {
            self.dialog = Dialog::Notice {
                title: "Could not check the selection".to_string(),
                detail,
            };
        }
    }

    /// The dialog was answered.
    fn answer(&mut self, confirmed: bool) {
        let dialog = ::std::mem::replace(&mut self.dialog, Dialog::None);
        self.dirty = true;
        let Dialog::Confirm {
            files, permanently, ..
        } = dialog
        else {
            return;
        };
        if !confirmed {
            return;
        }
        let (tx, scan_id) = (self.tx.clone(), self.viewer.scan_id);
        let done = move |id, ended| {
            let _ = tx.send(Msg::Deleted(scan_id, id, ended));
        };
        let started = if permanently {
            self.viewer
                .start_delete(files, true, deleting::for_good, done)
        } else {
            self.viewer.start_delete(
                files,
                false,
                |file, tally| deleting::moving(file, tally, trash::trash),
                done,
            )
        };
        if let Err(error) = started {
            self.dialog = Dialog::Notice {
                title: "Could not remove".to_string(),
                detail: error,
            };
        }
        self.changed();
    }
}

// ---------------------------------------------------------------- the context menu

impl App {
    /// A right-click: the entry under the pointer into hand (the marks kept if it is one of
    /// them), and the menu of what can be done with it.
    fn open_popup(&mut self, x: f64, y: f64) {
        if !self.viewer.context_click(x, y) {
            return;
        }
        let entries = self.viewer.context_menu(&PLATFORM);
        if !entries.is_empty() {
            self.popup = Some(Popup {
                at: (x, y),
                entries,
                hover: None,
                targets: Popup::targets(&self.viewer),
            });
        }
        self.changed();
    }

    fn popup_hover(&mut self, x: f64, y: f64) {
        let under = self.popup_item_at(x, y);
        if let Some(popup) = &mut self.popup
            && popup.hover != under
        {
            popup.hover = under;
            self.dirty = true;
        }
    }

    /// The item that can be chosen under a point.
    fn popup_item_at(&self, x: f64, y: f64) -> Option<usize> {
        let popup = self.popup.as_ref()?;
        part_at(&self.popup_rows, x, y).filter(|&index| popup.entries[index].chosen().is_some())
    }

    /// A click while the menu is open: an item is chosen; anywhere else closes the menu, and a
    /// right-click there opens it again on what is under it.
    fn popup_click(&mut self, button: Button, x: f64, y: f64, mods: Mods) {
        let on_menu = part_at(&self.popup_rows, x, y).is_some();
        if on_menu {
            if button == Button::Left
                && let Some(index) = self.popup_item_at(x, y)
            {
                self.choose(index);
            }
            return;
        }
        self.popup = None;
        self.dirty = true;
        match button {
            Button::Right => self.open_popup(x, y),
            Button::Left => self.button(button, x, y, mods),
            _ => {}
        }
    }

    /// ↑ and ↓ move through the items that can be chosen, Enter chooses, Esc closes.
    fn popup_key(&mut self, keysym: u32) {
        let Some(popup) = &mut self.popup else {
            return;
        };
        let choosable: Vec<usize> = (0..popup.entries.len())
            .filter(|&index| popup.entries[index].chosen().is_some())
            .collect();
        let at = popup
            .hover
            .and_then(|hover| choosable.iter().position(|&index| index == hover));
        match keysym {
            keys::DOWN | keys::KP_DOWN => {
                let next = at.map_or(0, |at| (at + 1) % choosable.len().max(1));
                popup.hover = choosable.get(next).copied();
            }
            keys::UP | keys::KP_UP => {
                let last = choosable.len().saturating_sub(1);
                let next = at.map_or(last, |at| at.checked_sub(1).unwrap_or(last));
                popup.hover = choosable.get(next).copied();
            }
            keys::RETURN | keys::KP_ENTER => {
                if let Some(index) = popup.hover {
                    return self.choose(index);
                }
            }
            keys::ESCAPE => self.popup = None,
            _ => return,
        }
        self.dirty = true;
    }

    /// Close the menu and carry out its item `index`.
    fn choose(&mut self, index: usize) {
        let Some(popup) = self.popup.take() else {
            return;
        };
        self.dirty = true;
        let Some(action) = popup.chosen(&self.viewer, index) else {
            return;
        };
        let failed = match action {
            Action::Open => self
                .viewer
                .open_in_hand()
                .and_then(|path| libduscape::launch::open(&path).err()),
            Action::Reveal => {
                let paths = self.viewer.reveal_paths();
                let paths: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
                libduscape::launch::reveal(&paths).err()
            }
            Action::CopyPath | Action::CopyFullPath => {
                return self.copy_paths(action == Action::CopyFullPath);
            }
            Action::Rescan => {
                self.viewer.rescan_selected();
                None
            }
            Action::RescanAll => {
                self.viewer.rescan_all();
                None
            }
            Action::Trash | Action::Delete => return self.remove(action == Action::Delete),
            Action::About => {
                self.show_about();
                None
            }
            Action::Licences => libduscape::about::licenses_file()
                .map_err(|error| error.to_string())
                .and_then(|path| libduscape::launch::open(&path))
                .err(),
            // Not offered here (`PLATFORM`).
            Action::QuickLook | Action::CopyPathname => None,
        };
        if let Some(error) = failed {
            self.viewer.say(error);
        }
        self.changed();
    }

    /// About duscape, in the window's notice dialog: `libduscape::about`'s lines.
    fn show_about(&mut self) {
        let mut lines = libduscape::about::lines();
        let title = lines.remove(0);
        lines.push(String::new());
        lines.push("The licences in full: Licences… in the right-click menu.".to_string());
        self.dialog = Dialog::Notice {
            title,
            detail: lines.join("\n"),
        };
        self.dirty = true;
    }
}

/// A picture for the preview as RGBA, decoded on the previewer's thread and shrunk to
/// `PICTURE_SIDE`, so that the window only ever scales something small.
fn decode_picture(bytes: Vec<u8>) -> Result<Rgba, String> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(40_000);
    limits.max_image_height = Some(40_000);
    limits.max_alloc = Some(512 * 1024 * 1024);
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    reader.limits(limits);
    let decoded = reader
        .decode()
        .map_err(|_| "which cannot be decoded here".to_string())?;
    let (w, h) = (decoded.width(), decoded.height());
    let shrink = f64::from(PICTURE_SIDE) / f64::from(w.max(h));
    let rgba = if shrink < 1.0 {
        let (nw, nh) = (
            ((f64::from(w) * shrink) as u32).max(1),
            ((f64::from(h) * shrink) as u32).max(1),
        );
        image::imageops::resize(
            &decoded.to_rgba8(),
            nw,
            nh,
            image::imageops::FilterType::Triangle,
        )
    } else {
        decoded.to_rgba8()
    };
    Ok(Rgba {
        width: rgba.width() as usize,
        height: rgba.height() as usize,
        data: rgba.into_raw(),
    })
}

/// The shared key a keysym is, if it is one: the keypad's as the main keys'.
fn shared_key(keysym: u32) -> Option<Key> {
    Some(match keysym {
        keys::LEFT | keys::KP_LEFT => Key::Left,
        keys::RIGHT | keys::KP_RIGHT => Key::Right,
        keys::UP | keys::KP_UP => Key::Up,
        keys::DOWN | keys::KP_DOWN => Key::Down,
        keys::PAGE_UP | keys::KP_PAGE_UP => Key::PageUp,
        keys::PAGE_DOWN | keys::KP_PAGE_DOWN => Key::PageDown,
        keys::HOME | keys::KP_HOME => Key::Home,
        keys::END | keys::KP_END => Key::End,
        keys::RETURN | keys::KP_ENTER => Key::Enter,
        keys::ESCAPE => Key::Escape,
        keys::BACKSPACE => Key::Backspace,
        keys::TAB | keys::ISO_LEFT_TAB => Key::Tab,
        keys::DELETE | keys::KP_DELETE => Key::Delete,
        keys::F5 => Key::F5,
        keys::KP_ADD => Key::Char('+'),
        keys::KP_SUBTRACT => Key::Char('-'),
        keys::KP_0 => Key::Char('0'),
        0..0x100 => Key::Char(char::from_u32(keysym)?),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_popup_cannot_act_on_a_fallback_selection() {
        let dir = std::env::temp_dir().join(format!("duscape-popup-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("remain")).unwrap();
        std::fs::write(dir.join("item.txt"), b"selected").unwrap();
        let options = ScanOptions {
            show_apparent_size: true,
            parallel: false,
            ..ScanOptions::default()
        };
        let mut viewer = Viewer::new(&dir, SizeKind::Apparent, 1);
        viewer.resize(1200., 800.);
        viewer.finish_scan(duscape_scan::scan_into_tree(&dir, options).0);
        let rect = viewer.layout.list.unwrap();
        assert!(viewer.context_click(rect.x + 42., rect.y + 0.5 * duscape_viewer::state::ROW));
        let popup = Popup {
            at: (rect.x, rect.y),
            entries: viewer.context_menu(&PLATFORM),
            hover: None,
            targets: Popup::targets(&viewer),
        };
        let copy = popup
            .entries
            .iter()
            .position(|item| item.chosen() == Some(Action::CopyFullPath))
            .unwrap();
        assert_eq!(popup.chosen(&viewer, copy), Some(Action::CopyFullPath));
        let (tx, rx) = channel();
        viewer.enable_rescans(duscape_scan::rescan::Rescanner::new(
            options,
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            move |id, result| {
                let _ = tx.send((id, result));
            },
        ));
        std::fs::remove_file(dir.join("item.txt")).unwrap();
        viewer.rescan_all();
        let (id, result) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        viewer.rescan_done(id, result);
        assert_eq!(viewer.cursor_entry().unwrap().entry.name, "remain");
        for index in 0..popup.entries.len() {
            assert_eq!(popup.chosen(&viewer, index), None);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_delete_requires_input_received_after_its_first_frame() {
        let key = |keysym| Input::Key {
            keysym,
            mods: Mods::default(),
            repeat: false,
        };
        let buttons = [(Rect::new(0., 0., 10., 10.), true)];
        let queued = Instant::now();
        let shown = queued + Duration::from_millis(1);
        let fresh = shown + Duration::from_millis(1);
        for permanently in [false, true] {
            for input in [
                key(keys::RETURN),
                key(keys::KP_ENTER),
                key(u32::from('y')),
                key(u32::from('Y')),
                Input::Button {
                    button: Button::Left,
                    x: 5.,
                    y: 5.,
                    mods: Mods::default(),
                },
            ] {
                // Either order of input and the preparation reply, drained in one frame.
                assert_eq!(Dialog::None.response(input, queued, &buttons), None);
                let mut question = Dialog::confirm(Vec::new(), permanently);
                assert_eq!(question.response(input, queued, &buttons), None);
                assert_eq!(
                    question.response(key(keys::ESCAPE), queued, &buttons),
                    Some(false)
                );
                question.presented(shown);
                // An event that arrived during painting may be received in the next batch.
                assert_eq!(question.response(input, queued, &buttons), None);
                assert_eq!(question.response(input, shown, &buttons), None);
                question.presented(fresh);
                if let Input::Key { keysym, mods, .. } = input {
                    // Holding a key through preparation can produce fresh timestamps
                    // for both X11's server repeats and Wayland's client repeats.
                    let held = Input::Key {
                        keysym,
                        mods,
                        repeat: true,
                    };
                    assert_eq!(question.response(held, fresh, &buttons), None);
                }
                assert_eq!(question.response(input, fresh, &buttons), Some(true));
            }
        }
    }
}
