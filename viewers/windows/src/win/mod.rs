//! The window: Win32 input turned into [`Viewer`] calls, and GDI drawing of what it says
//! ([`paint`]). Nothing here decides anything a test would want to check; that is the viewer's,
//! in `duscape-viewer`, shared with the macOS and Linux windows.
//!
//! The viewer works in points; the window multiplies by the screen's DPI scale to draw and
//! divides to hit-test, so every size here is the other viewers' too.
//!
//! Work off the window's thread — the scan, rescans, previews — reports by posting one
//! [`AppMsg`], boxed, to the window. One that arrives while a modal loop runs (a message box, the
//! context menu) is queued and handled when the handler that opened it returns, so a scan that
//! finishes under a dialog is not lost.

mod paint;

use ::std::cell::{Cell, RefCell};
use ::std::collections::VecDeque;
use ::std::ffi::{OsString, c_void};
use ::std::os::windows::ffi::OsStringExt;
use ::std::path::{Path, PathBuf};
use ::std::ptr::{null, null_mut};
use ::std::sync::Arc;
use ::std::sync::atomic::{AtomicBool, Ordering};
use ::std::time::Instant;

use clap::Parser;
use duscape_scan::rescan::{Outcome, Rescanner};
use duscape_viewer::chooser::{Chooser, Target};
use duscape_viewer::deleting::{self, DeletionLayout, Ended, REDRAW_EVERY};
use duscape_viewer::menu::{Action, Entry, Platform};
use duscape_viewer::passes::{Paints, paint_times, trace};
use duscape_viewer::scan;
use duscape_viewer::state::{
    Direction, Hit, IDLE, Jump, Mods, Preview, ROW, Rect, Viewer, drop_later,
};
use libduscape::model::SizeKind;
use libduscape::preview::{Reader, Ready};
use libduscape::{DirSummary, FileTree, ScanOptions};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, CreateBitmap, DeleteObject, GetDC, GetDeviceCaps, InvalidateRect, LOGPIXELSY,
    ReleaseDC, ScreenToClient, UpdateWindow,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F5, VK_HOME,
    VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::Shell::{
    BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW, SHGetPathFromIDListW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CREATESTRUCTW, CS_DBLCLKS, CW_USEDEFAULT, CreateIconIndirect, CreatePopupMenu,
    CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetClientRect, GetMessageW, GetSystemMenu, GetSystemMetrics, GetWindowLongPtrW, HICON,
    ICON_BIG, ICON_SMALL, ICONINFO, IDC_ARROW, IDI_APPLICATION, IDYES, KillTimer, LoadCursorW,
    LoadIconW, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, MSG, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW,
    SM_CXICON, SM_CXSMICON, SW_SHOW, SYSTEM_METRICS_INDEX, SendMessageW, SetProcessDPIAware,
    SetTimer, SetWindowLongPtrW, SetWindowTextW, ShowWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, TranslateMessage, WM_APP, WM_CHAR, WM_CREATE, WM_DESTROY, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP,
    WM_SETICON, WM_SIZE, WM_SYSCOMMAND, WM_TIMER, WM_XBUTTONUP, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    WS_VISIBLE,
};

use crate::cli::Opt;
use crate::elevate;
use crate::preview::{Picture, PreviewRequest, prepare_picture};

/// A report from a thread off the window's.
const WM_APP_MSG: u32 = WM_APP + 1;
/// Ticks while the status bar has a message to take down.
const FLASH_TIMER: usize = 1;
/// Fires at the end of the frame a batch of the outline came in, to lay the live view out for
/// the frame's batches (`scan::FRAME`). Laid out per batch, the elevated scan of a volume
/// (dozens of batches a second, 15–25 ms a relayout then) left the window answering nothing
/// until the scan ended; 100 ms after the first of a burst, the live view moved at 8 fps at
/// best, and a 16 ms timer after each — a Windows timer's 15.6 ms ticks making it up to 31 —
/// at 23.
const OUTLINE_TIMER: usize = 2;
/// Fires once input has stopped for `IDLE` while the second pass is owed — the viewer's
/// (the deeper nesting, the specks), or a paint's (the labels a first paint had no time for).
const SECOND_PASS_TIMER: usize = 3;
/// The details panel following the pointer, `PEEK` after it rests on a tile or leaves one.
const PEEK_TIMER: usize = 4;
/// Every `REDRAW_EVERY` while a delete runs: its box shown once it has run `SHOW_AFTER`, and its
/// count moving.
const DELETE_TIMER: usize = 5;
/// A mouse message's `wparam` flags for Ctrl and Shift held (`MK_CONTROL`, `MK_SHIFT`), named
/// here rather than taking in another `windows-sys` feature for two numbers.
const MK_SHIFT: usize = 0x0004;
const MK_CONTROL: usize = 0x0008;
/// How many rows one notch of the wheel scrolls the list.
const WHEEL_ROWS: isize = 3;

/// For the start-up timeline under `DUSCAPE_PAINT_TIMES` (`passes::trace`): whether the first
/// paint, and the first batch of the live outline, have been noted.
static FIRST_PAINT: AtomicBool = AtomicBool::new(false);
static FIRST_BATCH: AtomicBool = AtomicBool::new(false);

/// What a thread off the window's reports.
enum AppMsg {
    /// More of the live outline, from the scan numbered first (`Window::scans`).
    Summaries(u64, Vec<DirSummary>),
    /// The finished tree, from the scan numbered.
    Scanned(u64, Box<FileTree>),
    /// A rescan's outcome: the scan it belongs to, then the rescan's own id.
    Rescanned(u64, u64, Outcome),
    /// A preview decoded: the scan it was asked under, then the request's generation.
    Preview(u64, u64, Ready<Picture>),
    /// A delete has ended: the scan it was started under, the delete's id, how each entry went.
    Deleted(u64, u64, Vec<Ended>),
}

/// Post `message` to the window at `hwnd`. If it cannot be posted — the window is gone — the
/// message is dropped here rather than leaked.
fn post(hwnd: usize, message: AppMsg) {
    let raw = Box::into_raw(Box::new(message));
    // SAFETY: the pointer is reclaimed by the window procedure, or here if it never gets there.
    if unsafe { PostMessageW(hwnd as HWND, WM_APP_MSG, 0, raw as LPARAM) } == 0 {
        drop(unsafe { Box::from_raw(raw) });
    }
}

