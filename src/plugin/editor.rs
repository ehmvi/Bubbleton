//! X11 top-level windows that plugin editors are embedded in (through XWayland on Wayland).
//! Specs: `linux-platform` section 4, `plugins-vst2-scan` section 2.8,
//! `plugins-vst3` section 2.10. Every function here is called on the plugin thread;
//! the X11 connection is polled by `host_thread`.
//!
//! The connection (pure-Rust x11rb, from `$DISPLAY`) is opened on the first `create`. The
//! plugin opens its own connection and reparents its window into ours; we only keep our
//! window alive and never select SubstructureRedirect on it.
use super::host_thread;
use std::cell::RefCell;
use std::collections::HashMap;
use std::os::fd::{AsRawFd, RawFd};
use std::panic::{AssertUnwindSafe, catch_unwind};
use x11rb::connection::Connection;
use x11rb::properties::WmSizeHints;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
    StackMode, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// Receives the window events of one editor window, on the plugin thread.
pub trait Client {
    /// The user closed the window (WM_DELETE_WINDOW). The client closes the plugin's editor
    /// and then calls [`destroy`].
    fn on_close(&mut self);
    /// The window's size changed (ConfigureNotify with a new size), in pixels.
    fn on_resize(&mut self, _w: u32, _h: u32) {}
}

/// Identifies an editor window.
pub type WinId = u64;

const NO_DISPLAY: &str = "No X11 display for plugin editors";
/// X sizes are 16-bit; coordinates are signed 16-bit.
const MAX_SIZE: u32 = 32767;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        UTF8_STRING,
        _NET_WM_NAME,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_ACTIVE_WINDOW,
    }
}

/// Atoms a window manager normally creates (ICCCM, EWMH, XEMBED, drag and drop, clipboard).
const WM_ATOMS: &[&str] = &[
    "WM_STATE",
    "WM_CHANGE_STATE",
    "WM_TAKE_FOCUS",
    "WM_PROTOCOLS",
    "WM_DELETE_WINDOW",
    "_NET_WM_PING",
    "_NET_SUPPORTED",
    "_NET_WM_STATE",
    "_NET_WM_STATE_HIDDEN",
    "_NET_WM_STATE_FULLSCREEN",
    "_NET_WM_STATE_MAXIMIZED_HORZ",
    "_NET_WM_STATE_MAXIMIZED_VERT",
    "_NET_WM_STATE_ABOVE",
    "_NET_WM_STATE_SKIP_TASKBAR",
    "_NET_WM_STATE_FOCUSED",
    "_NET_WM_WINDOW_TYPE",
    "_NET_WM_WINDOW_TYPE_NORMAL",
    "_NET_WM_WINDOW_TYPE_DIALOG",
    "_NET_WM_WINDOW_TYPE_TOOLTIP",
    "_NET_WM_WINDOW_TYPE_COMBO",
    "_NET_WM_WINDOW_TYPE_DND",
    "_NET_WM_WINDOW_TYPE_MENU",
    "_NET_WM_WINDOW_TYPE_POPUP_MENU",
    "_NET_WM_WINDOW_TYPE_DROPDOWN_MENU",
    "_NET_WM_WINDOW_TYPE_UTILITY",
    "_NET_WM_NAME",
    "_NET_WM_ICON",
    "_NET_WM_PID",
    "_NET_WM_USER_TIME",
    "_NET_ACTIVE_WINDOW",
    "_NET_FRAME_EXTENTS",
    "_NET_REQUEST_FRAME_EXTENTS",
    "_NET_WM_ALLOWED_ACTIONS",
    "_NET_WM_ACTION_RESIZE",
    "_NET_WM_ACTION_MINIMIZE",
    "_NET_WM_ACTION_CLOSE",
    "_NET_WM_ACTION_MOVE",
    "_MOTIF_WM_HINTS",
    "_XEMBED",
    "_XEMBED_INFO",
    "UTF8_STRING",
    "XdndAware",
    "CLIPBOARD",
    "TARGETS",
];

