//! Process life cycle: single instance, command line, tray, the show/hide loop around the
//! eframe window, autostart. Specs: `app-shell` and `linux-platform`
//! sections 6 and 8.
//!
//! On Linux "hide to tray" closes the eframe window and "show" runs `eframe::run_native`
//! again; the `ui::App` value lives here, outside eframe, and keeps running in the background
//! (`ui::App::tick`) while no window exists. On macOS there is one window. Minimising
//! leaves audio running, and closing the window or choosing Quit stops the mixer.
use eframe::egui;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

#[cfg_attr(target_os = "macos", path = "login_item.rs")]
pub mod autostart;
pub mod icon;
pub mod instance;
#[cfg(target_os = "linux")]
pub mod tray;

/// Set by the tray menu, the app menu and signal handling; taken by the UI and the main loop.
pub static QUIT: AtomicBool = AtomicBool::new(false);
/// Set by the tray, and by a second launch through the instance socket.
pub static SHOW: AtomicBool = AtomicBool::new(false);
/// Set by the UI's "Hide to Tray" entries; the close button is handled by `Window::logic`.
pub static HIDE: AtomicBool = AtomicBool::new(false);
/// Set during shutdown when the audio server or a plugin did not answer in time and was left
/// behind on a helper thread. The process then ends without running exit handlers, which
/// would wait for that same server or plugin again.
pub static STUCK: AtomicBool = AtomicBool::new(false);

/// The egui context of the current window, if one exists.
static CTX: Mutex<Option<egui::Context>> = Mutex::new(None);
/// Wake-up of the hidden loop: a "something happened" flag and its condition variable.
static WAKE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// Repaint interval while the window is shown (spec: 33 ms, about 30 fps).
const FRAME: Duration = Duration::from_millis(33);
/// Pointer motion and animated panels can request repaints faster than the idle timer.
const MIN_FRAME: Duration = Duration::from_micros(16_600);

fn tick_interval(hidden: bool, loading: bool) -> Duration {
    if loading {
        Duration::from_millis(50)
    } else if hidden {
        Duration::from_secs(1)
    } else {
        FRAME
    }
}

pub fn request_quit() {
    QUIT.store(true, Ordering::SeqCst);
    wake();
}

pub fn request_show() {
    SHOW.store(true, Ordering::SeqCst);
    wake();
}

/// Wakes whoever is waiting: repaints the window if there is one, and wakes the hidden loop.
pub fn wake() {
    request_repaint();
    let (lock, cv) = &WAKE;
    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
    cv.notify_all();
}

/// Waits until `wake` is called or `timeout` passes, then clears the wake-up flag.
fn wait_wake(timeout: Duration) {
    let (lock, cv) = &WAKE;
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut woken = match cv.wait_timeout_while(guard, timeout, |w| !*w) {
        Ok((g, _)) => g,
        Err(e) => e.into_inner().0,
    };
    *woken = false;
}

/// Asks egui for a repaint from any thread. Does nothing while no window exists.
pub fn request_repaint() {
    if let Some(ctx) = &*CTX.lock().unwrap_or_else(|e| e.into_inner()) {
        ctx.request_repaint();
    }
}

/// Called by the UI when it gets its egui context (every time a window is created).
pub fn set_egui_context(ctx: &eframe::egui::Context) {
    *CTX.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx.clone());
}

fn clear_egui_context() {
    *CTX.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// What the show/hide loop drives: the application state, which outlives every window.
pub trait Hosted {
    /// A window (and so a new egui context) was created.
    fn attach(&mut self, ctx: &egui::Context);
    /// Draws one frame; includes the regular tick.
    fn frame(&mut self, ui: &mut egui::Ui);
    /// Regular work while no frame is drawn (window hidden, or eframe running logic only).
    fn tick(&mut self);
    /// Keep polling the loader even when the window is hidden.
    fn loading(&self) -> bool {
        false
    }
    /// Final cleanup, also called from the native Quit action on macOS.
    fn shutdown(&mut self) {}
}

struct Mixer {
    app: crate::ui::App,
    stopped: bool,
}

impl Hosted for Mixer {
    fn attach(&mut self, ctx: &egui::Context) {
        self.app.attach(ctx);
    }
    fn frame(&mut self, ui: &mut egui::Ui) {
        crate::ui::frame::frame(&mut self.app, ui);
    }
    fn tick(&mut self) {
        self.app.tick();
    }
    fn loading(&self) -> bool {
        self.app.loading
    }
    fn shutdown(&mut self) {
        // The native exit hook and the outer panic guard may both run.
        if !std::mem::replace(&mut self.stopped, true) {
            self.app.shutdown();
        }
    }
}

/// The tray as the show/hide loop sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrayState {
    /// No tray service (no session bus).
    None,
    /// A tray host shows the item.
    Online,
    /// The service runs but no watcher holds the item, for this long.
    Offline(Duration),
}

