//! Plugins in processes of their own (Linux). A plugin that crashes or freezes then costs its
//! own place in the chain and nothing else.
//!
//! [`load`] starts `bubbleton --host-plugin` ([`child`]) and returns a [`Processor`] standing in
//! for the plugin. Audio crosses in shared memory with one futex each way, inside the same
//! callback, so it adds no latency. Everything else crosses on a socket ([`shared`]).
//!
//! The audio thread waits no longer than the callback can afford ([`callback_begin`]). When a
//! block does not come back in time the device passes its input on, delayed by the plugin's
//! latency so that nothing jumps; an instrument falls silent. A plugin that died, or did not
//! finish a block within [`FREEZE`], is started again once with its last known state. If it
//! fails again it stays bypassed until [`Processor::reload`].
//!
//! Threads: one watcher starts every process (a process ends with the thread that started it,
//! `PR_SET_PDEATHSIG`), notices deaths and ends frozen ones. Restarts run on short-lived threads.
pub mod child;
mod rt;
mod shared;

use crate::device::{DevKind, Device, DeviceRef, Health, Processor};
use crate::model::PluginDesc;
use crossbeam_channel::RecvTimeoutError;
use parking_lot::Mutex;
use rt::Audio;
pub use rt::{callback_begin, callback_end};
use serde::{Deserialize, Serialize};
use shared::{Map, Reader, op, send};
use std::any::Any;
use std::io::ErrorKind;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

/// Hidden first argument of a plugin's process, handled at the very top of `main`.
pub const HOST_ARG: &str = "--host-plugin";

/// How a process ended that the user had started again.
const RELOADED: &str = "was reloaded";
/// How long a plugin may take over one block before its process is ended.
const FREEZE: Duration = Duration::from_secs(2);
/// A load slower than this goes on in the background, and the session opens without it.
const LOAD_PATIENCE: Duration = Duration::from_secs(10);
/// A load slower than this is given up.
const LOAD_LIMIT: Duration = Duration::from_secs(120);
/// How long a call from the interface may wait for a plugin.
const CALL_LIMIT: Duration = Duration::from_secs(3);
/// How long a plugin may take to close.
const CLOSE_LIMIT: Duration = Duration::from_secs(3);
/// How long a crashed process may take to write its core dump.
const DUMP_LIMIT: Duration = Duration::from_secs(20);
/// Longest plugin latency believed, over 5 s at 192 kHz.
const MAX_LATENCY: usize = 1 << 20;

/// The program started for each plugin. Unset, plugins load in this process.
static PROGRAM: OnceLock<PathBuf> = OnceLock::new();

/// Loads plugins in their own processes from now on, each running `program --host-plugin`.
/// `None` is this program, even if its file was replaced since it started.
pub fn enable(program: Option<PathBuf>) {
    let _ = PROGRAM.set(program.unwrap_or_else(|| "/proc/self/exe".into()));
}

pub fn enabled() -> bool {
    PROGRAM.get().is_some()
}

/// What a plugin's process is given to load.
#[derive(Clone, Serialize, Deserialize)]
struct Request {
    desc: PluginDesc,
    rate: f64,
    block: usize,
    sidechain: bool,
}

/// Its answer.
#[derive(Serialize, Deserialize, Default)]
struct Loaded {
    name: String,
    cid: String,
    has_editor: bool,
    instrument: bool,
    /// Why the plugin refused to load.
    error: Option<String>,
}

/// One running process.
struct Process {
    pid: libc::pid_t,
    map: Map,
    /// The mixer's end of the socket. `writing` keeps messages whole, `calls` is held by the
    /// one call that waits for an answer.
    socket: UnixStream,
    writing: Mutex<()>,
    calls: Mutex<Calls>,
    /// The plugin is loaded and takes calls.
    loaded: AtomicBool,
    pidfd: OwnedFd,
    /// The process ended, or is about to. Its memory is no longer waited on.
    dead: AtomicBool,
    /// How it ended, once `gone`.
    end: Mutex<String>,
    gone: AtomicBool,
    /// The last block handed over, and when (`now_ns`).
    sent: AtomicU32,
    sent_at: AtomicU64,
}