struct Win {
    xid: u32,
    /// Last known client size: set by our own `resize` and by ConfigureNotify.
    size: (u32, u32),
    resizable: bool,
    /// Set by `hide_all` when it unmapped this window: the client position on the root window
    /// then, so `show_all` can put it back there.
    hidden: Option<(i16, i16)>,
    /// `None` while one of its callbacks runs.
    client: Option<Box<dyn Client>>,
}

struct X {
    conn: RustConnection,
    root: u32,
    black: u32,
    atoms: Atoms,
    wins: HashMap<WinId, Win>,
    last_id: WinId,
}

thread_local! {
    static X11: RefCell<Option<X>> = const { RefCell::new(None) };
}

fn open() -> Result<X, String> {
    if std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
        return Err(NO_DISPLAY.into());
    }
    let (conn, screen) = RustConnection::connect(None).map_err(|_| NO_DISPLAY.to_string())?;
    let (root, black) = {
        let s = conn.setup().roots.get(screen).ok_or_else(|| NO_DISPLAY.to_string())?;
        (s.root, s.black_pixel)
    };
    let atoms = Atoms::new(&conn)
        .ok()
        .and_then(|c| c.reply().ok())
        .ok_or_else(|| NO_DISPLAY.to_string())?;
    // Some plugin toolkits look these up "only if it exists" and then use the answer
    // unchecked; without a window manager nobody has created them, and the toolkit's own
    // X error handler ends the whole process. Creating them is harmless.
    let cookies: Vec<_> = WM_ATOMS
        .iter()
        .filter_map(|n| conn.intern_atom(false, n.as_bytes()).ok())
        .collect();
    for c in cookies {
        let _ = c.reply();
    }
    Ok(X {
        conn,
        root,
        black,
        atoms,
        wins: HashMap::new(),
        last_id: 0,
    })
}

/// Runs `f` on the open connection. A broken connection is closed and its windows' clients
/// get `on_close` (the plugins' editors cannot live on without it).
fn with_x<R>(f: impl FnOnce(&mut X) -> Result<R, x11rb::errors::ConnectionError>) -> Option<R> {
    let (r, broken) = X11.with(|x| {
        let mut slot = x.borrow_mut();
        let xs = slot.as_mut()?;
        match f(xs) {
            Ok(r) => Some((Some(r), None)),
            Err(e) => {
                eprintln!("bubbleton: X11 connection for plugin editors lost: {e}");
                let xs = slot.take()?;
                Some((None, Some(xs.wins)))
            }
        }
    })?;
    if let Some(wins) = broken {
        for (_, w) in wins {
            if let Some(mut c) = w.client {
                let _ = catch_unwind(AssertUnwindSafe(|| c.on_close()));
            }
        }
    }
    r
}

/// The fd of the X11 connection, if it is open (polled by `host_thread`).
pub(super) fn poll_fd() -> Option<RawFd> {
    X11.with(|x| x.borrow().as_ref().map(|x| x.conn.stream().as_raw_fd()))
}

/// Dispatches every X event that is waiting. Called by `host_thread` before each poll and
/// when the connection's fd is readable.
pub(super) fn pump() {
    while let Some(ev) = with_x(|x| x.conn.poll_for_event()).flatten() {
        dispatch(ev);
    }
    let _ = with_x(|x| x.conn.flush());
}

fn find(x: &X, xid: u32) -> Option<WinId> {
    x.wins.iter().find(|(_, w)| w.xid == xid).map(|(id, _)| *id)
}

