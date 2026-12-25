//! The window's one view. It owns the `Viewer`, turns AppKit events and menu commands into calls
//! on it, draws it (`draw`), and does what only AppKit can: dialogs, the Trash, the pasteboard,
//! Finder and Quick Look.
//!
//! Everything here runs on the main thread. The scan, rescans and the previewer run on threads
//! of their own and come back through [`on_main`].
//!
//! The `Viewer` sits in a `RefCell`. A modal dialog or panel runs the event loop inside the call
//! that opened it, and so can draw, or deliver a scan's findings, meanwhile; no borrow is ever
//! held across one, which is why each command below reads what it needs, lets go, asks, and then
//! borrows again.

use ::std::cell::{Cell, OnceCell, RefCell};
use ::std::path::{Path, PathBuf};
use ::std::sync::atomic::{AtomicBool, Ordering};

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSApplication, NSBitmapImageFileType,
    NSControlStateValueOff, NSControlStateValueOn, NSDragOperation, NSDraggingDestination,
    NSDraggingInfo, NSEvent, NSEventModifierFlags, NSImage, NSMenu, NSMenuItem, NSModalResponseOK,
    NSOpenPanel, NSPasteboard, NSResponder, NSScreen, NSTrackingArea, NSTrackingAreaOptions,
    NSView, NSWindowDelegate, NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSData, NSDictionary, NSFileManager, NSInteger, NSPoint, NSRect,
    NSSize, NSString, NSURL,
};
use objc2_quick_look_ui::{
    QLPreviewItem, QLPreviewPanel, QLPreviewPanelDataSource, QLPreviewPanelDelegate,
};

use super::appkit;
use super::draw::{self, Frame, draw};
use duscape_viewer::chooser::{Answer, Chooser, Target};
use duscape_viewer::deleting::{self, Ended, REDRAW_EVERY};
use duscape_viewer::input::{Asked, Key, Pressed};
use duscape_viewer::menu::{Action, Entry, Platform};
use duscape_viewer::preview::{Loaded, Previewer};
use duscape_viewer::scan::{self, Report};
use duscape_viewer::state::{Mods, Preview, ROW, Rect, Viewer, part_at};
use libduscape::format::quote_path_for_shell;
use libduscape::model::SizeKind;
use libduscape::{DisplayCount, FileTree, ScanOptions};

pub struct Ivars {
    /// Boxed: the tree holds 128-bit sizes, and an Objective-C object's fields cannot be aligned
    /// to 16 bytes.
    viewer: RefCell<Option<Box<Viewer>>>,
    /// The decoded picture the preview shows, when it shows one.
    image: RefCell<Option<Retained<NSImage>>>,
    /// Where the breadcrumbs were drawn, and the depth each goes up to.
    crumbs: RefCell<Vec<(Rect, usize)>>,
    previewer: OnceCell<Previewer>,
    options: Cell<ScanOptions>,
    /// Scrolling not yet a whole row.
    scrolled: Cell<f64>,
    /// A pinch not yet a whole zoom step.
    magnified: Cell<f64>,
    /// Outline batches taken into the tree and not yet laid out: one relayout is queued behind
    /// whatever batches are already waiting on the main queue, and does for them all.
    outline_behind: Cell<bool>,
    /// The context menu last opened, for a script to choose from or close (`script`): while it
    /// is open, it reads events itself.
    context_menu: RefCell<Option<Retained<NSMenu>>>,
    /// Opened with no folder: the volumes to choose from, until one is chosen.
    chooser: RefCell<Option<Chooser>>,
    /// Where its rows were drawn, each with its index, for clicks.
    chooser_rows: RefCell<Vec<(Rect, usize)>>,
}

