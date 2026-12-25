//! The X11 backend, on `x11rb` — pure Rust, no Xlib: one window, its events read on a thread of
//! their own and turned into [`Input`], the frame put up whole with `PutImage`, the core keyboard
//! mapping, and the clipboard when no tool owns it.

use ::std::borrow::Cow;
use ::std::sync::atomic::{AtomicU64, Ordering};
use ::std::sync::{Arc, Mutex};

use x11rb::connection::Connection;
use x11rb::image::{BitsPerPixel, ColorComponent, Image, ImageOrder, PixelLayout, ScanlinePad};
use x11rb::properties::WmSizeHints;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, CreateGCAux,
    CreateWindowAux, EventMask, Gcontext, Gravity, PropMode, SELECTION_NOTIFY_EVENT,
    SelectionNotifyEvent, SelectionRequestEvent, VisualClass, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::backend::{Backend, Button, Input, Mods, level_keysym};
use crate::canvas::Canvas;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        _NET_WM_NAME,
        _NET_WM_ICON,
        UTF8_STRING,
        CLIPBOARD,
        TARGETS,
    }
}

/// `_NET_WM_ICON`'s value: for each size its width, its height, then its pixels as
/// `0xAARRGGBB`, rows top to bottom.
fn net_wm_icon(sizes: &[u32]) -> Vec<u32> {
    let mut data = Vec::new();
    for &size in sizes {
        data.extend([size, size]);
        let rgba = duscape_viewer::icon::rgba(size);
        data.extend(rgba.as_chunks::<4>().0.iter().map(|&[r, g, b, a]| {
            u32::from(a) << 24 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
        }));
    }
    data
}

/// Modifier bits in an event's `state`.
const SHIFT: u16 = 1;
const LOCK: u16 = 2;
const CONTROL: u16 = 4;
/// Mod2, which every keymap in use gives Num Lock.
const NUM_LOCK: u16 = 16;

/// The core keyboard mapping: keysyms per keycode, columns 0 and 1 being without and with Shift.
struct Keymap {
    min_keycode: u8,
    per_keycode: u8,
    keysyms: Vec<u32>,
}

impl Keymap {
    fn fetch(conn: &RustConnection) -> Result<Self, String> {
        let setup = conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let reply = conn
            .get_keyboard_mapping(min, max - min + 1)
            .map_err(|error| format!("keyboard mapping: {error}"))?
            .reply()
            .map_err(|error| format!("keyboard mapping: {error}"))?;
        Ok(Self {
            min_keycode: min,
            per_keycode: reply.keysyms_per_keycode,
            keysyms: reply.keysyms,
        })
    }

    /// The keysym a key press means, given the modifiers held.
    fn keysym(&self, keycode: u8, state: u16) -> Option<u32> {
        let per = usize::from(self.per_keycode);
        let start = usize::from(keycode.checked_sub(self.min_keycode)?) * per;
        let column = |index: usize| self.keysyms.get(start + index).copied().unwrap_or(0);
        let (plain, shifted) = (column(0), column(1));
        if plain == 0 {
            return None;
        }
        Some(level_keysym(
            plain,
            shifted,
            state & SHIFT != 0,
            state & LOCK != 0,
            state & NUM_LOCK != 0,
        ))
    }
}

/// What the event thread and the app both reach: the connection, and the clipboard's text.
struct Shared {
    conn: RustConnection,
    window: Window,
    root: Window,
    atoms: Atoms,
    /// Pixels per point, as `f64` bits: read at the start and again whenever the server's
    /// `Xft.dpi` changes, by the event thread.
    scale: AtomicU64,
    /// The least size the window may have, in points: its hints are set again at each scale.
    min: (f64, f64),
    /// The text this window holds on the clipboard, when no clipboard tool took it.
    clipboard: Mutex<Option<Vec<u8>>>,
}

impl Shared {
    fn scale(&self) -> f64 {
        f64::from_bits(self.scale.load(Ordering::Acquire))
    }