#[derive(Default)]
struct Calls {
    reader: Reader,
    last_id: u32,
}

/// Why a call got no answer.
#[derive(Debug, PartialEq)]
enum NoAnswer {
    /// The process still runs, and may answer later.
    Late,
    Dead,
}

impl Process {
    fn send(&self, op: u8, id: u32, bytes: &[u8], end: Instant) -> Result<(), NoAnswer> {
        let _whole = self.writing.lock();
        send(self.socket.as_fd(), op, id, bytes, Some(end)).map_err(|e| self.failure(e))
    }

    fn failure(&self, e: std::io::Error) -> NoAnswer {
        if e.kind() == ErrorKind::TimedOut {
            return NoAnswer::Late;
        }
        // Dead already, or its socket is of no more use. The watcher takes it from here.
        self.kill();
        NoAnswer::Dead
    }

    /// Sends a request that has no answer. Never waits: a full socket belongs to a frozen plugin.
    fn tell(&self, op: u8, bytes: &[u8]) {
        let _ = self.send(op, 0, bytes, Instant::now());
    }

    fn ask(&self, op: u8, bytes: &[u8], limit: Duration) -> Result<Vec<u8>, NoAnswer> {
        let end = Instant::now() + limit;
        let mut calls = self.calls.lock();
        calls.last_id = calls.last_id.wrapping_add(1).max(1);
        let id = calls.last_id;
        self.send(op, id, bytes, end)?;
        self.answer(&mut calls, end)
    }

    /// The answer to the last request. Those to calls given up earlier are skipped, up to a
    /// number no working plugin reaches.
    fn answer(&self, calls: &mut Calls, end: Instant) -> Result<Vec<u8>, NoAnswer> {
        for _ in 0..1000 {
            let m = calls.reader.next(self.socket.as_fd(), Some(end));
            let m = m.map_err(|e| self.failure(e))?;
            if m.id == calls.last_id {
                return Ok(m.bytes);
            }
        }
        Err(NoAnswer::Late)
    }

    /// Whether the plugin has answered a call that was given up.
    fn caught_up(&self) -> bool {
        self.calls
            .try_lock()
            .is_some_and(|mut calls| self.answer(&mut calls, Instant::now()).is_ok())
    }

    fn kill(&self) {
        if !self.gone.load(Acquire) {
            // The whole group: also whatever the plugin started.
            // SAFETY: the process is not reaped yet, so its number is still its own.
            unsafe { libc::kill(-self.pid, libc::SIGKILL) };
        }
    }

    /// Marks the process dead and releases an audio thread waiting for it.
    fn bury(&self) {
        self.dead.store(true, Release);
        shared::futex_wake(&self.map.done);
    }

    /// Since when the last block is overdue.
    fn overdue(&self) -> Option<Duration> {
        let sent = self.sent.load(Acquire);
        (self.map.done.load(Acquire) != sent)
            .then(|| Duration::from_nanos(rt::now_ns().saturating_sub(self.sent_at.load(Acquire))))
    }

    /// The kernel is writing the core dump of a crash: the process will not come back.
    fn dumping(&self) -> bool {
        std::fs::read_to_string(format!("/proc/{}/status", self.pid)).is_ok_and(|s| {
            s.lines()
                .any(|l| l.strip_prefix("CoreDumping:").is_some_and(|v| v.trim() == "1"))
        })
    }
}