define_class!(
    // SAFETY: NSView may be subclassed; `DiskView` has no `Drop` impl.
    #[unsafe(super(NSView, NSResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "DuscapeView"]
    #[ivars = Ivars]
    pub struct DiskView;

    unsafe impl NSObjectProtocol for DiskView {}

    // SAFETY: every signature below matches AppKit's declaration of the method it overrides or
    // implements.
    impl DiskView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            // SAFETY: the superclass's method, with the argument it declares.
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            let scale = self.backing_scale();
            self.with(|viewer| {
                viewer.set_pixel_scale(scale);
                viewer.resize(size.width, size.height);
            });
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let Ok(viewer) = self.ivars().viewer.try_borrow() else {
                return;
            };
            if let Some(chooser) = self.ivars().chooser.borrow().as_ref() {
                let bounds = self.bounds();
                let bounds = Rect::new(0.0, 0.0, bounds.size.width, bounds.size.height);
                *self.ivars().chooser_rows.borrow_mut() = draw::chooser(bounds, chooser);
                return;
            }
            let image = self.ivars().image.borrow();
            let key_window = self.window().is_some_and(|window| window.isKeyWindow());
            let bounds = self.bounds();
            let painted = ::std::time::Instant::now();
            let crumbs = draw(&Frame {
                viewer: viewer.as_deref(),
                image: image.as_deref(),
                key_window,
                bounds: Rect::new(0.0, 0.0, bounds.size.width, bounds.size.height),
            });
            if duscape_viewer::passes::paint_times()
                && let Some(viewer) = viewer.as_deref()
            {
                eprintln!(
                    "paint {:.2} ms, {} tiles{}",
                    painted.elapsed().as_secs_f64() * 1000.0,
                    viewer.board.tiles.len() + viewer.nested().len(),
                    if viewer.animating() { ", sliding" } else { "" }
                );
            }
            *self.ivars().crumbs.borrow_mut() = crumbs;
        }

        // ------------------------------------------------------------ keyboard

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if !self.key(event) {
                // SAFETY: the superclass's method, with the argument it declares.
                let _: () = unsafe { msg_send![super(self), keyDown: event] };
            }
        }

        // ------------------------------------------------------------ mouse

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let (x, y) = self.point(event);
            if self.deleting() {
                if self.with(|viewer| viewer.press_while_deleting(x, y)) == Some(true) {
                    self.setNeedsDisplay(true);
                }
                return;
            }
            if self.ivars().chooser.borrow().is_some() {
                let row = part_at(&self.ivars().chooser_rows.borrow(), x, y);
                if let Some(index) = row {
                    self.choose_row(index);
                }
                return;
            }
            let flags = event.modifierFlags();
            let mods = Mods {
                toggle: flags.contains(NSEventModifierFlags::Command),
                range: flags.contains(NSEventModifierFlags::Shift),
            };
            let second = event.clickCount() == 2;
            let pressed = self.update(|viewer| {
                viewer.press(x, y, mods, second, &self.ivars().crumbs.borrow())
            });
            match pressed {
                Some(Pressed::OpenChooser) => self.open_chooser(),
                // A folder is entered; a file is shown in Quick Look.
                Some(Pressed::File) => self.toggle_quick_look(),
                _ => self.reload_quick_look(),
            }
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, event: &NSEvent) -> Option<Retained<NSMenu>> {
            let (x, y) = self.point(event);
            // Nothing over the chooser, the scan under it not being what is shown, nor while a
            // delete runs.
            let chooser_up = self.ivars().chooser.borrow().is_some() || self.deleting();
            let entries = self
                .update(|viewer| {
                    if !chooser_up && viewer.context_click(x, y) {
                        viewer.context_menu(&PLATFORM)
                    } else {
                        Vec::new()
                    }
                })
                .unwrap_or_default();
            let menu = (!entries.is_empty()).then(|| context_menu(self.mtm(), &entries));
            self.ivars().context_menu.replace(menu.clone());
            menu
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            if self.deleting() {
                return;
            }
            let (x, y) = self.point(event);
            if let Some(chooser) = self.ivars().chooser.borrow_mut().as_mut() {
                let bounds = self.bounds();
                let bounds = Rect::new(0.0, 0.0, bounds.size.width, bounds.size.height);
                if chooser.hover_at(bounds, x, y) {
                    self.setNeedsDisplay(true);
                }
                return;
            }
            if self.with(|viewer| viewer.hover_at(x, y)) == Some(true) {
                self.setNeedsDisplay(true);
            }
            self.arm_peek();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            // Nothing is under a pointer that has gone: the row, the tile and the nested tile.
            if self.with(|viewer| viewer.hover_at(-1.0, -1.0)) == Some(true) {
                self.setNeedsDisplay(true);
            }
            self.arm_peek();
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            if self.ivars().chooser.borrow().is_some() || self.deleting() {
                return;
            }
            let (x, y) = self.point(event);
            let (over_list, over_treemap) = self
                .with(|viewer| {
                    let layout = viewer.layout;
                    (
                        layout.list.is_some_and(|list| list.contains(x, y)),
                        layout.treemap.contains(x, y),
                    )
                })
                .unwrap_or_default();
            // A mouse's wheel over the treemap zooms; a trackpad's two fingers do not, as
            // they scroll everywhere else — a pinch zooms instead (`magnifyWithEvent:`).
            if over_treemap && !event.hasPreciseScrollingDeltas() {
                let delta = event.scrollingDeltaY();
                if delta > 0.0 {
                    self.update(Viewer::zoom_in);
                } else if delta < 0.0 {
                    self.update(Viewer::zoom_out);
                }
                return;
            }
            if !over_list {
                return;
            }
            // A trackpad reports points; a wheel, lines of about three rows.
            let delta = if event.hasPreciseScrollingDeltas() {
                -event.scrollingDeltaY() / ROW
            } else {
                -event.scrollingDeltaY() * 3.0
            };
            let scrolled = self.ivars().scrolled.get() + delta;
            let rows = scrolled.trunc();
            self.ivars().scrolled.set(scrolled - rows);
            if rows != 0.0 {
                self.with(|viewer| viewer.scroll_list(rows as isize));
                self.setNeedsDisplay(true);
            }
        }

        #[unsafe(method(magnifyWithEvent:))]
        fn magnify_with_event(&self, event: &NSEvent) {
            if self.ivars().chooser.borrow().is_some() || self.deleting() {
                return;
            }
            let (x, y) = self.point(event);
            if self.with(|viewer| viewer.layout.treemap.contains(x, y)) != Some(true) {
                return;
            }
            // A step for each quarter of magnification, however the pinch arrives.
            let pinched = self.ivars().magnified.get() + event.magnification() * 4.0;
            let steps = pinched.trunc();
            self.ivars().magnified.set(pinched - steps);
            for _ in 0..(steps.abs() as usize) {
                if steps > 0.0 {
                    self.update(Viewer::zoom_in);
                } else {
                    self.update(Viewer::zoom_out);
                }
            }
        }

        /// The mouse's back (thumb) button goes up a folder.
        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            if event.buttonNumber() == 3 && self.ivars().chooser.borrow().is_none() && !self.deleting() {
                self.update(Viewer::go_up);
            }
        }

        // ------------------------------------------------------------ menu commands

        #[unsafe(method(scanFolder:))]
        fn scan_folder(&self, _sender: Option<&AnyObject>) {
            let panel = NSOpenPanel::openPanel(self.mtm());
            panel.setCanChooseDirectories(true);
            panel.setCanChooseFiles(false);
            panel.setAllowsMultipleSelection(false);
            panel.setPrompt(Some(&NSString::from_str("Scan")));
            panel.setMessage(Some(&NSString::from_str("Choose a folder to scan")));
            if panel.runModal() == NSModalResponseOK
                && let Some(path) = panel.URLs().firstObject().and_then(|url| url.to_file_path())
            {
                self.start_scan(&path);
            }
        }

        #[unsafe(method(openSelected:))]
        fn open_selected(&self, _sender: Option<&AnyObject>) {
            let file = self.update(Viewer::open_in_hand);
            if let Some(url) = file.flatten().and_then(NSURL::from_file_path) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }

        /// The app menu's Licences…: duscape's licence and every third party's
        /// (`libduscape::about::licenses`), written to a text file and opened as a double-click
        /// would open it (TextEdit), since they are too long for a panel.
        #[unsafe(method(showLicences:))]
        fn show_licences(&self, _sender: Option<&AnyObject>) {
            match libduscape::about::licenses_file() {
                Ok(path) => {
                    if let Some(url) = NSURL::from_file_path(&path) {
                        NSWorkspace::sharedWorkspace().openURL(&url);
                    }
                }
                Err(error) => {
                    self.update(|viewer| viewer.say(format!("Could not open the licences: {error}")));
                }
            }
        }

        #[unsafe(method(enclosingFolder:))]
        fn enclosing_folder(&self, _sender: Option<&AnyObject>) {
            self.update(Viewer::go_up);
        }

        #[unsafe(method(showInFinder:))]
        fn show_in_finder(&self, _sender: Option<&AnyObject>) {
            let urls: Vec<Retained<NSURL>> = self
                .paths_or_folder()
                .into_iter()
                .filter_map(NSURL::from_file_path)
                .collect();
            if urls.is_empty() {
                return;
            }
            let urls: Vec<&NSURL> = urls.iter().map(|url| &**url).collect();
            NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_slice(&urls));
        }

        #[unsafe(method(quickLook:))]
        fn quick_look(&self, _sender: Option<&AnyObject>) {
            self.toggle_quick_look();
        }

        #[unsafe(method(moveToTrash:))]
        fn move_to_trash(&self, _sender: Option<&AnyObject>) {
            self.remove(false);
        }

        #[unsafe(method(deleteImmediately:))]
        fn delete_immediately(&self, _sender: Option<&AnyObject>) {
            self.remove(true);
        }

        #[unsafe(method(copy:))]
        fn copy(&self, _sender: Option<&AnyObject>) {
            self.copy_paths(true);
        }

        #[unsafe(method(copyAsPathname:))]
        fn copy_as_pathname(&self, _sender: Option<&AnyObject>) {
            self.copy_paths(false);
        }

        /// The context menu's Copy Path: relative to the folder the app was started in, where
        /// it was started from a terminal, as the other viewers copy.
        #[unsafe(method(copyRelativePath:))]
        fn copy_relative_path(&self, _sender: Option<&AnyObject>) {
            let Some((text, label)) = self.with(|viewer| viewer.copied_paths(false)).flatten() else {
                return;
            };
            let message = if put_on_pasteboard(&text) {
                format!("{label} {text}")
            } else {
                "Could not copy to the clipboard".to_string()
            };
            self.update(|viewer| viewer.say(message));
        }

        #[unsafe(method(selectAll:))]
        fn select_all(&self, _sender: Option<&AnyObject>) {
            self.update(Viewer::mark_all);
        }

        #[unsafe(method(toggleApparentSize:))]
        fn toggle_apparent_size(&self, _sender: Option<&AnyObject>) {
            self.update(Viewer::toggle_size);
        }

        #[unsafe(method(zoomIn:))]
        fn zoom_in(&self, _sender: Option<&AnyObject>) {
            self.update(Viewer::zoom_in);
        }

        #[unsafe(method(zoomOut:))]
        fn zoom_out(&self, _sender: Option<&AnyObject>) {
            self.update(Viewer::zoom_out);
        }

        #[unsafe(method(resetZoom:))]
        fn reset_zoom(&self, _sender: Option<&AnyObject>) {
            self.update(Viewer::reset_zoom);
        }

        #[unsafe(method(rescanFolder:))]
        fn rescan_folder(&self, _sender: Option<&AnyObject>) {
            self.update(Viewer::rescan_selected);
        }

        #[unsafe(method(rescanEverything:))]
        fn rescan_everything(&self, _sender: Option<&AnyObject>) {
            self.update(Viewer::rescan_all);
        }

        #[unsafe(method(toggleSidebar:))]
        fn toggle_sidebar(&self, _sender: Option<&AnyObject>) {
            self.update(Viewer::toggle_sidebar);
        }

        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            self.validate(item)
        }

        // ------------------------------------------------------------ Quick Look

        #[unsafe(method(acceptsPreviewPanelControl:))]
        fn accepts_preview_panel_control(&self, _panel: Option<&QLPreviewPanel>) -> bool {
            true
        }

        #[unsafe(method(beginPreviewPanelControl:))]
        fn begin_preview_panel_control(&self, panel: Option<&QLPreviewPanel>) {
            if let Some(panel) = panel {
                // SAFETY: the panel is told to let go of this view in `endPreviewPanelControl:`,
                // and the view lives as long as the window.
                unsafe {
                    panel.setDataSource(Some(ProtocolObject::from_ref(self)));
                    panel.setDelegate(Some(self));
                }
            }
        }

        #[unsafe(method(endPreviewPanelControl:))]
        fn end_preview_panel_control(&self, panel: Option<&QLPreviewPanel>) {
            if let Some(panel) = panel {
                // SAFETY: clearing both is always allowed.
                unsafe {
                    panel.setDataSource(None);
                    panel.setDelegate(None);
                }
            }
        }
    }

    unsafe impl QLPreviewPanelDataSource for DiskView {
        #[unsafe(method(numberOfPreviewItemsInPreviewPanel:))]
        fn number_of_preview_items(&self, _panel: Option<&QLPreviewPanel>) -> NSInteger {
            self.quick_look_paths().len() as NSInteger
        }

        #[unsafe(method_id(previewPanel:previewItemAtIndex:))]
        fn preview_item(
            &self,
            _panel: Option<&QLPreviewPanel>,
            index: NSInteger,
        ) -> Option<Retained<ProtocolObject<dyn QLPreviewItem>>> {
            self.quick_look_paths()
                .into_iter()
                .nth(index as usize)
                .and_then(NSURL::from_file_path)
                .map(ProtocolObject::from_retained)
        }
    }

    unsafe impl NSWindowDelegate for DiskView {}

    unsafe impl QLPreviewPanelDelegate for DiskView {
        /// Keys pressed in the panel move through the folder here, and the panel follows.
        #[unsafe(method(previewPanel:handleEvent:))]
        fn preview_panel_handle_event(
            &self,
            _panel: Option<&QLPreviewPanel>,
            event: Option<&NSEvent>,
        ) -> bool {
            match event {
                Some(event) if event.r#type() == objc2_app_kit::NSEventType::KeyDown => {
                    self.key(event)
                }
                _ => false,
            }
        }
    }

    // A folder dropped on the window is scanned.
    unsafe impl NSDraggingDestination for DiskView {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            // Not while a delete runs: a new scan would replace the viewer and leave the delete
            // going with no box and no Cancel.
            if dropped_folder(sender).is_some() && !self.deleting() {
                NSDragOperation::Generic
            } else {
                NSDragOperation::None
            }
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag_operation(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            match dropped_folder(sender) {
                Some(path) => {
                    self.start_scan(&path);
                    true
                }
                None => false,
            }
        }
    }
);