/// The tray state of this process (`tray` module).
#[cfg(target_os = "linux")]
pub fn live_tray() -> TrayState {
    if !TRAY_SERVICE.load(Ordering::SeqCst) {
        TrayState::None
    } else if tray::online() {
        TrayState::Online
    } else {
        TrayState::Offline(tray::offline_for().unwrap_or_default())
    }
}

/// The macOS Dock handles minimised windows.
#[cfg(target_os = "macos")]
pub fn live_tray() -> TrayState {
    TrayState::None
}

/// Set once the tray service runs (`tray::start` succeeded).
#[cfg(target_os = "linux")]
static TRAY_SERVICE: AtomicBool = AtomicBool::new(false);

/// How long a hidden program waits for a missing tray host before it shows its window
/// (minimised): covers a tray host restarting, or starting after us at login.
const TRAY_GRACE: Duration = Duration::from_secs(3);

/// Hiding closes the window only when an icon can bring it back; otherwise it minimises.
fn hide_closes(t: TrayState) -> bool {
    t == TrayState::Online
}

/// A hidden program with no icon to show it again opens its window (minimised), so it never
/// becomes unreachable.
fn must_surface(t: TrayState) -> bool {
    match t {
        TrayState::None => true,
        TrayState::Online => false,
        TrayState::Offline(d) => d >= TRAY_GRACE,
    }
}

/// After the window could not be created: true if the program must end, because without a
/// window and without a tray icon the user could neither reach nor quit it. With a tray icon
/// it stays in the tray and tries again at the next show request.
fn window_error_quits(t: TrayState) -> bool {
    t != TrayState::Online
}

/// How `run_loop` starts.
#[derive(Clone, Copy, Debug)]
pub struct LoopCfg {
    /// Open the window at start (false for `--tray`).
    pub show: bool,
    /// Reads the tray state; `live_tray` in the program, a stand-in in probes.
    pub tray: fn() -> TrayState,
}

/// Linux shows this icon where it finds no installed one. On macOS an icon set here would
/// replace the one of the app bundle in the Dock, so none is set.
fn window_icon() -> egui::IconData {
    if cfg!(target_os = "macos") {
        return egui::IconData::default();
    }
    egui::IconData {
        rgba: icon::rgba(32),
        width: 32,
        height: 32,
    }
}

/// The eframe options of the main window (spec app-shell 2.1 step 5).
fn native_options() -> eframe::NativeOptions {
    let viewport = egui::ViewportBuilder::default()
        .with_title("Bubbleton")
        .with_app_id("bubbleton")
        .with_inner_size([1100.0, 760.0])
        .with_min_inner_size([520.0, 420.0])
        .with_icon(window_icon());
    eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        run_and_return: true,
        ..Default::default()
    }
}

/// The eframe app of one window. The state is shared with `run_loop`, which keeps it alive
/// between windows.
struct Window<S: Hosted> {
    state: Rc<RefCell<S>>,
    tray: fn() -> TrayState,
    /// Closing because of a quit request.
    quitting: bool,
    /// Closing because of a hide request.
    hidden: bool,
    minimize_next: bool,
    last_frame: Instant,
}