/// The stand-in for one plugin, shared by the mixer, the watcher and restarts.
struct Shared {
    /// For messages: the saved name, or the file's.
    name: String,
    /// What a new process is given: the settings of the mixer and the last known state.
    want: Mutex<Request>,
    /// The process calls go to. `None` while there is none.
    process: Mutex<Option<Arc<Process>>>,
    audio: Mutex<Audio>,
    /// A new process for the audio thread to take, and the old one it gave back.
    next: Mutex<Option<Arc<Process>>>,
    retired: Mutex<Option<Arc<Process>>>,
    health: Mutex<Health>,
    /// How the plugin ended before its last restart, until the status told it.
    ended: Mutex<Option<String>>,
    /// The same, until the user dismisses the warning.
    past_crash: Mutex<Option<String>>,
    /// Automatic restarts left. A reload by the user allows one again.
    restarts: AtomicU32,
    /// The last call to the plugin was not answered.
    mute: AtomicBool,
    /// The device was dropped.
    closed: AtomicBool,
    /// Blocks bypassed because the plugin was late.
    late: AtomicU32,
    latency: AtomicUsize,
    has_editor: AtomicBool,
    editor_open: AtomicBool,
    instrument: AtomicBool,
    sidechain: AtomicBool,
}

struct Isolated(Arc<Shared>);

static DEVICES: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

/// Loads a plugin in a process of its own. A plugin that crashes or freezes while loading still
/// gives a device, bypassed and restarted as after any crash, so that its state is kept and the
/// session opens. Only a plugin that answers that it cannot load is an error.
pub fn load(desc: &PluginDesc, kind: DevKind, rate: f64, block: usize) -> Result<DeviceRef, String> {
    let stem = std::path::Path::new(&desc.path).file_stem().unwrap_or_default();
    let shared = Arc::new(Shared {
        name: if desc.name.is_empty() {
            stem.to_string_lossy().into_owned()
        } else {
            desc.name.clone()
        },
        want: Mutex::new(Request {
            desc: desc.clone(),
            rate,
            block,
            sidechain: false,
        }),
        process: Mutex::new(None),
        audio: Mutex::new(Audio::new(rate)),
        next: Mutex::new(None),
        retired: Mutex::new(None),
        health: Mutex::new(Health::Loading),
        ended: Mutex::new(None),
        past_crash: Mutex::new(None),
        restarts: AtomicU32::new(1),
        mute: AtomicBool::new(false),
        closed: AtomicBool::new(false),
        late: AtomicU32::new(0),
        latency: AtomicUsize::new(0),
        has_editor: AtomicBool::new(false),
        editor_open: AtomicBool::new(false),
        instrument: AtomicBool::new(false),
        sidechain: AtomicBool::new(false),
    });
    let (tx, rx) = crossbeam_channel::bounded(1);
    let s = Arc::clone(&shared);
    spawn_thread("plugin start", move || {
        let first = s.start();
        if let Err(Failure::Refused(e)) = &first {
            s.set_health(Health::Crashed(e.clone()));
        }
        let _ = tx.send(first.map(|l| (l.name, l.cid)));
    });
    let (name, cid) = match rx.recv_timeout(LOAD_PATIENCE) {
        Ok(Ok(found)) => found,
        Ok(Err(Failure::Refused(e))) => return Err(e),
        Err(RecvTimeoutError::Disconnected) => return Err("the system allows no more threads".into()),
        // `start` reported the crash. Or the plugin is slow, and still loading.
        Ok(Err(Failure::Died)) | Err(RecvTimeoutError::Timeout) => Default::default(),
    };
    DEVICES.lock().push(Arc::downgrade(&shared));
    Ok(Arc::new(Device {
        path: desc.path.clone(),
        cid: if cid.is_empty() { desc.cid.clone() } else { cid },
        name: if desc.name.is_empty() && !name.is_empty() {
            name
        } else {
            shared.name.clone()
        },
        kind,
        enabled: AtomicBool::new(desc.enabled),
        busy_ns: AtomicU64::new(0),
        invalid: Default::default(),
        imp: Box::new(Isolated(shared)),
    }))
}

enum Failure {
    /// The plugin answered that it cannot load.
    Refused(String),
    /// Its process died or froze. Already reported.
    Died,
}