thread_local! {
    /// The window's view, for work coming back from other threads to find.
    static VIEW: OnceCell<Retained<DiskView>> = const { OnceCell::new() };
}

/// Whether a wake for the details panel to follow the pointer is on its way (`arm_peek`).
static PEEK_PENDING: AtomicBool = AtomicBool::new(false);
/// While a delete runs: a thread redraws every `REDRAW_EVERY`, for its box and its count.
static DELETE_TICKING: AtomicBool = AtomicBool::new(false);

/// Whether frames are wanted, whether the frame thread is alive, and whether a frame is waiting
/// on the main queue.
static FRAMES: AtomicBool = AtomicBool::new(false);
static FRAME_THREAD: AtomicBool = AtomicBool::new(false);
static FRAME_QUEUED: AtomicBool = AtomicBool::new(false);

/// A frame every 16 ms while the tiles slide: one thread of its own sleeps between them, and no
/// more than one frame waits on the main queue. Frames wanted again while the thread is on its
/// way out keep it going rather than start a second one.
fn start_frames() {
    FRAMES.store(true, Ordering::Release);
    if FRAME_THREAD.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = ::std::thread::Builder::new()
        .name("frames".to_string())
        .spawn(|| {
            loop {
                while FRAMES.load(Ordering::Acquire) {
                    ::std::thread::sleep(::std::time::Duration::from_millis(16));
                    if !FRAME_QUEUED.swap(true, Ordering::AcqRel) {
                        on_main(DiskView::frame);
                    }
                }
                FRAME_THREAD.store(false, Ordering::Release);
                // Wanted again between the last look and leaving: stay, unless another thread
                // has started meanwhile.
                if !FRAMES.load(Ordering::Acquire) || FRAME_THREAD.swap(true, Ordering::AcqRel) {
                    break;
                }
            }
        });
}

