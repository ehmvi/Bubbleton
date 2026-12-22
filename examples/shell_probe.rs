//! Probe of the show/hide loop of `bubbleton::shell` with a dummy application (no `ui::App`).
//!
//! macOS: minimise to the Dock, show the same window and quit. No audio or session is opened.
//! Linux timeline, driven from a controller thread through the real flags:
//! show -> 2 s -> hide (HIDE flag, as the menu does) -> 2 s hidden -> show -> 2 s ->
//! window close button (WM_DELETE_WINDOW sent over X11) -> 2 s hidden -> show -> 2 s -> quit.
//! Each step checks over X11 that a viewable window titled "Bubbleton" exists (or not).
//! Run it under a private X server only (`DISPLAY=:NN`, `WAYLAND_DISPLAY` unset).
//! `shell_probe --close` only sends the close button (WM_DELETE_WINDOW) to the "Bubbleton" windows.
use bubbleton::shell::{self, Hosted, LoopCfg};
use eframe::egui;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
#[cfg(target_os = "linux")]
use x11rb::connection::Connection;
#[cfg(target_os = "linux")]
use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt, EventMask, MapState, Window};

static FRAMES: AtomicUsize = AtomicUsize::new(0);
static TICKS: AtomicUsize = AtomicUsize::new(0);
static ATTACHES: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "macos")]
static SHUTDOWNS: AtomicUsize = AtomicUsize::new(0);
static FAILED: AtomicBool = AtomicBool::new(false);

struct Dummy {
    frames_this_window: usize,
}

impl Hosted for Dummy {
    fn attach(&mut self, _ctx: &egui::Context) {
        let n = ATTACHES.fetch_add(1, Ordering::SeqCst) + 1;
        self.frames_this_window = 0;
        println!("[app] window #{n} created (attach)");
    }
    fn frame(&mut self, ui: &mut egui::Ui) {
        self.tick();
        self.frames_this_window += 1;
        FRAMES.fetch_add(1, Ordering::SeqCst);
        egui::CentralPanel::default().show(ui, |ui| {
            ui.label(format!("shell probe: frame {}", self.frames_this_window));
        });
    }
    fn tick(&mut self) {
        TICKS.fetch_add(1, Ordering::SeqCst);
    }
    #[cfg(target_os = "macos")]
    fn shutdown(&mut self) {
        SHUTDOWNS.fetch_add(1, Ordering::SeqCst);
    }
}

#[cfg(target_os = "linux")]
struct X {
    conn: x11rb::rust_connection::RustConnection,
    root: Window,
}

#[cfg(target_os = "linux")]
impl X {
    fn connect() -> X {
        let (conn, screen) = x11rb::connect(None).expect("connect to $DISPLAY");
        let root = conn.setup().roots[screen].root;
        X { conn, root }
    }