fn spawn_thread(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        eprintln!("bubbleton: cannot start the thread \"{name}\": {e}");
    }
}

impl Shared {
    fn set_health(&self, h: Health) {
        *self.health.lock() = h;
        CHANGED.store(true, Release);
    }

    /// Starts a process, loads the plugin with the last known state and hands it to the audio
    /// thread. Runs on a thread of its own.
    fn start(self: &Arc<Self>) -> Result<Loaded, Failure> {
        let request = self.want.lock().clone();
        let process = match watcher().start(self) {
            Ok(p) => p,
            Err(e) => {
                self.set_health(Health::Crashed(format!("could not start: {e}")));
                return Err(Failure::Died);
            }
        };
        let bytes = serde_json::to_vec(&request).unwrap_or_default();
        let answer = match process.ask(op::LOAD, &bytes, LOAD_LIMIT) {
            Ok(a) => a,
            Err(why) => {
                // The watcher reports the death.
                if why == NoAnswer::Late {
                    *process.end.lock() = "did not finish loading".into();
                    process.kill();
                }
                return Err(Failure::Died);
            }
        };
        let loaded: Loaded = serde_json::from_slice(&answer).map_err(|_| {
            process.kill();
            Failure::Died
        })?;
        if let Some(e) = loaded.error {
            self.process.lock().take();
            return Err(Failure::Refused(e));
        }
        self.has_editor.store(loaded.has_editor, Relaxed);
        self.instrument.store(loaded.instrument, Relaxed);
        self.catch_up(&process, request);
        if self.take_flags(&process) {
            super::clap::LATENCY_CHANGED.store(true, Release);
        }
        {
            // The process may have ended meanwhile, and `failed` been here before.
            let current = self.process.lock();
            if !current.as_ref().is_some_and(|p| Arc::ptr_eq(p, &process)) {
                return Err(Failure::Died);
            }
            self.mute.store(false, Relaxed);
            // The audio thread only takes a process when it can give the old one back.
            drop(self.retired.lock().take());
            *self.next.lock() = Some(process);
            self.set_health(Health::Running);
        }
        if self.closed.load(Acquire) {
            self.close();
        }
        Ok(loaded)
    }

    /// Sends what changed while the plugin was loading, then opens it to calls. `want` is not
    /// held while the plugin works: the interface needs it.
    fn catch_up(&self, process: &Process, mut has: Request) {
        loop {
            let want = {
                let w = self.want.lock();
                let same = (w.rate, w.block, w.sidechain) == (has.rate, has.block, has.sidechain);
                if same && w.desc.state == has.desc.state {
                    process.loaded.store(true, Release);
                    return;
                }
                w.clone()
            };
            if (want.rate, want.block) != (has.rate, has.block) {
                let bytes = serde_json::to_vec(&(want.rate, want.block)).unwrap_or_default();
                let _ = process.ask(op::PREPARE, &bytes, CALL_LIMIT);
            }
            if want.desc.state != has.desc.state {
                let bytes = crate::model::hex_decode(&want.desc.state);
                let _ = process.ask(op::SET_STATE, &bytes, CALL_LIMIT);
            }
            if want.sidechain != has.sidechain {
                process.tell(op::SIDECHAIN, &[want.sidechain.into()]);
            }
            has = want;
        }
    }

    /// A process of this device ended or froze. Called by the watcher.
    fn failed(self: &Arc<Self>, process: &Arc<Process>, how: String) {
        let mut current = self.process.lock();
        if self.closed.load(Acquire) || !current.as_ref().is_some_and(|p| Arc::ptr_eq(p, process)) {
            return;
        }
        *current = None;
        self.editor_open.store(false, Relaxed);
        eprintln!("bubbleton: {} {how}", self.name);
        let again = self.restarts.try_update(AcqRel, Acquire, |n| n.checked_sub(1)).is_ok();
        let restarted = (again && how != RELOADED).then(|| how.clone());
        self.past_crash.lock().clone_from(&restarted);
        *self.ended.lock() = restarted;
        self.set_health(if again {
            Health::Restarting(how)
        } else {
            Health::Crashed(how)
        });
        drop(current);
        if again {
            self.restart();
        }
    }