fn dispatch(ev: Event) {
    match ev {
        Event::ClientMessage(e) => {
            let id = X11.with(|x| {
                let x = x.borrow();
                let x = x.as_ref()?;
                let is_delete = e.format == 32
                    && e.type_ == x.atoms.WM_PROTOCOLS
                    && e.data.as_data32()[0] == x.atoms.WM_DELETE_WINDOW;
                if is_delete { find(x, e.window) } else { None }
            });
            if let Some(id) = id {
                run_client(id, |c| c.on_close());
            }
        }
        Event::ConfigureNotify(e) => {
            let changed = X11.with(|x| {
                let mut x = x.borrow_mut();
                let x = x.as_mut()?;
                let id = find(x, e.window)?;
                let w = x.wins.get_mut(&id)?;
                let size = (u32::from(e.width), u32::from(e.height));
                if size == w.size {
                    return None;
                }
                w.size = size;
                Some((id, size))
            });
            if let Some((id, (w, h))) = changed {
                run_client(id, |c| c.on_resize(w, h));
            }
        }
        Event::DestroyNotify(e) => {
            // Our own `destroy` removes the window first; one still listed was destroyed by
            // someone else, which counts as a close.
            let gone = X11.with(|x| {
                let mut x = x.borrow_mut();
                let x = x.as_mut()?;
                let id = find(x, e.window)?;
                x.wins.remove(&id)
            });
            if let Some(mut c) = gone.and_then(|w| w.client) {
                let _ = catch_unwind(AssertUnwindSafe(|| c.on_close()));
            }
        }
        // X errors of requests on windows that are gone (e.g. a raise racing a destroy).
        _ => {}
    }
}

/// Calls `f` on the client of `id` with no borrow held, so the client may call back into
/// this module (including `destroy` on its own window).
fn run_client(id: WinId, f: impl FnOnce(&mut dyn Client)) {
    let taken = X11.with(|x| x.borrow_mut().as_mut()?.wins.get_mut(&id)?.client.take());
    let Some(mut c) = taken else { return };
    if let Err(p) = catch_unwind(AssertUnwindSafe(|| f(&mut *c))) {
        let msg = p
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| p.downcast_ref::<String>().cloned());
        eprintln!(
            "bubbleton: editor window callback panicked: {}",
            msg.unwrap_or_default()
        );
    }
    let leftover = X11.with(|x| {
        let mut x = x.borrow_mut();
        match x.as_mut().and_then(|x| x.wins.get_mut(&id)) {
            Some(w) => {
                w.client = Some(c);
                None
            }
            None => Some(c),
        }
    });
    drop(leftover);
}

fn hints(resizable: bool, w: u32, h: u32) -> WmSizeHints {
    let mut hints = WmSizeHints::new();
    if !resizable {
        hints.min_size = Some((w as i32, h as i32));
        hints.max_size = Some((w as i32, h as i32));
    }
    hints
}

/// WM_NAME is a STRING property (Latin-1); characters outside it become '?'.
fn latin1(s: &str) -> Vec<u8> {
    s.chars().map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?')).collect()
}

/// Opens the X connection ahead of the first editor, so that the window-manager atoms exist
/// before any plugin library is loaded. Does nothing without a display. Plugin thread only.
pub(super) fn warm_up() {
    if X11.with(|x| x.borrow().is_none())
        && let Ok(xs) = open()
    {
        X11.with(|x| *x.borrow_mut() = Some(xs));
    }
}