/// What the window holds.
struct Window {
    /// Its own handle, set once the window exists.
    hwnd: usize,
    viewer: Viewer,
    options: ScanOptions,
    reader: Option<Reader<PreviewRequest>>,
    /// Cleared when the window closes, or another folder is scanned, which stops the scan
    /// and any rescan.
    running: Arc<AtomicBool>,
    /// Counts scans: what one that has been replaced still reports is dropped by its number.
    scans: u64,
    /// Pixels per point: the screen's DPI over 96.
    scale: f64,
    /// The decoded picture behind `viewer.preview`, when that is a picture.
    picture: Option<Picture>,
    /// The breadcrumbs as last painted, in points, each with the depth it goes up to.
    crumbs: Vec<(Rect, usize)>,
    fonts: paint::Fonts,
    /// The frame's off-screen buffer, kept between paints (`paint::BackBuffer`).
    back_buffer: Option<paint::BackBuffer>,
    /// Outline batches have come in since the view was last laid out; `OUTLINE_TIMER` is set.
    outline_behind: bool,
    /// When the live view was last laid out for the outline: a batch a frame or more after it
    /// is laid out at once, one sooner when the frame is up.
    outline_laid_out: Instant,
    /// Which layout was last painted in full, and so whether a paint may hurry.
    paints: Paints,
    /// Opened with no folder, or from the path bar's button: the volumes to choose from,
    /// until one is chosen or, over a scan, the chooser is cancelled; the viewer meanwhile is
    /// an empty one on the home folder, for the layout's sake, or the scan the button was on.
    /// Its rows as last painted are in `crumbs`, each with its index.
    chooser: Option<Chooser>,
    /// `--no-elevate`: never ask to run as administrator for a volume chosen here.
    no_elevate: bool,
}

/// The preview panel's caption line and, under it, the area for the picture or text: in points.
pub(crate) fn preview_parts(info: Rect) -> (Rect, Rect) {
    let inner = info.inset(6.0, 6.0);
    let caption = Rect::new(inner.x, inner.y, inner.w, ROW);
    let body = Rect::new(
        inner.x,
        caption.bottom() + 2.0,
        inner.w,
        (inner.bottom() - caption.bottom() - 2.0).max(0.0),
    );
    (caption, body)
}

impl Window {
    fn points(&self, px: i32) -> f64 {
        f64::from(px) / self.scale
    }

    fn pixels(&self, points: f64) -> i32 {
        (points * self.scale).round() as i32
    }

    /// The client area changed: lay the viewer out for it.
    fn on_size(&mut self, hwnd: HWND) {
        let client = client_rect(hwnd);
        let started = Instant::now();
        self.viewer.resize(
            self.points(client.right - client.left),
            self.points(client.bottom - client.top),
        );
        if paint_times() {
            eprintln!(
                "layout {:.2} ms, second pass owed: {}",
                started.elapsed().as_secs_f64() * 1000.0,
                self.viewer.second_pass_owed()
            );
        }
        self.changed(hwnd);
    }

    /// After anything that may have changed what is shown: ask for the preview of the entry in
    /// hand, retitle, and redraw.
    fn changed(&mut self, hwnd: HWND) {
        // What the relayout left for later: once input has stopped, each change putting it
        // off again.
        if self.viewer.second_pass_owed() {
            second_pass_after_idle(hwnd);
        }
        // The picture is prepared at the pixels it will take, so a resize asks for it again.
        if let Some(info) = self.viewer.layout.info {
            let (_, body) = preview_parts(info);
            let pixels = (
                u32::try_from(self.pixels(body.w).max(1)).unwrap_or(1),
                u32::try_from(self.pixels(body.h).max(1)).unwrap_or(1),
            );
            if let Some((generation, path)) = self.viewer.wanted_preview_sized(Some(pixels))
                && let Some(reader) = &self.reader
            {
                self.picture = None;
                reader.request(PreviewRequest {
                    generation,
                    path,
                    max_pixels: pixels,
                });
            }
        }
        if !matches!(self.viewer.preview, Preview::Picture(_)) {
            self.picture = None;
        }
        set_title(
            hwnd,
            &format!(
                "{} — {} — duscape",
                self.viewer.title(),
                self.viewer.subtitle()
            ),
        );
        if self.viewer.message_left().is_some() {
            // SAFETY: a timer on our own window, killed once the message is down.
            unsafe { SetTimer(hwnd, FLASH_TIMER, 250, None) };
        }
        invalidate(hwnd);
    }

    fn on_app_message(&mut self, hwnd: HWND, message: AppMsg) {
        match message {
            // Into the tree now, on screen at once if the last relayout was a frame ago, else
            // when the frame is up: a burst of batches costs one relayout a frame, not one each.
            AppMsg::Summaries(scan_id, summaries) => {
                if scan_id != self.viewer.scan_id {
                    return;
                }
                if !FIRST_BATCH.swap(true, Ordering::Relaxed) {
                    trace(&format!(
                        "first outline batch, {} summaries",
                        summaries.len()
                    ));
                }
                self.viewer.absorb_summaries(summaries);
                // Batches come every few milliseconds on a warm walk, and `WM_TIMER` only once
                // the queue is empty, on the timer's 15.6 ms ticks: so the batch that finds the
                // frame up lays the view out itself, and the timer is for the last of a burst.
                let since = self.outline_laid_out.elapsed();
                if since >= scan::FRAME {
                    return self.lay_out_outline(hwnd);
                }
                if !self.outline_behind {
                    self.outline_behind = true;
                    let left = scan::FRAME.saturating_sub(since).as_millis();
                    let left = u32::try_from(left).unwrap_or(1).max(1);
                    // SAFETY: our own timer on our own window.
                    unsafe { SetTimer(hwnd, OUTLINE_TIMER, left, None) };
                }
                return;
            }
            AppMsg::Scanned(scan_id, tree) => {
                if scan_id != self.viewer.scan_id {
                    drop_later(tree);
                    return;
                }
                self.outline_caught_up(hwnd);
                trace("finished tree");
                self.viewer.finish_scan(*tree);
                trace("finished tree laid out");
            }
            AppMsg::Rescanned(scan_id, id, outcome) => {
                if scan_id != self.viewer.scan_id {
                    if let Outcome::Scanned(tree, ..) = outcome {
                        drop_later(tree);
                    }
                    return;
                }
                self.viewer.rescan_done(id, outcome);
            }
            AppMsg::Preview(scan_id, generation, ready) => {
                if scan_id != self.viewer.scan_id {
                    return;
                }
                let (preview, picture) = match ready {
                    Ready::Info(info) => (Preview::Info(info), None),
                    Ready::Text(lines) => (Preview::Text(lines), None),
                    // A binary file is shown as its first bytes, not described.
                    Ready::Binary { info, dump } => (Preview::Hex { info, dump }, None),
                    Ready::Picture(picture) => {
                        (Preview::Picture(picture.description.clone()), Some(picture))
                    }
                };
                if !self.viewer.preview_ready(generation, preview) {
                    return;
                }
                self.picture = picture;
            }
            AppMsg::Deleted(scan_id, id, ended) => {
                if scan_id != self.viewer.scan_id {
                    return;
                }
                // SAFETY: our own timer.
                unsafe { KillTimer(hwnd, DELETE_TIMER) };
                let failure = self.viewer.delete_done(id, &ended);
                self.changed(hwnd);
                if let Some(failure) = failure {
                    self::message(hwnd, &failure.message(), MB_OK | MB_ICONERROR);
                }
                return;
            }
        }
        self.changed(hwnd);
    }