    fn restart(self: &Arc<Self>) {
        let s = Arc::clone(self);
        spawn_thread("plugin restart", move || {
            if let Err(Failure::Refused(e)) = s.start() {
                s.set_health(Health::Crashed(e));
            }
        });
    }

    /// The process to call, once its plugin is loaded.
    fn current(&self) -> Option<Arc<Process>> {
        self.process.lock().clone().filter(|p| p.loaded.load(Acquire))
    }

    fn close(&self) {
        if let Some(p) = self.process.lock().take() {
            watcher().close(p);
        }
    }

    /// A call with an answer. A plugin whose own thread is stuck keeps its sound: only its state
    /// and editor are out of reach until it answers again.
    fn call(&self, op: u8, bytes: &[u8]) -> Option<Vec<u8>> {
        let process = self.current()?;
        // Do not hold the window up again for a plugin that has not answered the last call.
        if self.mute.load(Relaxed) && !process.caught_up() {
            if op != op::STATE {
                // It follows once it reacts again.
                process.tell(op, bytes);
            }
            return None;
        }
        let answer = process.ask(op, bytes, CALL_LIMIT);
        self.set_mute(answer == Err(NoAnswer::Late));
        answer.ok()
    }

    fn set_mute(&self, mute: bool) {
        if self.mute.swap(mute, Relaxed) != mute {
            CHANGED.store(true, Release);
        }
    }

    /// Copies what the plugin's process published. True when the latency changed.
    fn take_flags(&self, process: &Process) -> bool {
        self.editor_open
            .store(process.map.editor_open.load(Relaxed) != 0, Relaxed);
        let latency = (process.map.latency.load(Relaxed) as usize).min(MAX_LATENCY);
        self.sidechain
            .store(process.map.has_sidechain.load(Relaxed) != 0, Relaxed);
        self.latency.swap(latency, Relaxed) != latency
    }
}

/// Some device's health changed since [`poll`] last looked.
static CHANGED: AtomicBool = AtomicBool::new(false);

/// UI thread, at every tick. Passes on edits and latency changes the plugins' processes
/// published. True when some device's health changed.
pub fn poll() -> bool {
    let mut devices = DEVICES.lock();
    devices.retain(|d| {
        let Some(d) = d.upgrade() else { return false };
        // Dropped here, not on the audio thread.
        d.retired.lock().take();
        if let Some(p) = d.current() {
            if d.take_flags(&p) {
                super::clap::LATENCY_CHANGED.store(true, Release);
            }
            if p.map.edited.swap(0, Acquire) != 0 {
                super::clap::PLUGIN_EDITED.store(true, Release);
            }
            if d.mute.load(Relaxed) && p.caught_up() {
                d.set_mute(false);
            }
        }
        true
    });
    CHANGED.swap(false, AcqRel)
}

/// Hides or shows the editor windows of every plugin with the mixer's window.
pub(super) fn show_editors(show: bool) {
    let devices: Vec<_> = DEVICES.lock().iter().filter_map(Weak::upgrade).collect();
    for p in devices.iter().filter_map(|d| d.current()) {
        p.tell(if show { op::SHOW } else { op::HIDE }, &[]);
    }
}