    fn title(&self, w: Window) -> String {
        let net = self
            .conn
            .intern_atom(false, b"_NET_WM_NAME")
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.atom);
        for prop in [net, Some(AtomEnum::WM_NAME.into())].into_iter().flatten() {
            if let Ok(Ok(r)) = self
                .conn
                .get_property(false, w, prop, AtomEnum::ANY, 0, 256)
                .map(|c| c.reply())
                && !r.value.is_empty()
            {
                return String::from_utf8_lossy(&r.value).into_owned();
            }
        }
        String::new()
    }

    /// Viewable windows titled "Bubbleton", searched through the whole tree.
    fn bubbleton_windows(&self) -> Vec<Window> {
        let mut found = Vec::new();
        let mut stack = vec![self.root];
        while let Some(w) = stack.pop() {
            if let Ok(Ok(t)) = self.conn.query_tree(w).map(|c| c.reply()) {
                stack.extend(t.children);
            }
            if w == self.root {
                continue;
            }
            let viewable = self
                .conn
                .get_window_attributes(w)
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|a| a.map_state == MapState::VIEWABLE);
            if viewable && self.title(w) == "Bubbleton" {
                found.push(w);
            }
        }
        found
    }

    /// Waits up to 10 s until a viewable "Bubbleton" window exists (`want`) or none does.
    fn wait(&self, want: bool) -> Option<Window> {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(10) {
            let w = self.bubbleton_windows();
            if want && !w.is_empty() {
                return w.first().copied();
            }
            if !want && w.is_empty() {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        FAILED.store(true, Ordering::SeqCst);
        println!(
            "[probe] FAIL: timed out waiting for window {}",
            if want { "shown" } else { "gone" }
        );
        None
    }

    /// Sends WM_DELETE_WINDOW, as a window manager does for the close button.
    fn close_button(&self, w: Window) {
        let atom = |n: &[u8]| self.conn.intern_atom(false, n).unwrap().reply().unwrap().atom;
        let (protocols, delete) = (atom(b"WM_PROTOCOLS"), atom(b"WM_DELETE_WINDOW"));
        let ev = ClientMessageEvent::new(32, w, protocols, [delete, 0, 0, 0, 0]);
        self.conn.send_event(false, w, EventMask::NO_EVENT, ev).unwrap();
        self.conn.flush().unwrap();
    }
}

fn step(t0: Instant, msg: &str) {
    println!(
        "[probe {:5.2}s] {msg} (frames {}, ticks {}, windows created {})",
        t0.elapsed().as_secs_f32(),
        FRAMES.load(Ordering::SeqCst),
        TICKS.load(Ordering::SeqCst),
        ATTACHES.load(Ordering::SeqCst)
    );
}

fn check(ok: bool, what: &str) {
    if !ok {
        FAILED.store(true, Ordering::SeqCst);
    }
    println!("[probe] {}: {what}", if ok { "ok" } else { "FAIL" });
}

#[cfg(target_os = "linux")]
fn controller() {
    let t0 = Instant::now();
    let x = X::connect();
    let pause = || std::thread::sleep(Duration::from_secs(2));

    let w = x.wait(true);
    step(t0, &format!("window 1 visible: {w:?}"));
    pause();
    let f = FRAMES.load(Ordering::SeqCst);
    check(f > 10, "window 1 drew frames");

    step(t0, "hide through the HIDE flag");
    shell::HIDE.store(true, Ordering::SeqCst);
    shell::wake();
    x.wait(false);
    step(t0, "window gone");
    let (f, t) = (FRAMES.load(Ordering::SeqCst), TICKS.load(Ordering::SeqCst));
    pause();
    check(FRAMES.load(Ordering::SeqCst) == f, "no frames while hidden");
    let dt = TICKS.load(Ordering::SeqCst) - t;
    check((1..=3).contains(&dt), &format!("{dt} ticks while hidden for 2 s"));

    step(t0, "show");
    shell::request_show();
    let w = x.wait(true);
    step(t0, &format!("window 2 visible: {w:?}"));
    let f = FRAMES.load(Ordering::SeqCst);
    pause();
    check(FRAMES.load(Ordering::SeqCst) > f + 10, "window 2 draws frames");

    if let Some(w) = w {
        step(t0, "close button (WM_DELETE_WINDOW)");
        x.close_button(w);
        x.wait(false);
        step(t0, "window gone (hidden, not quit)");
        pause();
        check(!shell::QUIT.load(Ordering::SeqCst), "close button did not quit");
    }

    step(t0, "show");
    shell::request_show();
    let w = x.wait(true);
    step(t0, &format!("window 3 visible: {w:?}"));
    let f = FRAMES.load(Ordering::SeqCst);
    pause();
    check(FRAMES.load(Ordering::SeqCst) > f + 10, "window 3 draws frames");

    step(t0, "quit");
    shell::request_quit();
    x.wait(false);
    step(t0, "window gone after quit");
}

#[cfg(target_os = "macos")]
fn controller() {
    let t0 = Instant::now();
    let pause = || std::thread::sleep(Duration::from_secs(2));
    pause();
    check(FRAMES.load(Ordering::SeqCst) > 0, "window drew frames");
    step(t0, "minimise");
    shell::HIDE.store(true, Ordering::SeqCst);
    shell::wake();
    pause();
    check(!shell::HIDE.load(Ordering::SeqCst), "minimise request handled");
    let ticks = TICKS.load(Ordering::SeqCst);
    pause();
    check(TICKS.load(Ordering::SeqCst) > ticks, "still ticking");
    step(t0, "restore");
    let frames = FRAMES.load(Ordering::SeqCst);
    shell::request_show();
    pause();
    check(!shell::SHOW.load(Ordering::SeqCst), "show request handled");
    check(FRAMES.load(Ordering::SeqCst) > frames, "window drawing again");
    step(t0, "quit");
    shell::request_quit();
}

fn main() {
    // `shell_probe --close`: send WM_DELETE_WINDOW to every viewable "Bubbleton" window (the close
    // button of a window manager) and exit; for driving the real program on a bare X server.
    #[cfg(target_os = "linux")]
    if std::env::args().nth(1).as_deref() == Some("--close") {
        let x = X::connect();
        let wins = x.bubbleton_windows();
        for w in &wins {
            x.close_button(*w);
        }
        println!("sent WM_DELETE_WINDOW to {} window(s)", wins.len());
        return;
    }
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        eprintln!("shell_probe: unset WAYLAND_DISPLAY and point DISPLAY to a private X server");
        std::process::exit(2);
    }
    shell::install_signal_handlers();
    let ctl = std::thread::spawn(controller);
    let state = Rc::new(RefCell::new(Dummy { frames_this_window: 0 }));
    let t0 = Instant::now();
    let res = shell::run_loop(
        state,
        LoopCfg {
            show: true,
            #[cfg(target_os = "linux")]
            tray: || shell::TrayState::Online,
            #[cfg(target_os = "macos")]
            tray: shell::live_tray,
        },
    );
    println!("[main {:5.2}s] run_loop returned {res:?}", t0.elapsed().as_secs_f32());
    let _ = ctl.join();
    #[cfg(target_os = "linux")]
    check(ATTACHES.load(Ordering::SeqCst) == 3, "three windows were created");
    #[cfg(target_os = "macos")]
    {
        check(ATTACHES.load(Ordering::SeqCst) == 1, "same window throughout");
        check(SHUTDOWNS.load(Ordering::SeqCst) == 1, "native exit ran cleanup once");
    }
    let failed = FAILED.load(Ordering::SeqCst);
    println!("[probe] RESULT: {}", if failed { "FAIL" } else { "PASS" });
    std::process::exit(if failed { 1 } else { 0 });
}