    fn set_min_size(&self, scale: f64) -> Result<(), String> {
        let mut hints = WmSizeHints::new();
        hints.min_size = Some(((self.min.0 * scale) as i32, (self.min.1 * scale) as i32));
        hints
            .set_normal_hints(&self.conn, self.window)
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    /// The server's `Xft.dpi` changed (`xrdb`, or a desktop's scaling setting):
    /// read the scale again and, if it moved, report the window at its new size in points, so
    /// the app lays out and draws in the new pixels. `DUSCAPE_SCALE` and `GDK_SCALE` are
    /// fixed for the process, as they are for GTK, and are not read again.
    fn rescale(&self, size: &Mutex<(u16, u16)>, deliver: &impl Fn(Input)) {
        let scale = scale_factor(&self.conn);
        if self.scale.swap(scale.to_bits(), Ordering::AcqRel) == scale.to_bits() {
            return;
        }
        let _ = self.set_min_size(scale);
        let _ = self.conn.flush();
        let (w, h) = *size
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if w > 0 && h > 0 {
            deliver(Input::Resized {
                width: f64::from(w) / scale,
                height: f64::from(h) / scale,
                scale,
            });
        }
    }
}

pub struct X11 {
    shared: Arc<Shared>,
    gc: Gcontext,
    depth: u8,
    /// Where the window's visual keeps each colour in a pixel.
    layout: PixelLayout,
    /// The window's size in pixels, as last drawn.
    size: Arc<Mutex<(u16, u16)>>,
}

/// The layout `Canvas` pixels are in.
fn canvas_layout() -> PixelLayout {
    PixelLayout::new(
        ColorComponent::new(8, 16).expect("a valid component"),
        ColorComponent::new(8, 8).expect("a valid component"),
        ColorComponent::new(8, 0).expect("a valid component"),
    )
}

fn mods(state: u16) -> Mods {
    Mods {
        shift: state & SHIFT != 0,
        control: state & CONTROL != 0,
    }
}

/// Open the display named by `$DISPLAY`: x11rb's way (the socket file, then TCP), else the
/// abstract socket of the same name, which x11rb does not try.
///
/// Xlib tries the abstract socket first, so every other client works where this one did
/// not: an Xorg started by a user — Chrome Remote Desktop's, `-nolisten tcp` — cannot make
/// `/tmp/.X11-unix/X20` in root's `/tmp/.X11-unix` and listens on `@/tmp/.X11-unix/X20`
/// alone (2026-10-08). `abstract_socket::connects_where_the_file_is_missing` keeps this.
/// What the window manager and the desktop read of a new window: that it takes the close
/// button, its class, its icon; and the root's property changes, for the DPI.
fn set_properties(
    conn: &RustConnection,
    root: Window,
    window: Window,
    atoms: &Atoms,
) -> Result<(), String> {
    // The root's `RESOURCE_MANAGER` property is where `Xft.dpi` lives (`xrdb` writes it,
    // and so do GNOME's and KDE's settings daemons when the scaling is changed): told of
    // its changes, the window follows the display's DPI while it runs. The mask is this
    // client's own, so it takes nothing from the window manager's.
    conn.change_window_attributes(
        root,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .map_err(|error| error.to_string())?;
    conn.change_property32(
        PropMode::REPLACE,
        window,
        atoms.WM_PROTOCOLS,
        AtomEnum::ATOM,
        &[atoms.WM_DELETE_WINDOW],
    )
    .map_err(|error| error.to_string())?;
    conn.change_property8(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        // Instance and class both the app's ID: what a desktop matches to the `.desktop`
        // file (its `StartupWMClass`) for the window's icon and name.
        format!("{0}\0{0}\0", duscape_viewer::APP_ID).as_bytes(),
    )
    .map_err(|error| error.to_string())?;
    // The app's icon, a treemap, at the sizes window lists and task bars pick from.
    conn.change_property32(
        PropMode::REPLACE,
        window,
        atoms._NET_WM_ICON,
        AtomEnum::CARDINAL,
        &net_wm_icon(&[16, 32, 48, 64, 128]),
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

fn connect() -> Result<(RustConnection, usize), String> {
    let error = match x11rb::connect(None) {
        Ok(opened) => return Ok(opened),
        Err(error) => error,
    };
    match abstract_socket::connect(None) {
        Ok(opened) => Ok(opened),
        Err(abstract_error) => Err(format!(
            "cannot open the display: {error}; by its abstract socket: {abstract_error}"
        )),
    }
}

/// The display's Linux abstract socket, `@/tmp/.X11-unix/X<n>`.
#[cfg(target_os = "linux")]
mod abstract_socket {
    use ::std::os::linux::net::SocketAddrExt as _;
    use ::std::os::unix::net::{SocketAddr, UnixStream};

    use x11rb::reexports::x11rb_protocol::parse_display::parse_display;
    use x11rb::reexports::x11rb_protocol::xauth::{Family, get_auth};
    use x11rb::rust_connection::{DefaultStream, RustConnection};

    /// The display's name parsed: its abstract address, number and screen; an error for a
    /// display on another host, which has no socket here.
    pub fn address(display: Option<&str>) -> Result<(SocketAddr, u16, usize), String> {
        let named = display
            .map(str::to_owned)
            .or_else(|| ::std::env::var("DISPLAY").ok());
        // `unix:20` is display 20 over a local socket to Xlib; x11rb reads what follows
        // `unix:` as a socket's path (launchd's form) and fails to find one.
        let unix = named
            .as_deref()
            .and_then(|name| name.strip_prefix("unix:"))
            .filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            .map(|rest| format!(":{rest}"));
        let parsed = parse_display(unix.as_deref().or(named.as_deref()))
            .map_err(|error| error.to_string())?;
        let local = parsed.host.is_empty() || parsed.host == "unix";
        let unix = parsed.protocol.is_none() || parsed.protocol.as_deref() == Some("unix");
        if !local || !unix {
            return Err("not a local display".into());
        }
        let address = SocketAddr::from_abstract_name(name(parsed.display))
            .map_err(|error| error.to_string())?;
        Ok((address, parsed.display, parsed.screen.into()))
    }

    /// The socket's name: the file's path, which Xorg binds as an abstract name too.
    pub fn name(display: u16) -> String {
        format!("/tmp/.X11-unix/X{display}")
    }

    /// Connect to the display (`$DISPLAY` when `None`) by its abstract socket, with the
    /// `.Xauthority` cookie `x11rb::connect` would send for a local socket.
    pub fn connect(display: Option<&str>) -> Result<(RustConnection, usize), String> {
        let (address, number, screen) = address(display)?;
        let stream = UnixStream::connect_addr(&address).map_err(|error| error.to_string())?;
        let (stream, _) =
            DefaultStream::from_unix_stream(stream).map_err(|error| error.to_string())?;
        let (auth_name, auth_data) = get_auth(Family::LOCAL, &hostname(), number)
            .ok()
            .flatten()
            .unwrap_or_default();
        let conn =
            RustConnection::connect_to_stream_with_auth_info(stream, screen, auth_name, auth_data)
                .map_err(|error| error.to_string())?;
        Ok((conn, screen))
    }

    /// This machine's name, what a local `.Xauthority` entry is keyed on.
    fn hostname() -> Vec<u8> {
        let mut buffer = [0u8; 256];
        // SAFETY: the buffer is as long as said; a name cut to fit is unterminated, so the
        // length is found in the buffer, not by a terminator.
        let rc = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
        if rc != 0 {
            return Vec::new();
        }
        let end = buffer
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(buffer.len());
        buffer[..end].to_vec()
    }

    #[cfg(test)]
    mod tests {
        use ::std::os::linux::net::SocketAddrExt as _;
        use ::std::os::unix::net::{SocketAddr, UnixListener};

        use super::{address, name};

        /// A display number no server here uses, so the file socket is missing.
        fn free_display() -> u16 {
            let base = 9000 + (::std::process::id() % 1000) as u16;
            (base..base + 1000)
                .find(|number| {
                    !::std::path::Path::new(&name(*number)).exists()
                        && UnixListener::bind_addr(
                            &SocketAddr::from_abstract_name(name(*number)).unwrap(),
                        )
                        .is_ok()
                })
                .expect("a free display number")
        }

        #[test]
        fn connects_where_the_file_is_missing() {
            let number = free_display();
            let display = format!(":{number}.0");
            let listener =
                UnixListener::bind_addr(&SocketAddr::from_abstract_name(name(number)).unwrap())
                    .unwrap();
            listener.set_nonblocking(true).unwrap();

            // x11rb's own connect finds nothing: no file, no TCP.
            assert!(x11rb::connect(Some(&display)).is_err());

            // Ours reaches the listener (and then fails the handshake, which it cannot
            // give): what matters is that a connection arrives.
            let (parsed, parsed_number, screen) = address(Some(&display)).unwrap();
            assert_eq!(parsed_number, number);
            assert_eq!(screen, 0);
            assert_eq!(parsed.as_abstract_name(), Some(name(number).as_bytes()));
            let _ = ::std::os::unix::net::UnixStream::connect_addr(&parsed).unwrap();
            assert!(
                listener.accept().is_ok(),
                "the abstract socket was not connected to"
            );
        }

        #[test]
        fn another_host_has_no_abstract_socket() {
            assert!(address(Some("otherhost:20")).is_err());
            assert!(address(Some("tcp/localhost:20")).is_err());
            assert!(address(Some(":20")).is_ok());
            // Xlib's spelling of a local socket, which x11rb reads as a path.
            let (_, number, screen) = address(Some("unix:20.1")).unwrap();
            assert_eq!((number, screen), (20, 1));
        }
    }
}

/// FreeBSD has no abstract sockets: nothing to fall back to.
#[cfg(not(target_os = "linux"))]
mod abstract_socket {
    use x11rb::rust_connection::RustConnection;

    pub fn connect(_display: Option<&str>) -> Result<(RustConnection, usize), String> {
        Err("no abstract sockets on this system".into())
    }
}

impl X11 {
    /// Open the display and a window of `size` points, at least `min` points.
    pub fn open(
        title: &str,
        size: (f64, f64),
        min: (f64, f64),
        deliver: impl Fn(Input) + Send + 'static,
    ) -> Result<Self, String> {
        let (conn, screen_num) = connect()?;
        let screen = &conn.setup().roots[screen_num];
        let visual = screen
            .allowed_depths
            .iter()
            .flat_map(|depth| {
                depth
                    .visuals
                    .iter()
                    .map(move |visual| (depth.depth, visual))
            })
            .find(|(_, visual)| visual.visual_id == screen.root_visual)
            .ok_or("the screen's visual is missing from its depths")?;
        let (depth, visual) = (visual.0, *visual.1);
        if visual.class != VisualClass::TRUE_COLOR && visual.class != VisualClass::DIRECT_COLOR {
            return Err(format!("a {:?} visual is not supported", visual.class));
        }
        let layout = PixelLayout::from_visual_type(visual)
            .map_err(|error| format!("the screen's pixel format: {error}"))?;
        let atoms = Atoms::new(&conn)
            .map_err(|error| format!("atoms: {error}"))?
            .reply()
            .map_err(|error| format!("atoms: {error}"))?;
        let scale = scale_factor(&conn);

        let window = conn.generate_id().map_err(|error| error.to_string())?;
        let (w, h) = (
            (size.0 * scale).round() as u16,
            (size.1 * scale).round() as u16,
        );
        let (root, root_visual) = (screen.root, screen.root_visual);
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            w,
            h,
            0,
            WindowClass::INPUT_OUTPUT,
            root_visual,
            &CreateWindowAux::new()
                // No background for the server to paint, and the contents kept at the top
                // left through a resize: with a background pixel and the default (forget)
                // gravity the server cleared the whole window to that pixel at every
                // `ConfigureNotify` and only then, a frame later, did the new image land —
                // a near-black flash a pixel of a slow drag. Now the old frame stays where
                // it was until the new one covers it, and only the strip the drag added is
                // undefined until then. GTK and Qt do the same.
                .background_pixmap(x11rb::NONE)
                .bit_gravity(Gravity::NORTH_WEST)
                .event_mask(
                    EventMask::EXPOSURE
                        | EventMask::STRUCTURE_NOTIFY
                        | EventMask::KEY_PRESS
                        | EventMask::KEY_RELEASE
                        | EventMask::BUTTON_PRESS
                        | EventMask::BUTTON_RELEASE
                        | EventMask::POINTER_MOTION
                        | EventMask::LEAVE_WINDOW
                        | EventMask::FOCUS_CHANGE,
                ),
        )
        .map_err(|error| error.to_string())?;
        set_properties(&conn, root, window, &atoms)?;
        let gc = conn.generate_id().map_err(|error| error.to_string())?;
        conn.create_gc(gc, window, &CreateGCAux::new().graphics_exposures(0))
            .map_err(|error| error.to_string())?;
        let keymap = Keymap::fetch(&conn)?;
        let shared = Arc::new(Shared {
            conn,
            window,
            root,
            atoms,
            scale: AtomicU64::new(scale.to_bits()),
            min,
            clipboard: Mutex::new(None),
        });
        shared.set_min_size(scale)?;
        let backend = Self {
            shared,
            gc,
            depth,
            layout,
            size: Arc::new(Mutex::new((w, h))),
        };
        backend.set_title_inner(title)?;
        backend
            .shared
            .conn
            .map_window(window)
            .map_err(|error| error.to_string())?;
        backend.flush()?;
        backend.spawn_events(keymap, deliver);
        Ok(backend)
    }

    fn flush(&self) -> Result<(), String> {
        self.shared.conn.flush().map_err(|error| error.to_string())
    }

    fn set_title_inner(&self, title: &str) -> Result<(), String> {
        let shared = &self.shared;
        shared
            .conn
            .change_property8(
                PropMode::REPLACE,
                shared.window,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                title.as_bytes(),
            )
            .map_err(|error| error.to_string())?;
        shared
            .conn
            .change_property8(
                PropMode::REPLACE,
                shared.window,
                shared.atoms._NET_WM_NAME,
                shared.atoms.UTF8_STRING,
                title.as_bytes(),
            )
            .map_err(|error| error.to_string())?;
        self.flush()
    }

    /// Read events on a thread of their own, turning them into `Input`. The keyboard mapping
    /// lives here, as does answering paste requests, so the app thread never waits on the server.
    fn spawn_events(&self, mut keymap: Keymap, deliver: impl Fn(Input) + Send + 'static) {
        let shared = Arc::clone(&self.shared);
        let size = Arc::clone(&self.size);
        let _ = ::std::thread::Builder::new()
            .name("x11_events".to_string())
            .spawn(move || {
                let conn = &shared.conn;
                let mut keys = Presses::new();
                while let Ok(event) = conn.wait_for_event() {
                    match event {
                        Event::Expose(expose) if expose.count == 0 => deliver(Input::Redraw),
                        Event::ConfigureNotify(configure) => {
                            let now = (configure.width, configure.height);
                            let mut known = size
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if now != *known && now.0 > 0 && now.1 > 0 {
                                *known = now;
                                drop(known);
                                let scale = shared.scale();
                                deliver(Input::Resized {
                                    width: f64::from(now.0) / scale,
                                    height: f64::from(now.1) / scale,
                                    scale,
                                });
                            }
                        }
                        Event::KeyRelease(key) => keys.release(key.detail, key.time),
                        Event::KeyPress(key) => {
                            let repeat = keys.press(key.detail, key.time);
                            let state = u16::from(key.state);
                            if let Some(keysym) = keymap.keysym(key.detail, state) {
                                deliver(Input::Key {
                                    keysym,
                                    mods: mods(state),
                                    repeat,
                                });
                            }
                        }
                        Event::ButtonPress(press) => {
                            let button = match press.detail {
                                1 => Button::Left,
                                3 => Button::Right,
                                4 => Button::WheelUp,
                                5 => Button::WheelDown,
                                8 => Button::Back,
                                _ => Button::Other,
                            };
                            let scale = shared.scale();
                            deliver(Input::Button {
                                button,
                                x: f64::from(press.event_x) / scale,
                                y: f64::from(press.event_y) / scale,
                                mods: mods(u16::from(press.state)),
                            });
                        }
                        Event::MotionNotify(motion) => {
                            let scale = shared.scale();
                            deliver(Input::Motion {
                                x: f64::from(motion.event_x) / scale,
                                y: f64::from(motion.event_y) / scale,
                            });
                        }
                        Event::PropertyNotify(property)
                            if property.window == shared.root
                                && property.atom == u32::from(AtomEnum::RESOURCE_MANAGER) =>
                        {
                            shared.rescale(&size, &deliver);
                        }
                        Event::LeaveNotify(_) => deliver(Input::Leave),
                        Event::FocusIn(_) => deliver(Input::Focus(true)),
                        Event::FocusOut(_) => {
                            keys = Presses::new();
                            deliver(Input::Focus(false));
                        }
                        Event::ClientMessage(message) => {
                            if is_close(&shared, &message) {
                                deliver(Input::Close);
                            }
                        }
                        Event::SelectionRequest(request) => selection_request(&shared, &request),
                        Event::SelectionClear(_) => {
                            *shared
                                .clipboard
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                        }
                        Event::MappingNotify(_) => {
                            if let Ok(fresh) = Keymap::fetch(conn) {
                                keymap = fresh;
                            }
                        }
                        Event::Error(error) => eprintln!("duscape-linux: X error: {error:?}"),
                        _ => {}
                    }
                }
                // The server is gone: the window with it.
                deliver(Input::Close);
            });
    }
}

impl Backend for X11 {
    fn size(&self) -> (f64, f64, f64) {
        let (w, h) = *self
            .size
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let scale = self.shared.scale();
        (f64::from(w) / scale, f64::from(h) / scale, scale)
    }

    fn decorated(&self) -> bool {
        // The window manager's job; a bare X server without one leaves the window bare too.
        true
    }

    /// Put the whole canvas on the window.
    fn present(&mut self, canvas: &Canvas) -> Result<(), String> {
        let (width, height) = (canvas.width as u16, canvas.height as u16);
        if width == 0 || height == 0 {
            return Ok(());
        }
        let own = canvas_layout();
        let pixels: Vec<u32> = if own == self.layout {
            canvas.pixels.clone()
        } else {
            // An unusual visual (10-bit, or an odd channel order): each pixel re-encoded.
            canvas
                .pixels
                .iter()
                .map(|&pixel| self.layout.encode(own.decode(pixel)))
                .collect()
        };
        let mut bytes = Vec::with_capacity(pixels.len() * 4);
        for pixel in pixels {
            bytes.extend_from_slice(&pixel.to_le_bytes());
        }
        let image = Image::new(
            width,
            height,
            ScanlinePad::Pad32,
            self.depth,
            BitsPerPixel::B32,
            ImageOrder::LsbFirst,
            Cow::Owned(bytes),
        )
        .map_err(|error| error.to_string())?;
        image
            .put(&self.shared.conn, self.shared.window, self.gc, 0, 0)
            .map_err(|error| error.to_string())?;
        self.flush()
    }

    fn set_title(&mut self, title: &str) -> Result<(), String> {
        self.set_title_inner(title)
    }

    /// Take the clipboard with `text`, answering paste requests from the event thread. Whether
    /// the server made this window the owner.
    fn copy(&mut self, text: &str) -> bool {
        let shared = &self.shared;
        *shared
            .clipboard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(text.as_bytes().to_vec());
        let owned = shared
            .conn
            .set_selection_owner(shared.window, shared.atoms.CLIPBOARD, x11rb::CURRENT_TIME)
            .is_ok()
            && shared
                .conn
                .get_selection_owner(shared.atoms.CLIPBOARD)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .is_some_and(|reply| reply.owner == shared.window);
        if !owned {
            *shared
                .clipboard
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
        owned
    }
}

/// Whether a client message is the window manager closing the window.
fn is_close(shared: &Shared, event: &ClientMessageEvent) -> bool {
    event.type_ == shared.atoms.WM_PROTOCOLS
        && event.data.as_data32()[0] == shared.atoms.WM_DELETE_WINDOW
}

/// Another client wants the clipboard's contents.
fn selection_request(shared: &Shared, request: &SelectionRequestEvent) {
    let conn = &shared.conn;
    let property = if request.property == x11rb::NONE {
        request.target
    } else {
        request.property
    };
    let text = shared
        .clipboard
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or_default();
    let utf8 = shared.atoms.UTF8_STRING;
    let string = u32::from(AtomEnum::STRING);
    let given = if request.target == shared.atoms.TARGETS {
        conn.change_property32(
            PropMode::REPLACE,
            request.requestor,
            property,
            AtomEnum::ATOM,
            &[shared.atoms.TARGETS, utf8, string],
        )
        .is_ok()
    } else if request.target == utf8 || request.target == string {
        conn.change_property8(
            PropMode::REPLACE,
            request.requestor,
            property,
            request.target,
            &text,
        )
        .is_ok()
    } else {
        false
    };
    let notify = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: request.time,
        requestor: request.requestor,
        selection: request.selection,
        target: request.target,
        property: if given { property } else { x11rb::NONE },
    };
    let _ = conn.send_event(false, request.requestor, EventMask::NO_EVENT, notify);
    let _ = conn.flush();
}

/// Pixels per point: `DUSCAPE_SCALE`, else `GDK_SCALE`, else `Xft.dpi` over 96, to a quarter.
///
/// One value for the whole server, as GTK and Qt take it on X11: X11 has no scale per
/// output, and a monitor's own DPI from its RandR size in millimetres is not to be trusted (a
/// television's, a projector's, a virtual display's). What moving the window to a display of
/// another DPI changes is what the desktop writes to `Xft.dpi`, which the event thread follows.
fn scale_factor(conn: &RustConnection) -> f64 {
    let from_env = |name: &str| {
        ::std::env::var(name)
            .ok()
            .and_then(|value| value.trim().parse::<f64>().ok())
    };
    let scale = from_env("DUSCAPE_SCALE")
        .or_else(|| from_env("GDK_SCALE"))
        .or_else(|| {
            x11rb::resource_manager::new_from_default(conn)
                .ok()
                .and_then(|db| db.get_value::<f64>("Xft.dpi", "Xft.Dpi").ok().flatten())
                .map(|dpi| dpi / 96.0)
        })
        .unwrap_or(1.0);
    to_quarter(scale)
}

/// A scale rounded to a quarter and kept between 1 and 4: the layout's cells stay whole
/// pixels at the sizes a desktop offers (1.25, 1.5, 2), and no DPI, however odd, shrinks the
/// window or makes a tile of hundreds of pixels.
fn to_quarter(scale: f64) -> f64 {
    if !scale.is_finite() {
        return 1.0;
    }
    ((scale * 4.0).round() / 4.0).clamp(1.0, 4.0)
}

/// Core X11 repeats a key by sending a release and press with the same
/// timestamp. With detectable repeat, the server omits that release.
struct Presses {
    down: [bool; 256],
    released: Option<(u8, u32)>,
}

impl Presses {
    fn new() -> Self {
        Self {
            down: [false; 256],
            released: None,
        }
    }

    fn release(&mut self, code: u8, time: u32) {
        self.down[usize::from(code)] = false;
        self.released = Some((code, time));
    }

    fn press(&mut self, code: u8, time: u32) -> bool {
        let held = std::mem::replace(&mut self.down[usize::from(code)], true);
        self.released.take() == Some((code, time)) || held
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::keys;

    #[test]
    fn repeated_keys_need_a_real_release_and_press() {
        let mut keys = Presses::new();
        for code in [36, 104, 29] {
            // Return, keypad Enter and Y
            assert!(!keys.press(code, 100));
            keys.release(code, 350);
            assert!(keys.press(code, 350));
            assert!(keys.press(code, 375));
            keys.release(code, 400);
            assert!(!keys.press(code, 401));
        }
    }

    #[test]
    fn a_scale_is_a_quarter_between_one_and_four() {
        assert_eq!(to_quarter(96.0 / 96.0), 1.0);
        assert_eq!(to_quarter(120.0 / 96.0), 1.25);
        assert_eq!(to_quarter(144.0 / 96.0), 1.5);
        assert_eq!(to_quarter(163.0 / 96.0), 1.75);
        assert_eq!(to_quarter(192.0 / 96.0), 2.0);
        assert_eq!(to_quarter(0.5), 1.0);
        assert_eq!(to_quarter(9.0), 4.0);
        assert_eq!(to_quarter(f64::NAN), 1.0);
    }

    #[test]
    fn the_core_mapping_is_read_by_column() {
        // Two keycodes from 8: `a`/`A` given as one keysym, `1`/`!` as two, and Left as one.
        let map = Keymap {
            min_keycode: 8,
            per_keycode: 2,
            keysyms: vec![
                u32::from('a'),
                0,
                u32::from('1'),
                u32::from('!'),
                keys::LEFT,
                0,
            ],
        };
        assert_eq!(map.keysym(8, 0), Some(u32::from('a')));
        assert_eq!(map.keysym(8, SHIFT), Some(u32::from('A')));
        assert_eq!(map.keysym(9, SHIFT), Some(u32::from('!')));
        assert_eq!(map.keysym(10, SHIFT | LOCK), Some(keys::LEFT));
        assert_eq!(map.keysym(9, NUM_LOCK), Some(u32::from('1')));
        assert_eq!(map.keysym(7, 0), None);
        assert_eq!(map.keysym(11, 0), None);
    }
}