/// Waits until the processes of dropped devices have ended, at most as long as they may take.
pub fn wait_closed() {
    if let Some(w) = WATCHER.get() {
        let end = Instant::now() + CLOSE_LIMIT + Duration::from_millis(500);
        while w.closing.load(Acquire) > 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Processor for Isolated {
    fn prepare(&self, sr: f64, max_block: usize) {
        let s = &self.0;
        {
            let mut w = s.want.lock();
            (w.rate, w.block) = (sr, max_block);
        }
        s.audio.lock().reset(sr);
        let bytes = serde_json::to_vec(&(sr, max_block)).unwrap_or_default();
        s.call(op::PREPARE, &bytes);
        if let Some(p) = s.current() {
            s.take_flags(&p);
        }
    }

    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        self.process_with_sidechain(l, r, None);
    }

    fn process_with_sidechain(&self, l: &mut [f32], r: &mut [f32], sc: Option<(&[f32], &[f32])>) {
        // Contended only by `prepare`, which never runs during audio.
        if let Some(mut a) = self.0.audio.try_lock() {
            a.process(&self.0, l, r, sc);
        }
    }

    fn is_busy(&self) -> bool {
        self.0.audio.try_lock().is_some_and(|a| a.take_busy())
    }

    fn has_sidechain(&self) -> bool {
        self.0.sidechain.load(Relaxed)
    }

    fn set_sidechain_active(&self, active: bool) {
        let mut w = self.0.want.lock();
        if w.sidechain != active {
            w.sidechain = active;
            drop(w);
            if let Some(p) = self.0.current() {
                p.tell(op::SIDECHAIN, &[active.into()]);
            }
        }
    }

    fn latency_samples(&self) -> usize {
        self.0.latency.load(Relaxed)
    }

    fn midi(&self, events: &[[u8; 3]]) {
        if let Some(mut a) = self.0.audio.try_lock() {
            a.midi(events);
        }
    }

    /// The last known state when the plugin cannot answer.
    fn state(&self) -> Vec<u8> {
        if let Some(bytes) = self.0.call(op::STATE, &[]) {
            self.0.want.lock().desc.state = crate::model::hex_encode(&bytes);
            return bytes;
        }
        crate::model::hex_decode(&self.0.want.lock().desc.state)
    }

    fn set_state(&self, bytes: &[u8]) {
        self.0.want.lock().desc.state = crate::model::hex_encode(bytes);
        self.0.call(op::SET_STATE, bytes);
    }

    fn has_editor(&self) -> bool {
        self.0.has_editor.load(Relaxed)
    }

    fn open_editor(&self) {
        if let Some(p) = self.0.current() {
            p.tell(op::OPEN_EDITOR, &[]);
        }
    }

    fn close_editor(&self) {
        if let Some(p) = self.0.current() {
            p.tell(op::CLOSE_EDITOR, &[]);
        }
    }

    fn editor_open(&self) -> bool {
        self.0.editor_open.load(Relaxed)
    }

    fn is_instrument(&self) -> bool {
        self.0.instrument.load(Relaxed)
    }

    fn health(&self) -> Health {
        let h = self.0.health.lock().clone();
        if h == Health::Running && self.0.mute.load(Relaxed) {
            return Health::NotAnswering;
        }
        h
    }

    fn take_restart(&self) -> Option<String> {
        let running = *self.0.health.lock() == Health::Running;
        running.then(|| self.0.ended.lock().take()).flatten()
    }

    fn past_crash(&self) -> Option<String> {
        self.0.past_crash.lock().clone()
    }

    fn dismiss_crash(&self) {
        *self.0.past_crash.lock() = None;
    }

    fn reload(&self) {
        let s = &self.0;
        let running = s.process.lock().clone();
        if let Some(p) = running {
            // The watcher sees it die and starts it again, which is one restart more.
            s.restarts.store(2, Release);
            *p.end.lock() = RELOADED.into();
            p.kill();
        } else if matches!(s.health.lock().clone(), Health::Crashed(_)) {
            s.restarts.store(1, Release);
            s.set_health(Health::Loading);
            s.restart();
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Drop for Isolated {
    fn drop(&mut self) {
        self.0.closed.store(true, Release);
        self.0.close();
        let late = self.0.late.load(Relaxed);
        if late > 0 {
            eprintln!(
                "bubbleton: {} was too late for {late} blocks, which were bypassed",
                self.0.name
            );
        }
    }
}

/// The thread that owns every process.
struct Watcher {
    jobs: crossbeam_channel::Sender<Job>,
    /// Wakes it for a job or for an audio thread that missed a block. An eventfd.
    wake: OwnedFd,
    /// Processes told to close that still run.
    closing: AtomicUsize,
}

enum Job {
    Start(Arc<Shared>, crossbeam_channel::Sender<std::io::Result<Arc<Process>>>),
    Close(Arc<Process>),
}

struct Watched {
    process: Arc<Process>,
    owner: Weak<Shared>,
    /// When to stop waiting for its end.
    kill_at: Option<Instant>,
    closing: bool,
}

static WATCHER: OnceLock<&'static Watcher> = OnceLock::new();

fn watcher() -> &'static Watcher {
    WATCHER.get_or_init(|| {
        // SAFETY: a plain syscall; the result is checked.
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        assert!(fd >= 0, "eventfd failed: {}", std::io::Error::last_os_error());
        let (jobs, todo) = crossbeam_channel::unbounded();
        let w: &'static Watcher = Box::leak(Box::new(Watcher {
            jobs,
            // SAFETY: a new descriptor, ours alone.
            wake: unsafe { OwnedFd::from_raw_fd(fd) },
            closing: AtomicUsize::new(0),
        }));
        std::thread::Builder::new()
            .name("plugin watcher".into())
            .spawn(move || w.run(todo))
            .expect("failed to spawn the plugin watcher");
        w
    })
}