/// Creates a hidden top-level window: title `title` (WM_NAME and _NET_WM_NAME), WM_CLASS
/// "bubbleton", WM_DELETE_WINDOW protocol, client size `w` x `h` (each at least 50). When
/// `resizable` is false the size hints fix the size. Fails when no X server is reachable
/// ("No X11 display for plugin editors").
pub fn create(title: &str, w: u32, h: u32, resizable: bool, client: Box<dyn Client>) -> Result<WinId, String> {
    if !host_thread::is_plugin_thread() {
        return Err("editor::create must be called on the plugin thread".into());
    }
    let need_open = X11.with(|x| x.borrow().is_none());
    if need_open {
        let xs = open()?;
        X11.with(|x| *x.borrow_mut() = Some(xs));
    }
    let (w, h) = (w.clamp(50, MAX_SIZE), h.clamp(50, MAX_SIZE));
    let title = title.to_string();
    let mut client = Some(client);
    let made = with_x(|x| {
        let xid = x
            .conn
            .generate_id()
            .map_err(|_| x11rb::errors::ConnectionError::UnknownError)?;
        let aux = CreateWindowAux::new()
            .background_pixel(x.black)
            .event_mask(EventMask::STRUCTURE_NOTIFY);
        let c = &x.conn;
        let a = &x.atoms;
        c.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            xid,
            x.root,
            0,
            0,
            w as u16,
            h as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &aux,
        )?;
        c.change_property8(
            PropMode::REPLACE,
            xid,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            &latin1(&title),
        )?;
        c.change_property8(PropMode::REPLACE, xid, a._NET_WM_NAME, a.UTF8_STRING, title.as_bytes())?;
        c.change_property8(
            PropMode::REPLACE,
            xid,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"bubbleton\0bubbleton\0",
        )?;
        c.change_property32(
            PropMode::REPLACE,
            xid,
            a.WM_PROTOCOLS,
            AtomEnum::ATOM,
            &[a.WM_DELETE_WINDOW],
        )?;
        // Choice: a dialog type, so tiling window managers float it like the original's
        // owned window (WM_TRANSIENT_FOR cannot name a Wayland window).
        c.change_property32(
            PropMode::REPLACE,
            xid,
            a._NET_WM_WINDOW_TYPE,
            AtomEnum::ATOM,
            &[a._NET_WM_WINDOW_TYPE_DIALOG],
        )?;
        hints(resizable, w, h).set_normal_hints(c, xid)?;
        c.flush()?;
        x.last_id += 1;
        let id = x.last_id;
        x.wins.insert(
            id,
            Win {
                xid,
                size: (w, h),
                resizable,
                hidden: None,
                client: client.take(),
            },
        );
        Ok(id)
    });
    made.ok_or_else(|| NO_DISPLAY.to_string())
}

/// Runs `f` on the plugin thread (forwarding the call when made elsewhere).
fn on_plugin_thread<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    if host_thread::is_plugin_thread() {
        f()
    } else {
        host_thread::call(f)
    }
}

/// The X11 window id to give to the plugin as its parent (0 for an unknown window).
pub fn xid(win: WinId) -> u32 {
    on_plugin_thread(move || X11.with(|x| x.borrow().as_ref().and_then(|x| x.wins.get(&win)).map_or(0, |w| w.xid)))
}

/// VST parent handle, encoded as an X11 window ID.
pub fn parent(win: WinId) -> *mut std::ffi::c_void {
    xid(win) as usize as *mut std::ffi::c_void
}

/// Sets the client size (and the fixed-size hints of a non-resizable window). Does not call
/// `Client::on_resize` for this change.
pub fn resize(win: WinId, w: u32, h: u32) {
    on_plugin_thread(move || {
        let (w, h) = (w.clamp(1, MAX_SIZE), h.clamp(1, MAX_SIZE));
        with_x(|x| {
            let Some(win) = x.wins.get_mut(&win) else { return Ok(()) };
            win.size = (w, h);
            // Hints first, so a window manager accepts the new fixed size.
            if !win.resizable {
                hints(false, w, h).set_normal_hints(&x.conn, win.xid)?;
            }
            x.conn
                .configure_window(win.xid, &ConfigureWindowAux::new().width(w).height(h))?;
            x.conn.flush()
        });
    })
}

/// Maps the window.
pub fn show(win: WinId) {
    on_plugin_thread(move || {
        with_x(|x| {
            let Some(win) = x.wins.get_mut(&win) else { return Ok(()) };
            win.hidden = None;
            x.conn.map_window(win.xid)?;
            x.conn.flush()
        });
    })
}

/// Raises the window and asks for focus (re-open of an editor that is already open).
pub fn raise(win: WinId) {
    on_plugin_thread(move || {
        with_x(|x| {
            let Some(win) = x.wins.get_mut(&win) else { return Ok(()) };
            win.hidden = None;
            let c = &x.conn;
            // Mapping again also de-iconifies a minimised window.
            c.map_window(win.xid)?;
            c.configure_window(win.xid, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))?;
            // EWMH activation request; source 1 = normal application, time 0 = CurrentTime.
            let ev = ClientMessageEvent::new(32, win.xid, x.atoms._NET_ACTIVE_WINDOW, [1u32, 0, 0, 0, 0]);
            c.send_event(
                false,
                x.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                ev,
            )?;
            c.flush()
        });
    })
}