    /// Input while a delete runs: Escape or the box's Cancel stops it, and nothing else is
    /// taken — the tree still holds what is going. Whether `msg` was input, and so handled.
    fn deleting_input(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
        let cancel = match msg {
            WM_KEYDOWN => wparam as u16 == VK_ESCAPE,
            WM_LBUTTONDOWN => {
                let (x, y) = (
                    self.points(low_word(lparam)),
                    self.points(high_word(lparam)),
                );
                let shown = self
                    .viewer
                    .deleting()
                    .is_some_and(duscape_viewer::deleting::Deletion::shown);
                shown
                    && DeletionLayout::new(self.viewer.layout.bounds)
                        .cancel
                        .contains(x, y)
            }
            WM_LBUTTONDBLCLK | WM_RBUTTONUP | WM_XBUTTONUP | WM_MOUSEWHEEL | WM_MOUSEMOVE
            | WM_CHAR => false,
            _ => return false,
        };
        if cancel {
            self.viewer.cancel_delete();
            invalidate(hwnd);
        }
        true
    }

    /// Lay the live view out for the batches absorbed since the last time, and draw it.
    fn lay_out_outline(&mut self, hwnd: HWND) {
        self.outline_caught_up(hwnd);
        let started = Instant::now();
        self.viewer.catch_up();
        self.outline_laid_out = started;
        PAINT_NOW.with(|flag| flag.set(true));
        if paint_times() {
            trace(&format!(
                "outline laid out in {:.2} ms",
                started.elapsed().as_secs_f64() * 1000.0
            ));
        }
        self.changed(hwnd);
    }

    /// The outline timer's turn, or the finished tree's: nothing is behind any more.
    fn outline_caught_up(&mut self, hwnd: HWND) {
        if self.outline_behind {
            self.outline_behind = false;
            // SAFETY: our own timer.
            unsafe { KillTimer(hwnd, OUTLINE_TIMER) };
        }
    }

    fn on_key(&mut self, hwnd: HWND, key: u16) {
        if self.chooser.is_some() {
            return self.chooser_key(hwnd, key);
        }
        let shift = key_down(VK_SHIFT);
        let ctrl = key_down(VK_CONTROL);
        match key {
            VK_UP => self.viewer.arrow(Direction::Up, shift),
            VK_DOWN => self.viewer.arrow(Direction::Down, shift),
            VK_LEFT => self.viewer.arrow(Direction::Left, shift),
            VK_RIGHT => self.viewer.arrow(Direction::Right, shift),
            VK_PRIOR => self.viewer.jump(Jump::PageUp, shift),
            VK_NEXT => self.viewer.jump(Jump::PageDown, shift),
            VK_HOME => self.viewer.jump(Jump::Home, shift),
            VK_END => self.viewer.jump(Jump::End, shift),
            VK_TAB => self.viewer.toggle_focus(),
            VK_RETURN => {
                self.viewer.enter_selected();
            }
            VK_ESCAPE | VK_BACK => {
                self.viewer.go_up();
            }
            VK_DELETE => self.delete(hwnd),
            VK_F5 if shift => self.viewer.rescan_all(),
            VK_F5 => self.viewer.rescan_selected(),
            // Ctrl+C copies the relative path, Ctrl+Shift+C the absolute one; Ctrl+A marks all.
            0x43 if ctrl => {
                self.viewer.copy_paths(shift);
            }
            0x41 if ctrl => self.viewer.mark_all(),
            _ => return,
        }
        self.changed(hwnd);
    }

    /// Keys that are characters, as the keyboard layout makes them.
    fn on_char(&mut self, hwnd: HWND, character: u16) {
        if self.chooser.is_some() {
            return;
        }
        match char::from_u32(u32::from(character)) {
            Some('+' | '=') => self.viewer.zoom_in(),
            Some('-') => self.viewer.zoom_out(),
            Some('0') => self.viewer.reset_zoom(),
            Some('a') => self.viewer.toggle_size(),
            Some('r') => self.viewer.rescan_selected(),
            Some('R') => self.viewer.rescan_all(),
            Some('s' | 'S') => self.viewer.toggle_sidebar(),
            Some('d') => self.delete(hwnd),
            _ => return,
        }
        self.changed(hwnd);
    }