impl Watcher {
    /// Any thread, the audio thread included: one write that cannot block.
    fn wake(&self) {
        let one: u64 = 1;
        // SAFETY: eight valid bytes to our own eventfd. A full counter is still readable.
        unsafe { libc::write(self.wake.as_raw_fd(), (&raw const one).cast(), 8) };
    }

    fn start(&self, owner: &Arc<Shared>) -> std::io::Result<Arc<Process>> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let _ = self.jobs.send(Job::Start(Arc::clone(owner), tx));
        self.wake();
        rx.recv().unwrap_or_else(|_| Err(ErrorKind::BrokenPipe.into()))
    }

    fn close(&self, p: Arc<Process>) {
        self.closing.fetch_add(1, AcqRel);
        let _ = self.jobs.send(Job::Close(p));
        self.wake();
    }

    fn run(&self, todo: crossbeam_channel::Receiver<Job>) {
        let mut all: Vec<Watched> = Vec::new();
        loop {
            let mut fds: Vec<libc::pollfd> = std::iter::once(self.wake.as_raw_fd())
                .chain(all.iter().map(|w| w.process.pidfd.as_raw_fd()))
                .map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            // Nothing to do on a clock unless a process is closing, dying or late.
            let clock = all.iter().any(|w| w.kill_at.is_some() || w.process.overdue().is_some());
            // SAFETY: valid pollfds.
            unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, if clock { 50 } else { -1 }) };
            let mut count = 0u64;
            // SAFETY: eight valid bytes from our own non-blocking eventfd.
            unsafe { libc::read(self.wake.as_raw_fd(), (&raw mut count).cast(), 8) };
            all.retain_mut(|w| !self.check(w));
            while let Ok(job) = todo.try_recv() {
                match job {
                    Job::Start(owner, tx) => {
                        let started = start_process();
                        if let Ok(process) = &started {
                            *owner.process.lock() = Some(Arc::clone(process));
                            all.push(Watched {
                                process: Arc::clone(process),
                                owner: Arc::downgrade(&owner),
                                kill_at: None,
                                closing: false,
                            });
                        }
                        let _ = tx.send(started);
                    }
                    Job::Close(p) => match all.iter_mut().find(|w| Arc::ptr_eq(&w.process, &p)) {
                        Some(w) => {
                            // The end of the messages. The plugin then closes in its own order.
                            let _ = p.socket.shutdown(std::net::Shutdown::Write);
                            w.kill_at = Some(Instant::now() + CLOSE_LIMIT);
                            w.closing = true;
                        }
                        None => {
                            self.closing.fetch_sub(1, AcqRel);
                        }
                    },
                }
            }
        }
    }

    /// Looks after one process. True when it is gone.
    fn check(&self, w: &mut Watched) -> bool {
        let p = &w.process;
        if let Some(how) = reap(p) {
            p.gone.store(true, Release);
            p.bury();
            if w.closing {
                self.closing.fetch_sub(1, AcqRel);
            } else if let Some(owner) = w.owner.upgrade() {
                let told = std::mem::take(&mut *p.end.lock());
                owner.failed(p, if told.is_empty() { how } else { told });
            }
            return true;
        }
        if let Some(at) = w.kill_at {
            if Instant::now() >= at {
                p.kill();
            }
        } else if let Some(late) = p.overdue() {
            if p.dumping() {
                // It crashed, and only its core dump is still being written. Replace it now.
                p.bury();
                w.kill_at = Some(Instant::now() + DUMP_LIMIT);
                if let Some(owner) = w.owner.upgrade() {
                    owner.failed(p, "crashed".into());
                }
            } else if late >= FREEZE {
                *p.end.lock() = "stopped responding".into();
                p.bury();
                p.kill();
            }
        }
        false
    }
}