/// Hides every editor window that is mapped now, as the original's owned editor windows hide
/// with the main window when it goes to the tray. Only the windows are unmapped: the plugins
/// are not told (their editors stay open and their timers keep running). Any thread; queued
/// for the plugin thread without waiting, so a busy plugin cannot block the caller. Does
/// nothing before the plugin thread or the X connection exists.
pub fn hide_all() {
    super::isolated::show_editors(false);
    if host_thread::started() {
        host_thread::post(|| {
            with_x(hide_all_here);
        });
    }
}

/// Maps again exactly the windows the last [`hide_all`] unmapped, at the position they had:
/// not the ones closed since (they are gone), nor ones opened since (their own `show` mapped
/// them). Any thread, like [`hide_all`].
pub fn show_all() {
    super::isolated::show_editors(true);
    if host_thread::started() {
        host_thread::post(|| {
            with_x(show_all_here);
        });
    }
}

/// `Ok(None)` when the server answered with an error (the window is gone).
fn reply_or_none<R>(r: Result<R, x11rb::errors::ReplyError>) -> Result<Option<R>, x11rb::errors::ConnectionError> {
    match r {
        Ok(r) => Ok(Some(r)),
        Err(x11rb::errors::ReplyError::ConnectionError(e)) => Err(e),
        Err(x11rb::errors::ReplyError::X11Error(_)) => Ok(None),
    }
}

fn hide_all_here(x: &mut X) -> Result<(), x11rb::errors::ConnectionError> {
    use x11rb::protocol::xproto::{MapState, UNMAP_NOTIFY_EVENT, UnmapNotifyEvent};
    let c = &x.conn;
    for w in x.wins.values_mut() {
        if w.hidden.is_some() {
            continue;
        }
        // Not mapped: never shown, or minimised by the window manager; left as it is.
        let Some(attrs) = reply_or_none(c.get_window_attributes(w.xid)?.reply())? else {
            continue;
        };
        if attrs.map_state == MapState::UNMAPPED {
            continue;
        }
        let pos = reply_or_none(c.translate_coordinates(w.xid, x.root, 0, 0)?.reply())?
            .map_or((0, 0), |t| (t.dst_x, t.dst_y));
        c.unmap_window(w.xid)?;
        // ICCCM 4.1.4: withdrawing also sends a synthetic UnmapNotify to the root, so a
        // reparenting window manager lets go of the window.
        let ev = UnmapNotifyEvent {
            response_type: UNMAP_NOTIFY_EVENT,
            sequence: 0,
            event: x.root,
            window: w.xid,
            from_configure: false,
        };
        c.send_event(
            false,
            x.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            ev,
        )?;
        w.hidden = Some(pos);
    }
    c.flush()
}

fn show_all_here(x: &mut X) -> Result<(), x11rb::errors::ConnectionError> {
    use x11rb::properties::WmSizeHintsSpecification;
    use x11rb::protocol::xproto::Gravity;
    let c = &x.conn;
    for w in x.wins.values_mut() {
        let Some((px, py)) = w.hidden.take() else { continue };
        // A user-specified position with static gravity: the window manager puts the client
        // area (not its frame) back where it was.
        let mut h = hints(w.resizable, w.size.0, w.size.1);
        h.position = Some((WmSizeHintsSpecification::UserSpecified, px.into(), py.into()));
        h.win_gravity = Some(Gravity::STATIC);
        h.set_normal_hints(c, w.xid)?;
        c.configure_window(w.xid, &ConfigureWindowAux::new().x(i32::from(px)).y(i32::from(py)))?;
        c.map_window(w.xid)?;
    }
    c.flush()
}