    /// The breadcrumb under a point, as the depth it leads up to.
    fn crumb_at(&self, x: f64, y: f64) -> Option<usize> {
        self.crumbs
            .iter()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|&(_, depth)| depth)
    }

    /// A left click, `keys` being the message's `MK_` flags: the modifiers as they were when
    /// the button went down, which `GetKeyState` agrees with only while the queue is not behind.
    fn on_click(&mut self, hwnd: HWND, x: i32, y: i32, double: bool, keys: usize) {
        let (x, y) = (self.points(x), self.points(y));
        let mods = Mods {
            toggle: keys & MK_CONTROL != 0,
            range: keys & MK_SHIFT != 0,
        };
        // A second click with Ctrl or Shift held is another mark, not an Enter: Windows makes
        // it a double click whenever it lands where the first did, and taken as one it cleared
        // the marks and opened the entry.
        let (second, double) = (double, double && mods == Mods::default());
        if self.chooser.is_some() {
            if let Some(index) = self.crumb_at(x, y) {
                self.choose_row(hwnd, index);
            }
            return;
        }
        if self.viewer.layout.chooser_button.contains(x, y) {
            return self.open_chooser(hwnd);
        }
        if self.viewer.free_toggle().is_some() && self.viewer.layout.free_toggle.contains(x, y) {
            self.viewer.toggle_free_space();
            return self.changed(hwnd);
        }
        if let Some(depth) = self.crumb_at(x, y) {
            self.viewer.go_to_depth(depth);
            return self.changed(hwnd);
        }
        // A folder row's expander opens it in place; a double click there is one click,
        // modifiers or not (the second click toggled it shut again).
        if let Hit::Expander(index) = self.viewer.hit(x, y) {
            if !second {
                self.viewer.toggle_row(index);
            }
            return self.changed(hwnd);
        }
        if double {
            if self.viewer.click(x, y, Mods::default()).is_some() {
                self.viewer.enter_selected();
            }
        } else {
            if self.viewer.click(x, y, mods).is_none() {
                if !matches!(self.viewer.hit(x, y), Hit::SmallFiles) {
                    return;
                }
                self.viewer
                    .say("The entries too small for a tile are all in the list");
            }
        }
        self.changed(hwnd);
    }

    /// Right-click: the entry under the pointer comes into hand — unless it is one of several
    /// marked, which stay marked — and a menu of what can be done with it opens.
    fn on_context_menu(&mut self, hwnd: HWND, x: i32, y: i32) {
        if self.chooser.is_some() {
            return;
        }
        let (px, py) = (self.points(x), self.points(y));
        if self.viewer.context_click(px, py) {
            self.changed(hwnd);
        }
        let entries = self.viewer.context_menu(&PLATFORM);
        if entries.is_empty() {
            return;
        }
        // SAFETY: the menu is created, shown and destroyed here; every string outlives its call.
        let chosen = unsafe {
            let menu = CreatePopupMenu();
            for (index, entry) in entries.iter().enumerate() {
                match entry {
                    Entry::Separator => {
                        AppendMenuW(menu, MF_SEPARATOR, 0, null());
                    }
                    Entry::Item {
                        action,
                        label,
                        enabled,
                    } => {
                        let text = match key_hint(*action) {
                            Some(hint) => wide(&format!("{label}\t{hint}")),
                            None => wide(label),
                        };
                        let flags = if *enabled {
                            MF_STRING
                        } else {
                            MF_STRING | MF_GRAYED
                        };
                        // Ids from 1: 0 is what a dismissed menu returns.
                        AppendMenuW(menu, flags, index + 1, text.as_ptr());
                    }
                }
            }
            let mut point = POINT { x, y };
            ClientToScreen(hwnd, &raw mut point);
            let chosen = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                hwnd,
                null(),
            );
            DestroyMenu(menu);
            usize::try_from(chosen).unwrap_or(0)
        };
        let action = chosen
            .checked_sub(1)
            .and_then(|index| entries.get(index))
            .and_then(Entry::chosen);
        match action {
            Some(action) => self.act(hwnd, action),
            // Dismissed: the entry it moved to is still in hand, and any paint the menu's loop
            // deflected is owed.
            None => return invalidate(hwnd),
        }
        self.changed(hwnd);
    }

    /// Carry out a context menu's choice.
    fn act(&mut self, hwnd: HWND, action: Action) {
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
                self.viewer.copy_paths(action == Action::CopyFullPath);
                None
            }
            Action::Rescan => {
                self.viewer.rescan_selected();
                None
            }
            Action::RescanAll => {
                self.viewer.rescan_all();
                None
            }
            Action::Delete | Action::Trash => {
                self.delete(hwnd);
                None
            }
            // Not offered here (`PLATFORM`); About and Licences are on the window menu.
            Action::QuickLook | Action::CopyPathname | Action::About | Action::Licences => None,
        };
        if let Some(error) = failed {
            self.viewer.say(error);
        }
    }

    fn on_wheel(&mut self, hwnd: HWND, delta: i16, x: i32, y: i32) {
        if self.chooser.is_some() {
            return;
        }
        let (x, y) = (self.points(x), self.points(y));
        let layout = self.viewer.layout;
        if layout.list.is_some_and(|list| list.contains(x, y)) {
            let rows = if delta > 0 { -WHEEL_ROWS } else { WHEEL_ROWS };
            self.viewer.scroll_list(rows);
            self.viewer.hover_at(x, y);
            invalidate(hwnd);
        } else if layout.treemap.contains(x, y) {
            if delta > 0 {
                self.viewer.zoom_in();
            } else {
                self.viewer.zoom_out();
            }
            self.changed(hwnd);
        }
    }

    fn on_mouse_move(&mut self, hwnd: HWND, x: i32, y: i32) {
        let (x, y) = (self.points(x), self.points(y));
        let bounds = self.viewer.layout.bounds;
        if let Some(chooser) = &mut self.chooser {
            if chooser.hover_at(bounds, x, y) {
                invalidate(hwnd);
            }
            return;
        }
        if self.viewer.hover_at(x, y) {
            invalidate(hwnd);
        }
        self.arm_peek(hwnd);
    }

    /// The chooser's keys: up and down, Enter to scan, Escape back to the scan it was opened
    /// over — or, opened with no folder, to close the window.
    fn chooser_key(&mut self, hwnd: HWND, key: u16) {
        let bounds = self.viewer.layout.bounds;
        let Some(chooser) = &mut self.chooser else {
            return;
        };
        let cancellable = chooser.cancellable();
        match key {
            VK_UP => chooser.arrow(false, bounds),
            VK_DOWN => chooser.arrow(true, bounds),
            VK_RETURN => {
                let cursor = chooser.cursor;
                return self.choose_row(hwnd, cursor);
            }
            VK_ESCAPE if cancellable => return self.close_chooser(hwnd),
            // SAFETY: our own window.
            VK_ESCAPE => unsafe {
                DestroyWindow(hwnd);
            },
            _ => return,
        }
        invalidate(hwnd);
    }

    /// The path bar's button: the chooser over the scan, with a way back to it.
    fn open_chooser(&mut self, hwnd: HWND) {
        self.chooser = Some(Chooser::new(true).with_cancel(self.viewer.root()));
        invalidate(hwnd);
    }

    /// Back from the chooser to the scan under it.
    fn close_chooser(&mut self, hwnd: HWND) {
        self.chooser = None;
        self.changed(hwnd);
    }

    /// The chooser's row `index` chosen: the folder dialog, or a scan of the volume or folder.
    fn choose_row(&mut self, hwnd: HWND, index: usize) {
        let target = self
            .chooser
            .as_ref()
            .and_then(|chooser| chooser.target(index))
            .cloned();
        let root = match target {
            Some(Target::Scan(path)) => path,
            Some(Target::Dialog) => match pick_folder() {
                Some(path) => path,
                None => return,
            },
            Some(Target::Cancel) => return self.close_chooser(hwnd),
            None => return,
        };
        self.scan_chosen(hwnd, root);
    }

    /// Scan `root`, chosen in the window: as `run_with` would have with it on the command
    /// line — a whole local volume asks to run as administrator, and if that process starts
    /// this window closes.
    fn scan_chosen(&mut self, hwnd: HWND, root: PathBuf) {
        let root = root.canonicalize().unwrap_or(root);
        if !root.is_dir() {
            message(
                hwnd,
                &format!("Not a folder: {}", libduscape::format::shown_path(&root)),
                MB_OK | MB_ICONERROR,
            );
            return;
        }
        let (handed, notice) = handed_to_elevated(false, self.no_elevate, &root);
        if handed {
            // SAFETY: our own window; the elevated process has the scan.
            unsafe { DestroyWindow(hwnd) };
            return;
        }
        // The scan shown so far stops, with its rescans; what either still reports is
        // dropped by its number. The size shown and the side panel carry over.
        let (shown, sidebar) = (self.viewer.tree.shown, self.viewer.sidebar);
        self.running.store(false, Ordering::Release);
        self.running = Arc::new(AtomicBool::new(true));
        self.scans += 1;
        self.viewer.cancel_rescans();
        let mut viewer = fresh_viewer(&root, shown, self.scale, self.scans);
        viewer.sidebar = sidebar;
        if let Some(notice) = notice {
            viewer.say(notice);
        }
        let old = ::std::mem::replace(&mut self.viewer, viewer);
        drop_later(::std::mem::ManuallyDrop::into_inner(old.tree));
        self.picture = None;
        self.chooser = None;
        self.start(hwnd, root);
        self.on_size(hwnd);
    }

    /// Wake when the details panel is to follow the pointer, if it is to.
    fn arm_peek(&self, hwnd: HWND) {
        if let Some(due) = self.viewer.peek_due() {
            let ms = u32::try_from(due.as_millis()).unwrap_or(u32::MAX).max(1);
            // SAFETY: our own window and timer.
            unsafe { SetTimer(hwnd, PEEK_TIMER, ms, None) };
        }
    }

    /// Delete what is marked, or the entry in hand, once the user has said yes.
    fn delete(&mut self, hwnd: HWND) {
        if self.viewer.scanning {
            self.viewer.say("Deleting waits for the scan to finish");
            return;
        }
        let files = self.viewer.targets();
        if files.is_empty() {
            return;
        }
        if let Some(refusal) = Viewer::refusal(&files) {
            message(hwnd, &refusal, MB_OK | MB_ICONERROR);
            return;
        }
        if message(
            hwnd,
            &Viewer::delete_prompt(&files),
            MB_YESNO | MB_ICONWARNING,
        ) != IDYES
        {
            return;
        }
        let (window, scan_id) = (hwnd as usize, self.viewer.scan_id);
        let started =
            self.viewer
                .start_delete(files, true, deleting::for_good, move |id, ended| {
                    post(window, AppMsg::Deleted(scan_id, id, ended));
                });
        match started {
            Ok(()) => {
                let ms = u32::try_from(REDRAW_EVERY.as_millis()).unwrap_or(100);
                // SAFETY: our own timer, killed when the delete reports.
                unsafe { SetTimer(hwnd, DELETE_TIMER, ms, None) };
            }
            Err(error) => {
                message(hwnd, &error, MB_OK | MB_ICONERROR);
            }
        }
    }

    /// Start the scan, the preview thread and rescans, reporting to `hwnd`.
    fn start(&mut self, hwnd: HWND, root: PathBuf) {
        let window = hwnd as usize;
        let scan_id = self.scans;
        self.reader = Some(Reader::spawn(prepare_picture, move |generation, ready| {
            post(window, AppMsg::Preview(scan_id, generation, ready));
        }));
        self.viewer.enable_rescans(Rescanner::new(
            self.options,
            Arc::clone(&self.running),
            move |id, outcome| post(window, AppMsg::Rescanned(scan_id, id, outcome)),
        ));
        self.viewer.set_clipboard(libduscape::clipboard::copy);
        scan::spawn(
            root,
            self.options,
            Arc::clone(&self.running),
            self.viewer.scan_focus(),
            move |batch| post(window, AppMsg::Summaries(scan_id, batch)),
            move |tree| {
                if let Some(tree) = tree {
                    post(window, AppMsg::Scanned(scan_id, Box::new(tree)));
                }
            },
        );
    }
}