/// How the process ended, once it has. Reaps it.
fn reap(p: &Process) -> Option<String> {
    let mut status = 0;
    // SAFETY: our own child, reaped only here.
    let r = unsafe { libc::waitpid(p.pid, &mut status, libc::WNOHANG) };
    if r < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
        // The mixer was started with SIGCHLD ignored, and the kernel reaped it.
        return Some("ended".into());
    }
    if r != p.pid {
        return None;
    }
    let status = std::process::ExitStatus::from_raw(status);
    Some(match status.signal() {
        Some(libc::SIGSEGV) => "crashed (segmentation fault)".into(),
        Some(libc::SIGABRT) => "crashed (abort)".into(),
        // Ended by its realtime limit, in an endless loop.
        Some(libc::SIGKILL | libc::SIGXCPU) if p.overdue().is_some() => "stopped responding".into(),
        Some(libc::SIGKILL | libc::SIGXCPU) => "was stopped by the system".into(),
        Some(s) => format!("crashed (signal {s})"),
        None => format!("quit by itself (code {})", status.code().unwrap_or(-1)),
    })
}

/// Watcher thread. `posix_spawn`, not `fork`: a fork makes every page of the mixer copy on
/// write, and the audio thread would pay for that in the middle of a set. So nothing here may
/// use `pre_exec`; the new process does the rest of its set-up itself.
fn start_process() -> std::io::Result<Arc<Process>> {
    let program = PROGRAM.get().ok_or(ErrorKind::NotFound)?;
    let (map, memory) = Map::create()?;
    let (socket, theirs) = UnixStream::pair()?;
    let child = Command::new(program)
        .arg0("bubbleton")
        .arg(HOST_ARG)
        .stdin(Stdio::from(OwnedFd::from(theirs)))
        .stdout(Stdio::from(memory))
        // Its own group: Ctrl-C in a terminal asks the mixer to quit, which then asks the plugins.
        .process_group(0)
        .spawn()?;
    let pid = child.id() as libc::pid_t;
    // SAFETY: a plain syscall on our own child.
    let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as libc::c_int;
    if pidfd < 0 {
        let e = std::io::Error::last_os_error();
        let mut child = child;
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    Ok(Arc::new(Process {
        pid,
        map,
        socket,
        writing: Mutex::new(()),
        calls: Mutex::default(),
        loaded: AtomicBool::new(false),
        // SAFETY: a new descriptor, ours alone.
        pidfd: unsafe { OwnedFd::from_raw_fd(pidfd) },
        dead: AtomicBool::new(false),
        end: Mutex::default(),
        gone: AtomicBool::new(false),
        sent: AtomicU32::new(0),
        sent_at: AtomicU64::new(0),
    }))
}