/// Destroys the window and drops its client. Safe to call from inside a `Client` callback.
pub fn destroy(win: WinId) {
    on_plugin_thread(move || {
        let gone = with_x(|x| {
            let Some(w) = x.wins.remove(&win) else { return Ok(None) };
            x.conn.destroy_window(w.xid)?;
            x.conn.flush()?;
            Ok(Some(w))
        });
        // The client is dropped with no borrow held: its destructor may call back here.
        drop(gone);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};
    use x11rb::protocol::xproto::{GetPropertyReply, MapState, Window};

    #[test]
    fn latin1_titles() {
        assert_eq!(latin1("Bubbleton é"), b"Bubbleton \xe9".to_vec());
        assert_eq!(latin1("a→b"), b"a?b".to_vec());
    }

    #[test]
    fn size_hints_fix_the_size_when_not_resizable() {
        let h = hints(false, 300, 200);
        assert_eq!((h.min_size, h.max_size), (Some((300, 200)), Some((300, 200))));
        let h = hints(true, 300, 200);
        assert_eq!((h.min_size, h.max_size), (None, None));
    }

    #[test]
    fn no_display_error() {
        // Only meaningful when the test runs without a display.
        if std::env::var_os("DISPLAY").is_some() {
            return;
        }
        struct C;
        impl Client for C {
            fn on_close(&mut self) {}
        }
        let r = host_thread::call(|| create("x", 100, 100, false, Box::new(C)));
        assert_eq!(r, Err(NO_DISPLAY.to_string()));
    }

    /// Without an X connection, hiding and showing all editors does nothing, before and after
    /// the plugin thread exists.
    #[test]
    fn hide_and_show_all_without_x() {
        if std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) {
            return;
        }
        hide_all();
        show_all();
        host_thread::call(|| ());
        hide_all();
        hide_all();
        show_all();
        show_all();
        assert!(host_thread::call(|| X11.with(|x| x.borrow().is_none())));
    }

    #[derive(Default)]
    struct Log {
        events: parking_lot::Mutex<Vec<String>>,
        win: AtomicU64,
    }

    struct TestClient(Arc<Log>);
    impl Client for TestClient {
        fn on_close(&mut self) {
            self.0.events.lock().push("close".into());
            destroy(self.0.win.load(Ordering::SeqCst));
        }
        fn on_resize(&mut self, w: u32, h: u32) {
            self.0.events.lock().push(format!("resize {w}x{h}"));
        }
    }

    fn wait_until(mut f: impl FnMut() -> bool) -> bool {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(3) {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn prop(c: &RustConnection, w: Window, p: u32) -> GetPropertyReply {
        c.get_property(false, w, p, AtomEnum::ANY, 0, 1024)
            .unwrap()
            .reply()
            .unwrap()
    }

    fn atom(c: &RustConnection, name: &str) -> u32 {
        c.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom
    }

    fn mapped(c: &RustConnection, w: Window) -> bool {
        c.get_window_attributes(w)
            .ok()
            .and_then(|r| r.reply().ok())
            .is_some_and(|a| a.map_state == MapState::VIEWABLE)
    }

    fn size(c: &RustConnection, w: Window) -> (u16, u16) {
        // (0, 0) while the window does not exist yet: requests from two connections are not
        // ordered, so the server may not have read our `create` yet.
        c.get_geometry(w)
            .ok()
            .and_then(|r| r.reply().ok())
            .map_or((0, 0), |g| (g.width, g.height))
    }

    /// Needs an X server on `$DISPLAY` (run under a private Xvfb).
    #[test]
    #[ignore]
    fn x11_window_lifecycle() {
        let (c, screen) = RustConnection::connect(None).expect("needs DISPLAY (Xvfb)");
        let root = c.setup().roots[screen].root;
        let log = Arc::new(Log::default());
        let l2 = log.clone();
        let win = host_thread::call(move || {
            let win = create("Bubbleton - Tést", 320, 240, false, Box::new(TestClient(l2.clone()))).unwrap();
            l2.win.store(win, Ordering::SeqCst);
            show(win);
            win
        });
        let x = xid(win);
        assert_ne!(x, 0);
        assert!(wait_until(|| mapped(&c, x)), "window not mapped");
        assert_eq!(size(&c, x), (320, 240));
        assert!(c.query_tree(root).unwrap().reply().unwrap().children.contains(&x));
        assert_eq!(
            prop(&c, x, AtomEnum::WM_NAME.into()).value,
            b"Bubbleton - T\xe9st".to_vec()
        );
        assert_eq!(
            prop(&c, x, atom(&c, "_NET_WM_NAME")).value,
            "Bubbleton - Tést".as_bytes()
        );
        assert_eq!(
            prop(&c, x, AtomEnum::WM_CLASS.into()).value,
            b"bubbleton\0bubbleton\0".to_vec()
        );
        let protocols = prop(&c, x, atom(&c, "WM_PROTOCOLS"));
        assert_eq!(
            protocols.value32().unwrap().collect::<Vec<_>>(),
            vec![atom(&c, "WM_DELETE_WINDOW")]
        );
        let hints = WmSizeHints::get_normal_hints(&c, x).unwrap().reply().unwrap().unwrap();
        assert_eq!((hints.min_size, hints.max_size), (Some((320, 240)), Some((320, 240))));

        // Our own resize: applied, no on_resize.
        resize(win, 400, 300);
        assert!(wait_until(|| size(&c, x) == (400, 300)));
        let hints = WmSizeHints::get_normal_hints(&c, x).unwrap().reply().unwrap().unwrap();
        assert_eq!(hints.max_size, Some((400, 300)));
        std::thread::sleep(Duration::from_millis(100));
        assert!(log.events.lock().is_empty(), "{:?}", log.events.lock());

        // Resized by someone else: on_resize with the new size.
        c.configure_window(x, &ConfigureWindowAux::new().width(500).height(350))
            .unwrap();
        c.flush().unwrap();
        assert!(
            wait_until(|| log.events.lock().contains(&"resize 500x350".to_string())),
            "{:?}",
            log.events.lock()
        );

        // raise must not break anything.
        raise(win);

        // WM_DELETE_WINDOW: on_close, which destroys the window.
        let ev = ClientMessageEvent::new(
            32,
            x,
            atom(&c, "WM_PROTOCOLS"),
            [atom(&c, "WM_DELETE_WINDOW"), 0, 0, 0, 0],
        );
        c.send_event(false, x, EventMask::NO_EVENT, ev).unwrap();
        c.flush().unwrap();
        assert!(wait_until(|| log.events.lock().contains(&"close".to_string())));
        assert!(wait_until(|| !c
            .query_tree(root)
            .unwrap()
            .reply()
            .unwrap()
            .children
            .contains(&x)));
        assert_eq!(xid(win), 0);
        assert_eq!(
            log.events.lock().clone(),
            vec!["resize 500x350".to_string(), "close".to_string()]
        );
    }

    /// Needs an X server on `$DISPLAY` (run under a private Xvfb).
    #[test]
    #[ignore]
    fn x11_destroy_and_resizable() {
        let (c, screen) = RustConnection::connect(None).expect("needs DISPLAY (Xvfb)");
        let root = c.setup().roots[screen].root;
        let log = Arc::new(Log::default());
        let l2 = log.clone();
        let win = host_thread::call(move || create("small", 10, 20, true, Box::new(TestClient(l2))).unwrap());
        let x = xid(win);
        assert!(wait_until(|| size(&c, x) == (50, 50)), "{:?}", size(&c, x));
        assert!(!mapped(&c, x));
        let normal_hints = || WmSizeHints::get_normal_hints(&c, x).ok()?.reply().ok()?;
        assert!(wait_until(|| normal_hints().is_some()));
        assert_eq!(normal_hints().and_then(|h| h.max_size), None);
        destroy(win);
        assert!(wait_until(|| !c
            .query_tree(root)
            .unwrap()
            .reply()
            .unwrap()
            .children
            .contains(&x)));
        destroy(win);
        assert_eq!(xid(win), 0);
    }
}