/// What the context menu offers here beyond every viewer's items: Explorer, and deleting for
/// good (there is no Recycle Bin yet).
const PLATFORM: Platform = Platform {
    reveal: "Show in Explorer",
    quick_look: false,
    pathname: false,
    trash: false,
    // On the window menu instead (`add_window_menu_items`).
    about: false,
};

/// The key that does what a menu item does, shown beside it.
fn key_hint(action: Action) -> Option<&'static str> {
    Some(match action {
        Action::Open => "Enter",
        Action::CopyPath => "Ctrl+C",
        Action::CopyFullPath => "Ctrl+Shift+C",
        Action::Rescan => "r",
        Action::RescanAll => "R",
        Action::Delete => "Del",
        _ => return None,
    })
}

fn key_down(key: u16) -> bool {
    // SAFETY: no preconditions; the high bit says the key is down.
    unsafe { GetKeyState(i32::from(key)) < 0 }
}

pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn client_rect(hwnd: HWND) -> RECT {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `rect` is a valid out-pointer for the call.
    unsafe { GetClientRect(hwnd, &raw mut rect) };
    rect
}

fn invalidate(hwnd: HWND) {
    // SAFETY: our own window; FALSE, since every paint covers the whole client area.
    unsafe { InvalidateRect(hwnd, null(), 0) };
}

fn set_title(hwnd: HWND, text: &str) {
    let text = wide(text);
    // SAFETY: NUL-terminated and alive for the call. Re-enters the window procedure with
    // WM_SETTEXT, which the re-entrancy guard hands to the default procedure.
    unsafe { SetWindowTextW(hwnd, text.as_ptr()) };
}

/// A message box over `hwnd`; returns which button closed it.
fn message(hwnd: HWND, text: &str, style: u32) -> i32 {
    let text = wide(text);
    let caption = wide("duscape");
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe { MessageBoxW(hwnd, text.as_ptr(), caption.as_ptr(), style) }
}

fn low_word(value: isize) -> i32 {
    i32::from(value as u16 as i16)
}

fn high_word(value: isize) -> i32 {
    i32::from((value >> 16) as u16 as i16)
}

thread_local! {
    /// Set while a handler holds `&mut Window`. `SetWindowTextW`, a message box or the context
    /// menu re-enter the window procedure; a second `&mut` to the same `Window` would be
    /// undefined behaviour, so re-entrant calls go to the default procedure instead.
    static IN_HANDLER: Cell<bool> = const { Cell::new(false) };
    /// Reports that arrived while a handler held the window, to handle once it lets go — in the
    /// order they came, since the outline's last folders come before the finished tree.
    static PENDING: RefCell<VecDeque<AppMsg>> = const { RefCell::new(VecDeque::new()) };
    /// A WM_PAINT arrived while a handler held the window (a modal loop pumps messages), and the
    /// default procedure validated the area without drawing it: paint again once the handler
    /// lets go, or the window stays stale where the dialog was.
    static REPAINT: Cell<bool> = const { Cell::new(false) };
    /// WM_DESTROY arrived while a handler held the window — the window was closed from the
    /// taskbar or by another process with a dialog up. The `Window` is freed once the handler
    /// on the stack has let go of it, never under its `&mut`.
    static DESTROY: Cell<bool> = const { Cell::new(false) };
    /// Paint as soon as the handler lets go (`UpdateWindow`), not when the queue next runs
    /// empty: during a warm scan an outline batch is posted every few milliseconds, and
    /// `WM_PAINT`, made only when nothing is posted, came for one live relayout in three.
    static PAINT_NOW: Cell<bool> = const { Cell::new(false) };
}