/// Run `work` on the main thread with the view. Should the viewer be borrowed at that moment,
/// it goes back on the queue rather than be lost.
pub fn on_main(work: impl FnOnce(&DiskView) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        let Some(view) = VIEW.with(|cell| cell.get().cloned()) else {
            return;
        };
        if view.ivars().viewer.try_borrow_mut().is_err() {
            on_main(work);
            return;
        }
        work(&view);
    });
}

impl DiskView {
    pub fn new(mtm: MainThreadMarker, frame: NSRect, options: ScanOptions) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            viewer: RefCell::new(None),
            image: RefCell::new(None),
            crumbs: RefCell::new(Vec::new()),
            chooser: RefCell::new(None),
            chooser_rows: RefCell::new(Vec::new()),
            previewer: OnceCell::new(),
            options: Cell::new(options),
            scrolled: Cell::new(0.0),
            magnified: Cell::new(0.0),
            outline_behind: Cell::new(false),
            context_menu: RefCell::new(None),
        });
        // SAFETY: the superclass's designated initialiser, on the instance just allocated.
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        // SAFETY: the view owns the area, and `InVisibleRect` keeps it matched to the view.
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::MouseMoved
                    | NSTrackingAreaOptions::ActiveInKeyWindow
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(&view),
                None,
            )
        };
        view.addTrackingArea(&area);
        let file_url = appkit::pasteboard_type_file_url();
        view.registerForDraggedTypes(&NSArray::from_slice(&[file_url]));
        VIEW.with(|cell| {
            let _ = cell.set(view.clone());
        });
        let _ = view
            .ivars()
            .previewer
            .set(Previewer::spawn(|generation, loaded| {
                on_main(move |view| view.preview_arrived(generation, loaded));
            }));
        view
    }

    /// The window's pixels per point: 2 on a Retina screen. Before the view is in a window,
    /// the main screen's.
    fn backing_scale(&self) -> f64 {
        match self.window() {
            Some(window) => window.backingScaleFactor(),
            None => {
                NSScreen::mainScreen(self.mtm()).map_or(1.0, |screen| screen.backingScaleFactor())
            }
        }
    }

    /// Run `change` on the viewer, if there is one and it is free.
    fn with<R>(&self, change: impl FnOnce(&mut Viewer) -> R) -> Option<R> {
        let mut viewer = self.ivars().viewer.try_borrow_mut().ok()?;
        viewer.as_deref_mut().map(change)
    }

    /// Opened with no folder: the volumes to choose from, in the window.
    pub fn show_chooser(&self) {
        self.ivars().chooser.replace(Some(Chooser::new(true)));
        self.setNeedsDisplay(true);
    }

    /// The path bar's button: the chooser over the scan, with a way back to it.
    fn open_chooser(&self) {
        let chooser = match self.with(|viewer| viewer.root().to_path_buf()) {
            Some(root) => Chooser::new(true).with_cancel(&root),
            None => Chooser::new(true),
        };
        self.ivars().chooser.replace(Some(chooser));
        self.setNeedsDisplay(true);
    }

    /// Back from the chooser to the scan under it.
    fn close_chooser(&self) {
        self.ivars().chooser.replace(None);
        self.changed();
    }

    /// The chooser's keys. Whether the key was one of its: Escape with no scan to go back to is
    /// not, as the window closes by its button or ⌘W.
    fn chooser_key(&self, key: Key) -> bool {
        let bounds = self.bounds();
        let bounds = Rect::new(0.0, 0.0, bounds.size.width, bounds.size.height);
        let answer = match self.ivars().chooser.borrow_mut().as_mut() {
            Some(chooser) => chooser.key(key, bounds),
            None => return false,
        };
        match answer {
            Answer::Moved => self.setNeedsDisplay(true),
            Answer::Row(row) => self.choose_row(row),
            Answer::Cancel => self.close_chooser(),
            Answer::Close | Answer::NotAKey => return false,
        }
        true
    }

    /// The chooser's row `index` chosen: the folder dialog, or a scan of the volume or folder.
    fn choose_row(&self, index: usize) {
        let target = self
            .ivars()
            .chooser
            .borrow()
            .as_ref()
            .and_then(|chooser| chooser.target(index))
            .cloned();
        match target {
            Some(Target::Scan(path)) => self.start_scan(&path),
            // SAFETY: the view's own action method, which takes an optional sender.
            Some(Target::Dialog) => unsafe {
                let _: () = msg_send![self, scanFolder: Option::<&objc2::runtime::AnyObject>::None];
            },
            Some(Target::Cancel) => self.close_chooser(),
            None => {}
        }
    }

    /// Run `change` on the viewer, then bring the window up to date with it.
    fn update<R>(&self, change: impl FnOnce(&mut Viewer) -> R) -> Option<R> {
        let result = self.with(change);
        self.changed();
        result
    }

    /// Wake when the details panel is to follow the pointer (`Viewer::peek_due`), if it is to:
    /// one thread sleeps until then and comes back on the main queue; a wake that finds the
    /// pointer moved since sleeps again for the rest.
    fn arm_peek(&self) {
        let Some(due) = self.with(|viewer| viewer.peek_due()).flatten() else {
            return;
        };
        if PEEK_PENDING.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = ::std::thread::Builder::new()
            .name("peek".to_string())
            .spawn(move || {
                ::std::thread::sleep(due);
                on_main(|view| {
                    PEEK_PENDING.store(false, Ordering::Release);
                    if view.with(duscape_viewer::state::Viewer::peek_tick) == Some(true) {
                        view.changed();
                    }
                    view.arm_peek();
                });
            });
    }

    /// After any change: the title, the preview, and a redraw.
    fn changed(&self) {
        let Ok(mut slot) = self.ivars().viewer.try_borrow_mut() else {
            return;
        };
        let Some(viewer) = slot.as_deref_mut() else {
            return;
        };
        if let Some(window) = self.window() {
            window.setTitle(&NSString::from_str(&viewer.title()));
            window.setSubtitle(&NSString::from_str(&viewer.subtitle()));
            let url = NSURL::from_directory_path(viewer.tree.get_current_path());
            window.setRepresentedURL(url.as_deref());
        }
        if let Some((generation, path)) = viewer.wanted_preview() {
            self.ivars().image.replace(None);
            if let Some(previewer) = self.ivars().previewer.get() {
                previewer.request(generation, path);
            }
        } else if viewer.preview == Preview::None {
            self.ivars().image.replace(None);
        }
        let animating = viewer.animating();
        drop(slot);
        self.arm_peek();
        if animating {
            start_frames();
        }
        self.setNeedsDisplay(true);
    }

    /// A frame of the tiles' slide.
    fn frame(&self) {
        FRAME_QUEUED.store(false, Ordering::Release);
        let going = self.with(|viewer| viewer.animate(::std::time::Instant::now()));
        if going != Some(true) {
            FRAMES.store(false, Ordering::Release);
            self.changed();
            return;
        }
        self.setNeedsDisplay(true);
    }

    fn point(&self, event: &NSEvent) -> (f64, f64) {
        let point: NSPoint = self.convertPoint_fromView(event.locationInWindow(), None);
        (point.x, point.y)
    }

    /// A key, whether pressed here or in the Quick Look panel. Returns whether it meant anything.
    fn key(&self, event: &NSEvent) -> bool {
        // While a delete runs, Escape stops it and no other key is taken: the tree still holds
        // what is going.
        if self.deleting() {
            if event.keyCode() == 53 {
                self.with(|viewer| viewer.cancel_delete());
                self.setNeedsDisplay(true);
            }
            return true;
        }
        if self.ivars().chooser.borrow().is_some() {
            return shared_key(event).is_some_and(|key| self.chooser_key(key));
        }
        let flags = event.modifierFlags();
        if flags.intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control) {
            return false;
        }
        // Space.
        if event.keyCode() == 49 {
            self.toggle_quick_look();
            return true;
        }
        let shift = flags.contains(NSEventModifierFlags::Shift);
        let asked = shared_key(event)
            .and_then(|key| self.with(|viewer| viewer.key(key, shift, false)))
            .unwrap_or(Asked::NotAKey);
        match asked {
            Asked::Done => self.changed(),
            Asked::Remove { permanently } => self.remove(permanently),
            // Copying is ⌘C, which is the menu's.
            Asked::CopyPaths { .. } | Asked::NotAKey => return false,
        }
        self.reload_quick_look();
        true
    }

    // ---------------------------------------------------------------- scanning

    /// Scan `root`, in place of whatever the window showed. Not while a delete runs: the
    /// viewer it replaced would take the delete's box and Cancel with it, the delete going on.
    pub fn start_scan(&self, root: &Path) {
        if self.deleting() {
            self.update(|viewer| viewer.say("A new scan waits for the delete to finish"));
            return;
        }
        let root = match scan::folder(root) {
            Ok(root) => root,
            Err(path) => {
                self.alert(
                    NSAlertStyle::Warning,
                    &format!("“{path}” is not a folder"),
                    "Choose a folder to scan with File ▸ Scan Folder…, or drop one on the window.",
                    &["OK"],
                );
                return;
            }
        };
        self.ivars().chooser.replace(None);
        self.ivars().image.replace(None);
        let options = self.ivars().options.get();
        if self.ivars().viewer.borrow().is_none() {
            let viewer = self.new_viewer(&root, options);
            self.ivars().viewer.replace(Some(Box::new(viewer)));
        }
        let scale = self.backing_scale();
        self.update(|viewer| {
            // The window may have gone to a screen of another scale with no change of size.
            viewer.set_pixel_scale(scale);
            viewer.scan(&root, options, |scan_id, report| {
                on_main(move |view| view.scan_report(scan_id, report));
            });
        });
    }

    /// The window's viewer, on `root`: what is set here stays for every folder scanned after.
    fn new_viewer(&self, root: &Path, options: ScanOptions) -> Viewer {
        let kind = if options.show_apparent_size {
            SizeKind::Apparent
        } else {
            SizeKind::Disk
        };
        let mut viewer = Viewer::new(root, kind, 0);
        viewer.set_tree_view(true);
        // Tiles slide to each new layout (`DUSCAPE_ANIMATE`, off by default); the steady
        // layout keeps them in their rows as sizes change (`DUSCAPE_NO_STEADY` turns it off,
        // for comparing).
        viewer.set_animation(::std::env::var_os("DUSCAPE_ANIMATE").is_some());
        viewer.set_steady(::std::env::var_os("DUSCAPE_NO_STEADY").is_none());
        // The treemap in the screen's pixels: every entry big enough to see gets a tile.
        viewer.set_pixel_scale(self.backing_scale());
        let bounds = self.bounds();
        viewer.resize(bounds.size.width, bounds.size.height);
        viewer
    }

    fn scan_report(&self, scan_id: u64, report: Report) {
        let report = self.with(|viewer| viewer.current(scan_id, report));
        match report.flatten() {
            Some(Report::Batch(summaries)) => {
                self.with(|viewer| viewer.absorb_summaries(summaries));
                if !self.ivars().outline_behind.replace(true) {
                    on_main(|view| {
                        view.ivars().outline_behind.set(false);
                        view.update(Viewer::catch_up);
                    });
                }
            }
            Some(Report::Done(tree, small)) => self.scan_done(*tree, small),
            Some(Report::Refined(generation, found, left)) => {
                self.update(|viewer| viewer.refined(generation, found, left));
            }
            Some(Report::Volume(sample)) => {
                self.update(|viewer| viewer.volume_sample(sample));
            }
            Some(Report::Rescanned(id, outcome)) => {
                self.update(|viewer| viewer.rescan_done(id, outcome));
                self.reload_quick_look();
            }
            None => {}
        }
    }

    fn scan_done(&self, tree: FileTree, small: duscape_scan::refine::SmallFiles) {
        self.update(|viewer| viewer.finish_scan_with(tree, small));
        if duscape_viewer::passes::paint_times() {
            self.with(|viewer| eprintln!("scan done: {}", viewer.subtitle()));
        }
        if super::script::run_from_environment() {
            return;
        }
        if let Some(path) = ::std::env::var_os("DUSCAPE_MAC_SNAPSHOT") {
            // Long enough for the preview of what is in hand to arrive.
            ::std::thread::spawn(move || {
                ::std::thread::sleep(::std::time::Duration::from_millis(500));
                on_main(move |view| {
                    view.snapshot(Path::new(&path));
                    NSApplication::sharedApplication(view.mtm()).terminate(None);
                });
            });
        }
    }

    /// Draw the window's contents into a PNG at `path`: a way to look at the drawing without
    /// screen access, for development (`DUSCAPE_MAC_SNAPSHOT=out.png duscape-mac FOLDER`).
    pub fn snapshot(&self, path: &Path) {
        let bounds = self.bounds();
        let Some(bitmap) = self.bitmapImageRepForCachingDisplayInRect(bounds) else {
            return;
        };
        self.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
        // SAFETY: no properties are passed.
        let png = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        };
        if let Some(png) = png {
            png.writeToFile_atomically(&NSString::from_str(&path.to_string_lossy()), true);
        }
    }

    fn preview_arrived(&self, generation: u64, loaded: Loaded) {
        let (preview, image) = loaded.shown(decode);
        if self.with(|viewer| viewer.preview_ready(generation, preview)) == Some(true) {
            self.ivars().image.replace(image);
            self.setNeedsDisplay(true);
        }
    }

    /// Choose `title` from the context menu last opened, or with `None` close it. Returns
    /// whether there was such an item.
    pub fn choose_from_context_menu(&self, title: Option<&str>) -> bool {
        let Some(menu) = self.ivars().context_menu.take() else {
            return false;
        };
        let chosen = match title {
            Some(title) => {
                let index = menu.indexOfItemWithTitle(&NSString::from_str(title));
                if index >= 0 {
                    menu.performActionForItemAtIndex(index);
                }
                index >= 0
            }
            None => true,
        };
        menu.cancelTracking();
        chosen
    }

    /// What the viewer holds, as `name: value` lines, for a script to compare (`script`).
    pub fn state_for_script(&self) -> String {
        let window = self.window();
        let title = window
            .as_ref()
            .map_or_default(|window| window.title().to_string());
        let app = NSApplication::sharedApplication(self.mtm());
        let key_window = app.keyWindow().map_or_default(|window| {
            // Without the prefix of the subclass key-value observing makes at run time.
            let class = window.class().name().to_string_lossy().into_owned();
            let class = class.trim_start_matches("NSKVONotifying_").to_string();
            format!("{} ({class})", window.title())
        });
        let key_window = format!("{key_window}, active {}", app.isActive());
        let lossy = |names: &[::std::ffi::OsString]| {
            names
                .iter()
                .map(|name| name.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" | ")
        };
        let viewer = self.ivars().viewer.borrow();
        let Some(viewer) = viewer.as_deref() else {
            return format!("viewer: none\ntitle: {title}\n");
        };
        let listing: Vec<_> = viewer
            .board
            .listing()
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        // The tree's rows, and the one in hand, each as its path from the folder shown.
        let row_path = |path: &[::std::ffi::OsString]| {
            path.iter()
                .map(|name| name.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        };
        let rows: Vec<String> = viewer
            .rows()
            .iter()
            .map(|row| row_path(&row.path))
            .collect();
        let cursor = viewer
            .cursor_entry()
            .map_or_default(|row| row_path(&row.path));
        let (status, totals) = viewer.status();
        [
            ("title", title),
            ("key window", key_window),
            ("path", lossy(&viewer.tree.current_folder_names)),
            ("listing", lossy(&listing)),
            ("selected", lossy(viewer.selected.as_slice())),
            ("rows", rows.join(" | ")),
            ("cursor", cursor),
            (
                "marked",
                viewer
                    .marked
                    .iter()
                    .map(|path| row_path(path))
                    .collect::<Vec<_>>()
                    .join(" | "),
            ),
            ("focus", format!("{:?}", viewer.focus())),
            ("zoom", viewer.board.zoom_level.to_string()),
            ("apparent", viewer.showing_apparent().to_string()),
            ("sidebar", viewer.sidebar.to_string()),
            ("scanning", viewer.scanning.to_string()),
            ("preview", format!("{:?}", viewer.preview)),
            ("image", self.ivars().image.borrow().is_some().to_string()),
            (
                "chooser",
                self.ivars().chooser.borrow().is_some().to_string(),
            ),
            ("status", status),
            ("totals", totals),
        ]
        .iter()
        .map(|(name, value)| format!("{name}: {value}\n"))
        .collect()
    }

    // ---------------------------------------------------------------- acting on entries

    /// What a command acts on: the marked entries or the one in hand, else the folder shown.
    fn paths_or_folder(&self) -> Vec<PathBuf> {
        self.with(|viewer| viewer.reveal_paths_or_folder())
            .unwrap_or_default()
    }

    fn copy_paths(&self, quoted: bool) {
        let paths = self.paths_or_folder();
        if paths.is_empty() {
            return;
        }
        // Quoted for the shell, like the terminal viewer's copies; or plain, one per line, like
        // Finder's Copy as Pathname.
        let text = if quoted {
            paths
                .iter()
                .map(|path| quote_path_for_shell(path))
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            paths
                .iter()
                .map(|path| path.to_string_lossy())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let copied = put_on_pasteboard(&text);
        let message = match (copied, paths.len()) {
            (false, _) => "Could not copy to the clipboard".to_string(),
            (true, 1) => format!("Copied {text}"),
            (true, n) => format!("Copied {} paths", DisplayCount(n as u64)),
        };
        self.update(|viewer| viewer.say(message));
    }

    /// Move what is marked or in hand to the Trash, or delete it for good, once confirmed.
    fn remove(&self, permanently: bool) {
        match self.update(|viewer| {
            viewer.prepare_delete(move |reply| {
                on_main(move |view| view.confirm_delete(reply, permanently));
            })
        }) {
            Some(Ok(true)) => self.tick_while_deleting(),
            Some(Err(error)) => {
                self.alert(
                    NSAlertStyle::Warning,
                    "Could not check the selection",
                    &error,
                    &["OK"],
                );
            }
            _ => {}
        }
    }

    fn confirm_delete(&self, reply: deleting::Prepared, permanently: bool) {
        let Some((result, scan_id, busy)) = self.update(|viewer| {
            (
                viewer.prepared(reply),
                viewer.scan_id,
                viewer.deleting().is_some(),
            )
        }) else {
            return;
        };
        if !busy {
            DELETE_TICKING.store(false, Ordering::Release);
        }
        let Some(result) = result else { return };
        let files = match result {
            Ok(files) => files,
            Err(why) => {
                self.alert(
                    NSAlertStyle::Warning,
                    "This cannot be deleted",
                    &why,
                    &["OK"],
                );
                return;
            }
        };
        let question = deleting::confirmation(&files, permanently);
        let style = if permanently {
            NSAlertStyle::Critical
        } else {
            NSAlertStyle::Warning
        };
        let buttons = [question.verb, "Cancel"];
        if self.alert(style, &question.title, &question.detail, &buttons)
            != NSAlertFirstButtonReturn
        {
            return;
        }

        let done = move |id, ended: Vec<Ended>| {
            on_main(move |view| view.delete_done(scan_id, id, &ended));
        };
        let started = self.with(|viewer| {
            if viewer.scan_id != scan_id {
                return Err("The scan changed during confirmation".into());
            }
            if permanently {
                viewer.start_delete(files, true, deleting::for_good, done)
            } else {
                viewer.start_delete(
                    files,
                    false,
                    |file, tally| deleting::moving(file, tally, trash),
                    done,
                )
            }
        });
        match started {
            Some(Ok(())) => self.tick_while_deleting(),
            Some(Err(error)) => {
                self.alert(NSAlertStyle::Warning, "Could not remove", &error, &["OK"]);
            }
            None => {}
        }
    }

    /// Whether a delete is under way, when no other input is taken.
    fn deleting(&self) -> bool {
        self.with(|viewer| viewer.deleting().is_some()) == Some(true)
    }

    /// Redraw every `REDRAW_EVERY` until the delete under way reports: its box comes up once it
    /// has run `SHOW_AFTER`, and its count moves.
    fn tick_while_deleting(&self) {
        if DELETE_TICKING.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = ::std::thread::Builder::new()
            .name("delete_ticks".to_string())
            .spawn(|| {
                while DELETE_TICKING.load(Ordering::Acquire) {
                    ::std::thread::sleep(REDRAW_EVERY);
                    on_main(|view| view.setNeedsDisplay(true));
                }
            });
    }

    /// A delete has ended: what went comes off the tree, and what failed is said. One started
    /// under a scan since replaced is the old tree's, and dropped.
    fn delete_done(&self, scan_id: u64, id: u64, ended: &[Ended]) {
        DELETE_TICKING.store(false, Ordering::Release);
        let failure = self
            .update(|viewer| (viewer.scan_id == scan_id).then(|| viewer.delete_done(id, ended)))
            .flatten()
            .flatten();
        self.reload_quick_look();
        if let Some(failure) = failure {
            self.alert(
                NSAlertStyle::Warning,
                &failure.title,
                &failure.detail,
                &["OK"],
            );
        }
    }

    /// An app-modal alert. Returns which button closed it (`NSAlertFirstButtonReturn` + n).
    fn alert(
        &self,
        style: NSAlertStyle,
        message: &str,
        detail: &str,
        buttons: &[&str],
    ) -> NSInteger {
        let alert = NSAlert::new(self.mtm());
        alert.setAlertStyle(style);
        alert.setMessageText(&NSString::from_str(message));
        alert.setInformativeText(&NSString::from_str(detail));
        for button in buttons {
            alert.addButtonWithTitle(&NSString::from_str(button));
        }
        alert.runModal()
    }

    fn validate(&self, item: &NSMenuItem) -> bool {
        let Some(action) = item.action() else {
            return true;
        };
        // Over the chooser, the scan under it is not what is shown: only a new scan is offered.
        if self.ivars().chooser.borrow().is_some() {
            return action == sel!(scanFolder:);
        }
        let Ok(viewer) = self.ivars().viewer.try_borrow() else {
            return false;
        };
        let Some(viewer) = viewer.as_deref() else {
            return action == sel!(scanFolder:);
        };
        // While a delete runs nothing is offered: the tree still holds what is going.
        if viewer.deleting().is_some() {
            return false;
        }
        let has_target = !viewer.target_rows().is_empty();
        match action {
            a if a == sel!(moveToTrash:) || a == sel!(deleteImmediately:) => {
                has_target && !viewer.scanning
            }
            a if a == sel!(openSelected:) || a == sel!(quickLook:) => has_target,
            a if a == sel!(enclosingFolder:) => viewer.depth() > 0,
            a if a == sel!(rescanFolder:) || a == sel!(rescanEverything:) => viewer.can_rescan(),
            a if a == sel!(toggleApparentSize:) => {
                item.setState(if viewer.showing_apparent() {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                true
            }
            a if a == sel!(toggleSidebar:) => {
                let title = if viewer.sidebar {
                    "Hide Sidebar"
                } else {
                    "Show Sidebar"
                };
                item.setTitle(&NSString::from_str(title));
                true
            }
            _ => true,
        }
    }

    // ---------------------------------------------------------------- Quick Look

    fn quick_look_paths(&self) -> Vec<PathBuf> {
        self.with(|viewer| viewer.reveal_paths())
            .unwrap_or_default()
    }

    fn toggle_quick_look(&self) {
        let mtm = self.mtm();
        // SAFETY: the shared panel is AppKit's, used on the main thread.
        unsafe {
            let Some(panel) = QLPreviewPanel::sharedPreviewPanel(mtm) else {
                return;
            };
            if QLPreviewPanel::sharedPreviewPanelExists(mtm) && panel.isVisible() {
                panel.orderOut(None);
            } else {
                panel.makeKeyAndOrderFront(None);
            }
        }
    }

    /// Show what is now in hand in the Quick Look panel, if it is open.
    fn reload_quick_look(&self) {
        let mtm = self.mtm();
        // SAFETY: as in `toggle_quick_look`; the panel is not created here if it does not exist.
        unsafe {
            if QLPreviewPanel::sharedPreviewPanelExists(mtm)
                && let Some(panel) = QLPreviewPanel::sharedPreviewPanel(mtm)
                && panel.isVisible()
            {
                panel.reloadData();
            }
        }
    }
}

/// Pictures with more pixels than this are described rather than drawn: 1 GiB decoded, at four
/// bytes a pixel — the limit `libduscape::preview::decode_picture` sets for the terminal viewer.
const MAX_PICTURE_PIXELS: isize = (1 << 30) / 4;

/// The picture in `bytes`, or why it is not drawn.
fn decode(bytes: Vec<u8>) -> Result<Retained<NSImage>, String> {
    let image = NSImage::initWithData(NSImage::alloc(), &NSData::from_vec(bytes))
        .filter(|image| image.size().width > 0.0)
        .ok_or("which this Mac cannot decode")?;
    // Its size in pixels, from its header: the largest of its representations. Decoding happens
    // when it is drawn, so an enormous picture — a few megabytes that expand to gigabytes — is
    // refused before then.
    let pixels = image
        .representations()
        .iter()
        .map(|rep| {
            rep.pixelsWide()
                .max(0)
                .saturating_mul(rep.pixelsHigh().max(0))
        })
        .max();
    if pixels.is_some_and(|pixels| pixels > MAX_PICTURE_PIXELS) {
        return Err("too large to preview".to_string());
    }
    Ok(image)
}

/// The shared key an event is: a hardware key code for the keys that type no character of
/// their own, else the character.
fn shared_key(event: &NSEvent) -> Option<Key> {
    Some(match event.keyCode() {
        123 => Key::Left,
        124 => Key::Right,
        125 => Key::Down,
        126 => Key::Up,
        116 => Key::PageUp,
        121 => Key::PageDown,
        115 => Key::Home,
        119 => Key::End,
        // Return and the keypad's Enter.
        36 | 76 => Key::Enter,
        53 => Key::Escape,
        51 => Key::Backspace,
        48 => Key::Tab,
        // Forward delete.
        117 => Key::Delete,
        96 => Key::F5,
        _ => {
            let typed = event.charactersIgnoringModifiers()?.to_string();
            Key::Char(typed.chars().next()?)
        }
    })
}

/// Move `path` to the Trash — a link itself, never what it points to.
fn trash(path: &Path) -> Result<(), String> {
    let url = NSURL::from_file_path(path).ok_or_else(|| "not a file path".to_string())?;
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|error| error.localizedDescription().to_string())
}

/// The folder being dragged over the window, if it is one folder.
fn dropped_folder(sender: &ProtocolObject<dyn NSDraggingInfo>) -> Option<PathBuf> {
    let pasteboard = sender.draggingPasteboard();
    let url = pasteboard.stringForType(appkit::pasteboard_type_file_url())?;
    let url = NSURL::URLWithString(&url)?;
    let path = url.to_file_path()?;
    path.is_dir().then_some(path)
}

/// What the context menu offers here beyond every viewer's items (`duscape_viewer::menu`).
const PLATFORM: Platform = Platform {
    reveal: "Show in Finder",
    quick_look: true,
    pathname: true,
    trash: true,
    // In the app menu instead (`mac/mod.rs`).
    about: false,
};

/// The context menu, as `Viewer::context_menu` has it: each item sent along the responder chain
/// to the command the menu bar sends, enabled as the shared menu says.
fn context_menu(mtm: MainThreadMarker, entries: &[Entry]) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    for entry in entries {
        let Entry::Item {
            action,
            label,
            enabled,
        } = entry
        else {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            continue;
        };
        let selector = match action {
            Action::Open => sel!(openSelected:),
            Action::QuickLook => sel!(quickLook:),
            Action::Reveal => sel!(showInFinder:),
            Action::CopyPath => sel!(copyRelativePath:),
            Action::CopyFullPath => sel!(copy:),
            Action::CopyPathname => sel!(copyAsPathname:),
            Action::Rescan => sel!(rescanFolder:),
            Action::RescanAll => sel!(rescanEverything:),
            Action::Trash => sel!(moveToTrash:),
            Action::Delete => sel!(deleteImmediately:),
            // Not offered here (`PLATFORM`), but the app menu's actions if they were.
            Action::About => sel!(orderFrontStandardAboutPanel:),
            Action::Licences => sel!(showLicences:),
        };
        // SAFETY: each action is a method of `DiskView`, found along the responder chain.
        let item = unsafe {
            menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(label),
                Some(selector),
                &NSString::from_str(""),
            )
        };
        item.setEnabled(*enabled);
    }
    menu
}

/// `text` on the general pasteboard, as a string. Whether it took.
fn put_on_pasteboard(text: &str) -> bool {
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    pasteboard.setString_forType(&NSString::from_str(text), appkit::pasteboard_type_string())
}