impl<S: Hosted> Window<S> {
    /// Hides to the tray (close the window) or, without a tray, minimises.
    fn hide(&mut self, ctx: &egui::Context, close_requested: bool) {
        if hide_closes((self.tray)()) {
            self.hidden = true;
            // The plugin editors hide with the main window, as owned windows do.
            crate::plugin::editor::hide_all();
            if !close_requested {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else {
            if close_requested {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    }
}

impl<S: Hosted> eframe::App for Window<S> {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if QUIT.load(Ordering::SeqCst) && !self.quitting {
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested && !self.quitting && !self.hidden {
            if cfg!(target_os = "macos") {
                self.quitting = true;
                QUIT.store(true, Ordering::SeqCst);
            } else {
                self.hide(ctx, true);
            }
        }
        if HIDE.swap(false, Ordering::SeqCst) && !self.quitting && !self.hidden {
            self.hide(ctx, false);
        }
        if std::mem::take(&mut self.minimize_next) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        // A show request while the window exists (second launch, tray): bring it forward.
        if !self.quitting && !self.hidden && SHOW.swap(false, Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        // eframe runs only `logic` while the compositor withholds frames (occluded window on
        // Wayland); keep the application ticking then.
        if !self.quitting && !self.hidden && self.last_frame.elapsed() > 4 * FRAME {
            self.state.borrow_mut().tick();
        }
        ctx.request_repaint_after(tick_interval(self.hidden, self.state.borrow().loading()));
    }

    #[cfg(target_os = "macos")]
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // AppKit's Quit action (including Cmd-Q) can exit without returning from run_native.
        QUIT.store(true, Ordering::SeqCst);
        clear_egui_context();
        self.state.borrow_mut().shutdown();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.quitting || self.hidden {
            return;
        }
        if let Some(wait) = MIN_FRAME.checked_sub(self.last_frame.elapsed()) {
            std::thread::sleep(wait);
        }
        self.last_frame = Instant::now();
        self.state.borrow_mut().frame(ui);
    }
}

/// Why `run_loop` ended without a normal quit.
#[derive(Debug)]
pub struct NoWindow(pub String);

/// The show/hide loop. Runs windows and hidden periods until `QUIT`. Returns `Err` when it
/// ended because the window could not be created and no tray icon could keep the program
/// reachable (the error of that window).
pub fn run_loop<S: Hosted + 'static>(state: Rc<RefCell<S>>, cfg: LoopCfg) -> Result<(), NoWindow> {
    let mut show = cfg.show;
    let mut minimize = false;
    'outer: loop {
        if QUIT.load(Ordering::SeqCst) {
            break;
        }
        if show {
            SHOW.store(false, Ordering::SeqCst);
            HIDE.store(false, Ordering::SeqCst);
            let st = state.clone();
            let tray = cfg.tray;
            let start_min = std::mem::take(&mut minimize);
            let res = eframe::run_native(
                "Bubbleton",
                native_options(),
                Box::new(move |cc| {
                    set_egui_context(&cc.egui_ctx);
                    st.borrow_mut().attach(&cc.egui_ctx);
                    // Editors hidden with the previous window come back with this one.
                    crate::plugin::editor::show_all();
                    Ok(Box::new(Window {
                        state: st,
                        tray,
                        quitting: false,
                        hidden: false,
                        minimize_next: start_min,
                        last_frame: Instant::now(),
                    }))
                }),
            );
            clear_egui_context();
            if let Err(e) = res {
                eprintln!("bubbleton: cannot open the window: {e}");
                if window_error_quits((cfg.tray)()) {
                    return Err(NoWindow(e.to_string()));
                }
            }
        }
        // Hidden: keep the application running until shown again or quit.
        loop {
            if QUIT.load(Ordering::SeqCst) {
                break 'outer;
            }
            if SHOW.swap(false, Ordering::SeqCst) {
                show = true;
                break;
            }
            if must_surface((cfg.tray)()) {
                // No icon to bring the window back: show it, minimised.
                show = true;
                minimize = true;
                break;
            }
            state.borrow_mut().tick();
            wait_wake(tick_interval(true, state.borrow().loading()));
        }
    }
    Ok(())
}

extern "C" fn on_signal(_sig: libc::c_int) {
    // Only an atomic store: async-signal-safe. The hidden loop checks at least once per second.
    QUIT.store(true, Ordering::SeqCst);
}

/// SIGINT and SIGTERM request a normal quit (session saved, audio stopped).
pub fn install_signal_handlers() {
    let handler = on_signal as extern "C" fn(libc::c_int);
    // SAFETY: the handler only performs an atomic store, which is async-signal-safe.
    unsafe {
        libc::signal(libc::SIGINT, handler as libc::sighandler_t);
        libc::signal(libc::SIGTERM, handler as libc::sighandler_t);
    }
}

/// How the show/hide loop ended, as far as the exit code is concerned.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ending {
    /// Quit by the user, a signal or the session.
    Quit,
    /// No window could be opened and no tray icon kept the program reachable.
    NoWindow,
    /// The loop or the shutdown panicked.
    Panic,
}

/// Exit code of each ending (101 is what Rust itself uses for a panic).
fn exit_code(e: Ending) -> i32 {
    match e {
        Ending::Quit => 0,
        Ending::NoWindow => 1,
        Ending::Panic => 101,
    }
}

/// Runs `body`, then `shutdown` whatever happened in `body`, each under `catch_unwind`, so a
/// panic in a frame (or one re-raised from the plugin thread) still saves the session and
/// closes the plugins; a panic in `shutdown` itself is caught once and not retried.
fn guarded(body: impl FnOnce() -> Result<(), NoWindow>, shutdown: impl FnOnce()) -> Ending {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let ending = match catch_unwind(AssertUnwindSafe(body)) {
        Ok(Ok(())) => Ending::Quit,
        Ok(Err(_)) => Ending::NoWindow,
        Err(_) => Ending::Panic,
    };
    // A dead window's egui context must not be asked for repaints any more.
    clear_egui_context();
    match catch_unwind(AssertUnwindSafe(shutdown)) {
        Ok(()) => ending,
        Err(_) => Ending::Panic,
    }
}

/// Program entry: single-instance check, `--tray`, creates `ui::App`, tray and instance
/// listener, then loops: window shown (`eframe::run_native`) <-> hidden (background ticks)
/// until QUIT; finally `ui::App::shutdown`, also after a panic. Exit code: 0 after a quit,
/// 1 when no window could be opened and no tray icon could keep the program reachable, 101
/// after a panic (the session is still saved, through the normal atomic write).
pub fn run() {
    if !instance::acquire() {
        return;
    }
    install_signal_handlers();
    // Spec: exact, case-sensitive, any position (the program name is skipped here; it never
    // equals "--tray" in practice).
    let tray_start = std::env::args_os().skip(1).any(|a| a == "--tray");
    let app = Rc::new(RefCell::new(Mixer {
        app: crate::ui::App::new(),
        stopped: false,
    }));
    #[cfg(target_os = "linux")]
    TRAY_SERVICE.store(tray::start(), Ordering::SeqCst);
    // `--tray` starts hidden; the hidden loop opens the window (minimised) if no tray host
    // appears within `TRAY_GRACE`, or at once without a tray service.
    let cfg = LoopCfg {
        show: !tray_start,
        tray: live_tray,
    };
    // The RefCell borrows of a frame are released while unwinding, so `shutdown` can borrow
    // again; the state may be half-updated by the interrupted frame, and saving it is still
    // better than losing every change since the last autosave.
    let ending = guarded(|| run_loop(app.clone(), cfg), || app.borrow_mut().shutdown());
    if ending == Ending::Panic {
        eprintln!("bubbleton: ended after an internal error (session saved if possible)");
    }
    let code = exit_code(ending);
    if STUCK.load(Ordering::SeqCst) {
        // The session is saved. Something outside this program still holds a thread of ours:
        // leave without the exit handlers of the audio library and of the plugins.
        use std::io::Write;
        let _ = std::io::stderr().flush();
        // SAFETY: _exit only ends the process; nothing after this line runs.
        unsafe { libc::_exit(code) };
    }
    if code != 0 {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guarded_runs_shutdown_after_every_ending() {
        use std::cell::Cell;
        let saved = Cell::new(0);
        let quit = guarded(|| Ok(()), || saved.set(saved.get() + 1));
        assert_eq!((quit, saved.get()), (Ending::Quit, 1));
        let nowin = guarded(|| Err(NoWindow("x".into())), || saved.set(saved.get() + 1));
        assert_eq!((nowin, saved.get()), (Ending::NoWindow, 2));
        let panic = guarded(
            || panic!("frame panic (expected by this test)"),
            || saved.set(saved.get() + 1),
        );
        assert_eq!((panic, saved.get()), (Ending::Panic, 3));
        // A panic in the shutdown is caught once, not repeated.
        let calls = Cell::new(0);
        let both = guarded(
            || panic!("frame panic (expected by this test)"),
            || {
                calls.set(calls.get() + 1);
                panic!("shutdown panic (expected by this test)")
            },
        );
        assert_eq!((both, calls.get()), (Ending::Panic, 1));
        let late = guarded(|| Ok(()), || panic!("shutdown panic (expected by this test)"));
        assert_eq!(late, Ending::Panic);
        assert_eq!(
            [Ending::Quit, Ending::NoWindow, Ending::Panic].map(exit_code),
            [0, 1, 101]
        );
    }

    #[test]
    fn frame_cap_and_idle_intervals() {
        assert_eq!(MIN_FRAME, Duration::from_nanos(16_600_000));
        assert_eq!(tick_interval(false, false), Duration::from_millis(33));
        assert_eq!(tick_interval(true, false), Duration::from_secs(1));
        for hidden in [false, true] {
            assert_eq!(tick_interval(hidden, true), Duration::from_millis(50));
        }
    }

    #[test]
    fn hiding_needs_a_shown_icon() {
        assert!(hide_closes(TrayState::Online));
        assert!(!hide_closes(TrayState::None));
        assert!(!hide_closes(TrayState::Offline(Duration::ZERO)));
        assert!(!hide_closes(TrayState::Offline(Duration::from_secs(60))));
    }

    #[test]
    fn hidden_program_surfaces_without_icon() {
        assert!(!must_surface(TrayState::Online));
        assert!(must_surface(TrayState::None));
        // A tray host restarting (or starting after us at login) gets a grace period.
        assert!(!must_surface(TrayState::Offline(Duration::ZERO)));
        assert!(!must_surface(TrayState::Offline(TRAY_GRACE - Duration::from_millis(1))));
        assert!(must_surface(TrayState::Offline(TRAY_GRACE)));
    }

    #[test]
    fn window_error_ends_only_without_icon() {
        assert!(!window_error_quits(TrayState::Online));
        assert!(window_error_quits(TrayState::None));
        assert!(window_error_quits(TrayState::Offline(Duration::from_secs(1))));
    }
}