/// The window is gone: free what it held, stop its threads, and end the message loop.
fn destroy(state: *mut Window, hwnd: HWND) {
    // SAFETY: the pointer came from `Box::into_raw` in `run`, and is cleared here once; no
    // handler holds a `&mut` to it (the caller checks the guard).
    let window = unsafe { Box::from_raw(state) };
    window.running.store(false, Ordering::Release);
    drop(window);
    // SAFETY: `hwnd` is the window being destroyed; clearing its user data ends every use of the pointer.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
    PENDING.with(|pending| pending.borrow_mut().clear());
    // SAFETY: no preconditions.
    unsafe { PostQuitMessage(0) };
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CREATE {
        // SAFETY: WM_CREATE's lparam is the CREATESTRUCTW whose create parameter is our window.
        let create = lparam as *const CREATESTRUCTW;
        let state = unsafe { (*create).lpCreateParams } as isize;
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state) };
        return 0;
    }
    // SAFETY: GWLP_USERDATA holds the `Window` pointer from WM_CREATE until WM_DESTROY zeroes it.
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Window;
    if msg == WM_APP_MSG {
        // SAFETY: every WM_APP_MSG carries a `Box<AppMsg>` from `post`.
        let message = unsafe { Box::from_raw(lparam as *mut AppMsg) };
        if state.is_null() {
            return 0;
        }
        if IN_HANDLER.with(Cell::get) {
            PENDING.with(|pending| pending.borrow_mut().push_back(*message));
            return 0;
        }
        return run_handler(state, |window| {
            window.on_app_message(hwnd, *message);
            0
        });
    }
    if state.is_null() {
        // SAFETY: the message's own arguments, passed on unchanged.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    if msg == WM_DESTROY {
        if IN_HANDLER.with(Cell::get) {
            DESTROY.with(|flag| flag.set(true));
        } else {
            destroy(state, hwnd);
        }
        return 0;
    }
    if IN_HANDLER.with(Cell::get) {
        if msg == WM_PAINT {
            REPAINT.with(|flag| flag.set(true));
        }
        // SAFETY: the message's own arguments, passed on unchanged.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    if !handles(msg, wparam) {
        // Straight to the system, outside the guard: `DefWindowProcW` runs the frame's own
        // loops in here — dragging an edge, the title bar or a system-menu command — and the
        // WM_SIZE and WM_PAINT they send arrive re-entrantly. Behind the guard those were
        // dropped, so the window's contents never followed a resize.
        // SAFETY: the message's own arguments, passed on unchanged.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    run_handler(state, |window| dispatch(window, hwnd, msg, wparam, lparam))
}

/// The messages [`dispatch`] has an arm for; every other message is the system's and goes to it
/// outside the guard. An arm added to `dispatch` goes here too, or it never runs.
const HANDLED: [u32; 11] = [
    WM_SIZE,
    WM_PAINT,
    WM_LBUTTONDOWN,
    WM_LBUTTONDBLCLK,
    WM_RBUTTONUP,
    WM_XBUTTONUP,
    WM_MOUSEWHEEL,
    WM_MOUSEMOVE,
    WM_KEYDOWN,
    WM_CHAR,
    WM_TIMER,
];

/// The window menu's own items (Alt+Space, the title bar's icon): ids below 0xF000, the
/// system's, with the low four bits clear, which the system uses.
const SC_ABOUT: usize = 0x1010;
const SC_LICENCES: usize = 0x1020;

/// Whether [`dispatch`] does anything with `msg`: one of [`HANDLED`], or one of our window-menu
/// commands. Any other `WM_SYSCOMMAND` — move, size, maximise, whose loops send WM_SIZE and
/// WM_PAINT back re-entrantly — is the system's, outside the guard.
fn handles(msg: u32, wparam: WPARAM) -> bool {
    HANDLED.contains(&msg)
        || (msg == WM_SYSCOMMAND && matches!(wparam & 0xFFF0, SC_ABOUT | SC_LICENCES))
}

/// Add About and Licences to the window menu, below the system's own items.
fn add_window_menu_items(hwnd: HWND) {
    // SAFETY: `hwnd` is this thread's window; the menu is the system's copy for it, and the
    // strings are NUL-terminated and alive for each call.
    unsafe {
        let menu = GetSystemMenu(hwnd, 0);
        if menu.is_null() {
            return;
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, null_mut());
        let about = wide("About duscape…");
        AppendMenuW(menu, MF_STRING, SC_ABOUT, about.as_ptr());
        let licences = wide("Licences…");
        AppendMenuW(menu, MF_STRING, SC_LICENCES, licences.as_ptr());
    }
}

/// About duscape: `libduscape::about`'s lines, in a message box.
fn show_about(hwnd: HWND) {
    let mut text = libduscape::about::lines().join("\n");
    text.push_str("\n\nThe licences in full: Licences… on this menu.");
    message(hwnd, &text, MB_OK | MB_ICONINFORMATION);
}

/// The licences in full, too long for a message box: written to a text file and opened with
/// the system's viewer for it.
fn show_licences(hwnd: HWND) {
    let opened = libduscape::about::licenses_file()
        .map_err(|error| error.to_string())
        .and_then(|path| libduscape::launch::open(&path));
    if let Err(error) = opened {
        message(
            hwnd,
            &format!("Could not open the licences: {error}"),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Run `handler` with an exclusive `&mut Window`, behind the re-entrancy guard, then the reports
/// that came in meanwhile — unless the window was destroyed meanwhile, in which case it is freed
/// now that nothing holds it. A panic must not unwind across the `extern "system"` frame.
fn run_handler(state: *mut Window, handler: impl FnOnce(&mut Window) -> LRESULT) -> LRESULT {
    IN_HANDLER.with(|flag| flag.set(true));
    // SAFETY: the guard makes this the only `&mut` to the window for the call.
    let result = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
        handler(unsafe { &mut *state })
    }))
    .unwrap_or(0);
    while !DESTROY.with(Cell::get) {
        let Some(message) = PENDING.with(|pending| pending.borrow_mut().pop_front()) else {
            break;
        };
        let _ = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
            // SAFETY: still behind the guard, and the handler's `&mut` has ended.
            let window = unsafe { &mut *state };
            let hwnd = window.hwnd as HWND;
            window.on_app_message(hwnd, message);
        }));
    }
    // SAFETY: the handler's `&mut` has ended; only the handle is read.
    let hwnd = unsafe { (*state).hwnd } as HWND;
    IN_HANDLER.with(|flag| flag.set(false));
    if DESTROY.with(Cell::take) {
        destroy(state, hwnd);
    } else {
        if REPAINT.with(Cell::take) {
            invalidate(hwnd);
        }
        if PAINT_NOW.with(Cell::take) {
            // SAFETY: our own window; the guard is down, so the paint it sends is handled.
            unsafe { UpdateWindow(hwnd) };
        }
    }
    result
}

fn dispatch(window: &mut Window, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if window.viewer.deleting().is_some() && window.deleting_input(hwnd, msg, wparam, lparam) {
        return 0;
    }
    match msg {
        // Only ours reach here (`handles`); the system's go to it unguarded.
        WM_SYSCOMMAND => match wparam & 0xFFF0 {
            SC_ABOUT => show_about(hwnd),
            SC_LICENCES => show_licences(hwnd),
            _ => {}
        },
        WM_SIZE => window.on_size(hwnd),
        WM_PAINT => {
            let started = Instant::now();
            let in_full = window.paints.in_full(&window.viewer);
            // Taken out for the paint, which reads the rest of the window, and put back.
            let mut back = window.back_buffer.take();
            let (crumbs, complete) = paint::paint(window, &mut back, hwnd, in_full);
            window.back_buffer = back;
            window.crumbs = crumbs;
            window.paints.painted(&window.viewer, complete);
            if !complete {
                second_pass_after_idle(hwnd);
            }
            if !FIRST_PAINT.swap(true, Ordering::Relaxed) {
                trace("first paint");
            }
            // How long a frame takes, on stderr (redirect it: the window has no console), to
            // check that a change keeps the painting fast.
            if paint_times() {
                eprintln!(
                    "paint {:.2} ms, {} tiles, {} nested",
                    started.elapsed().as_secs_f64() * 1000.0,
                    window.viewer.board.tiles.len(),
                    window.viewer.nested().len()
                );
            }
        }
        WM_LBUTTONDOWN => window.on_click(hwnd, low_word(lparam), high_word(lparam), false, wparam),
        WM_LBUTTONDBLCLK => {
            window.on_click(hwnd, low_word(lparam), high_word(lparam), true, wparam);
        }
        WM_RBUTTONUP => window.on_context_menu(hwnd, low_word(lparam), high_word(lparam)),
        // The mouse's back button.
        WM_XBUTTONUP if high_word(wparam as isize) == 1 => {
            if window.chooser.is_none() && window.viewer.go_up() {
                window.changed(hwnd);
            }
        }
        WM_MOUSEWHEEL => {
            // The wheel reports screen coordinates.
            let mut point = POINT {
                x: low_word(lparam),
                y: high_word(lparam),
            };
            // SAFETY: `point` is a valid in-out pointer.
            unsafe { ScreenToClient(hwnd, &raw mut point) };
            let delta = high_word(wparam as isize) as i16;
            window.on_wheel(hwnd, delta, point.x, point.y);
        }
        WM_MOUSEMOVE => window.on_mouse_move(hwnd, low_word(lparam), high_word(lparam)),
        WM_KEYDOWN => window.on_key(hwnd, wparam as u16),
        WM_CHAR => window.on_char(hwnd, wparam as u16),
        WM_TIMER if wparam == OUTLINE_TIMER => window.lay_out_outline(hwnd),
        WM_TIMER if wparam == SECOND_PASS_TIMER => {
            // SAFETY: our own timer.
            unsafe { KillTimer(hwnd, SECOND_PASS_TIMER) };
            window.paints.second_pass(&mut window.viewer);
            invalidate(hwnd);
        }
        WM_TIMER if wparam == PEEK_TIMER => {
            // SAFETY: our own timer.
            unsafe { KillTimer(hwnd, PEEK_TIMER) };
            if window.viewer.peek_tick() {
                window.changed(hwnd);
            }
            window.arm_peek(hwnd);
        }
        WM_TIMER if wparam == DELETE_TIMER => {
            if window
                .viewer
                .deleting()
                .is_some_and(duscape_viewer::deleting::Deletion::shown)
            {
                invalidate(hwnd);
            }
        }
        WM_TIMER if wparam == FLASH_TIMER => {
            if window.viewer.message_left().is_none() {
                // SAFETY: our own timer.
                unsafe { KillTimer(hwnd, FLASH_TIMER) };
            }
            invalidate(hwnd);
        }
        // SAFETY: the message's own arguments, passed on unchanged.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    0
}

/// A whole local volume: ask to run as administrator, and if the elevated process starts, it
/// takes over (true); declined, or elevated already, the scan goes on as it is. If the shell
/// would not start it, the scan goes on too, with a notice for the status bar.
fn handed_to_elevated(given: bool, no_elevate: bool, root: &Path) -> (bool, Option<String>) {
    if !elevate::wanted(root, no_elevate, libduscape::os::is_user_admin())
        || !elevate::is_local_disk(root)
    {
        return (false, None);
    }
    let picked = (!given).then_some(root);
    let args = elevate::relaunch_args(::std::env::args_os(), picked);
    match elevate::relaunch(&args) {
        Ok(()) => (true, None),
        Err(elevate::Refused::Declined) => (false, None),
        Err(elevate::Refused::Failed(code)) => (
            false,
            Some(format!(
                "Could not start as administrator (error {code}); scanning as is"
            )),
        ),
    }
}

/// The folder chooser. `None` if the user cancels.
fn pick_folder() -> Option<PathBuf> {
    let title = wide("Choose a folder to scan");
    let mut display = [0u16; 260];
    // SAFETY: zeroed is a valid BROWSEINFOW; every pointer set in it outlives the call.
    let mut info: BROWSEINFOW = unsafe { ::std::mem::zeroed() };
    info.pszDisplayName = display.as_mut_ptr();
    info.lpszTitle = title.as_ptr();
    info.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
    // SAFETY: `info` is filled in and outlives the call, as do the buffers it points to.
    let pidl = unsafe { SHBrowseForFolderW(&raw const info) };
    if pidl.is_null() {
        return None;
    }
    let mut path = [0u16; 260];
    // SAFETY: `pidl` is the list the chooser just returned; `path` has the MAX_PATH the call may fill.
    let ok = unsafe { SHGetPathFromIDListW(pidl, path.as_mut_ptr()) };
    // SAFETY: the shell allocated `pidl` for us, and it is freed once, here.
    unsafe { CoTaskMemFree(pidl as *const c_void) };
    if ok == 0 {
        return None;
    }
    let len = path.iter().position(|&c| c == 0).unwrap_or(path.len());
    Some(PathBuf::from(OsString::from_wide(&path[..len])))
}

/// Run the second pass once input has stopped for `IDLE`: the timer is set again by each
/// change, so a drag or a stream of keys puts it off until it ends.
fn second_pass_after_idle(hwnd: HWND) {
    let idle = u32::try_from(IDLE.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: our own window and timer.
    unsafe { SetTimer(hwnd, SECOND_PASS_TIMER, idle, None) };
}

/// The app's icon (`duscape_viewer::icon`, a treemap) at the size the system metric `metric`
/// gives — `SM_CXICON` or `SM_CXSMICON`, scaled for the DPI — or `None` if it cannot be made.
/// Made once a window, and never destroyed: it is the window's for as long as the app runs.
fn app_icon(metric: SYSTEM_METRICS_INDEX) -> Option<HICON> {
    // SAFETY: no pointers; a metric the system does not know is 0, handled below.
    let size = unsafe { GetSystemMetrics(metric) }.clamp(16, 256);
    let rgba = duscape_viewer::icon::rgba(size as u32);
    // A 32-bit bitmap is blue, green, red, alpha: straight alpha, as icons take it.
    let bgra: Vec<u8> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| [b, g, r, a])
        .collect();
    // The mask is unused beside an alpha channel but required: all zero, rows of whole words.
    let mask = vec![0u8; (size as usize).div_ceil(16) * 2 * size as usize];
    // SAFETY: each buffer holds the rows its bitmap is created with; the bitmaps are deleted
    // once the icon, which copies them, is made.
    unsafe {
        let color = CreateBitmap(size, size, 1, 32, bgra.as_ptr().cast());
        let monochrome = CreateBitmap(size, size, 1, 1, mask.as_ptr().cast());
        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: monochrome,
            hbmColor: color,
        };
        let icon = if color.is_null() || monochrome.is_null() {
            null_mut()
        } else {
            CreateIconIndirect(&raw const info)
        };
        DeleteObject(color.cast());
        DeleteObject(monochrome.cast());
        (!icon.is_null()).then_some(icon)
    }
}

/// The screen's DPI over 96: pixels per point.
fn dpi_scale() -> f64 {
    // SAFETY: the screen DC is released before returning.
    unsafe {
        let screen = GetDC(null_mut());
        let dpi = GetDeviceCaps(screen, LOGPIXELSY as i32);
        ReleaseDC(null_mut(), screen);
        if dpi > 0 { f64::from(dpi) / 96.0 } else { 1.0 }
    }
}

/// The command line and the folder to scan, resolved: `None` when there is nothing to do —
/// `--help` shown, the chooser cancelled, no such folder.
fn parse() -> Option<Opt> {
    match Opt::try_parse() {
        Ok(opt) => Some(opt),
        Err(error) => {
            // No console to print to: `--help`, `--version` and mistakes all go in a box.
            let style = if error.use_stderr() {
                MB_OK | MB_ICONERROR
            } else {
                MB_OK | MB_ICONINFORMATION
            };
            message(null_mut(), &error.to_string(), style);
            None
        }
    }
}

/// The folder to scan: `folder`, else one picked in the dialog; resolved.
fn resolve(folder: Option<PathBuf>) -> Option<PathBuf> {
    let root = folder.or_else(pick_folder)?;
    if !root.is_dir() {
        message(
            null_mut(),
            &format!("Not a folder: {}", libduscape::format::shown_path(&root)),
            MB_OK | MB_ICONERROR,
        );
        return None;
    }
    Some(root.canonicalize().unwrap_or(root))
}

/// A viewer on `root` as this window sets one up: the tree view (the list as a tree, folders
/// open in place, drawn with their depth and an expander — `paint::draw_list`; the treemap
/// nested, tiles inside the folder tiles — `paint::draw_nested`), the treemap in the screen's
/// pixels so every entry big enough to see gets a tile, and the specks of its corners in a
/// second pass when laying them out would be slow.
fn fresh_viewer(root: &Path, shown: SizeKind, scale: f64, scan_id: u64) -> Viewer {
    let mut viewer = Viewer::new(root, shown, scan_id);
    viewer.set_tree_view(true);
    viewer.set_pixel_scale(scale);
    viewer.defer_to_second_pass(true);
    viewer
}

pub fn run() {
    if let Some(opt) = parse() {
        let options = opt.scan_options();
        run_with(opt.folder, options, opt.no_elevate);
    }
}

/// The window on `folder` (else on the volumes to choose from), scanning with `options`; `no_elevate`
/// never asks to run as administrator.
/// The folder the window opens on and whether it was given: with none, the volumes to choose
/// from (`Chooser`) and, until one is chosen, an empty viewer on the home folder for the
/// layout's sake. A given whole volume may hand the scan to an elevated process (`None`), or
/// leave a notice for the status bar.
fn starting_root(
    folder: Option<PathBuf>,
    no_elevate: bool,
) -> Option<(PathBuf, bool, Option<String>)> {
    let Some(folder) = folder else {
        let home = duscape_viewer::chooser::home().unwrap_or_else(|| PathBuf::from("C:\\"));
        return Some((home, false, None));
    };
    let root = resolve(Some(folder))?;
    // The root is resolved, so `.` in a volume root is the volume.
    let (handed, notice) = handed_to_elevated(true, no_elevate, &root);
    (!handed).then_some((root, true, notice))
}

pub fn run_with(folder: Option<PathBuf>, options: ScanOptions, no_elevate: bool) {
    // First, so the timeline under `DUSCAPE_PAINT_TIMES` counts from here.
    trace("the window's start");
    // The scan's own profile lines (the table reader's flushes and running totals) go with it.
    if paint_times() {
        libduscape::model::files::profile::enable();
    }
    // SAFETY: called before any window exists.
    unsafe { SetProcessDPIAware() };
    let Some((root, given, notice)) = starting_root(folder, no_elevate) else {
        return;
    };
    let shown = if options.show_apparent_size {
        SizeKind::Apparent
    } else {
        SizeKind::Disk
    };
    let scale = dpi_scale();
    let mut viewer = fresh_viewer(&root, shown, scale, 0);
    if let Some(notice) = notice {
        viewer.say(notice);
    }
    let window = Box::new(Window {
        hwnd: 0,
        viewer,
        options,
        reader: None,
        running: Arc::new(AtomicBool::new(true)),
        scans: 0,
        scale,
        picture: None,
        crumbs: Vec::new(),
        fonts: paint::Fonts::new(scale),
        back_buffer: None,
        outline_behind: false,
        outline_laid_out: Instant::now(),
        paints: Paints::default(),
        chooser: (!given).then(|| Chooser::new(true)),
        no_elevate,
    });
    let state = Box::into_raw(window);

    // SAFETY: the class and window are created with valid, NUL-terminated strings; `state` is
    // owned by the window from WM_CREATE and reclaimed at WM_DESTROY, or here if creation fails.
    unsafe {
        let instance = GetModuleHandleW(null());
        let class_name = wide("DuscapeWindowsWindow");
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: app_icon(SM_CXICON).unwrap_or_else(|| LoadIconW(null_mut(), IDI_APPLICATION)),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&raw const class);
        let title = wide("duscape");
        let px = |value: f64| (value * scale).round() as i32;
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            px(1200.0),
            px(780.0),
            null_mut(),
            null_mut(),
            instance,
            state as *const c_void,
        );
        if hwnd.is_null() {
            drop(Box::from_raw(state));
            return;
        }
        // The title bar's and the taskbar's: the class gives the big one only.
        for (which, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            if let Some(icon) = app_icon(metric) {
                SendMessageW(hwnd, WM_SETICON, which as WPARAM, icon as LPARAM);
            }
        }
        add_window_menu_items(hwnd);
        // Through the guard like any handler: both re-enter the window procedure.
        run_handler(state, |window| {
            window.hwnd = hwnd as usize;
            if given {
                window.start(hwnd, root);
            }
            window.on_size(hwnd);
            0
        });
        ShowWindow(hwnd, SW_SHOW);
        trace("window shown");

        let mut msg: MSG = ::std::mem::zeroed();
        while GetMessageW(&raw mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
        }
    }
}
