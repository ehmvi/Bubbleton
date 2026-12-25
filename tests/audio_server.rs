#![cfg(target_os = "linux")]

//! Signal tests of the assembled program against a PRIVATE PipeWire server
//! (`tools/private-pipewire.sh`). Tests using the server are ignored by default and refuse to run unless the
//! environment names a private server and a private HOME, so they can never reach the user's
//! real audio server or devices.
//!
//! ```sh
//! D=<scratch>/pw; eval "$(tools/private-pipewire.sh start $D)"
//! export CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}
//! PW_DIR=$D HOME=<scratch>/home cargo test --test audio_server -- --ignored --test-threads=1
//! ```
//! (`PW_DIR` lets the restart test stop and start the private daemon. Without `CARGO_HOME`,
//! Cargo follows the private HOME, then downloads and compiles every dependency again.)
//!
//! A JACK client "Probe" stands in for the hardware: its `sine_1/2` outputs are flagged
//! physical (so Bubbleton sees a capture device "Probe") and carry a 997 Hz sine of known
//! amplitude; its `cap_1/2` inputs are flagged physical (a playback device "Probe") and record
//! what Bubbleton plays. `feed_1/2` (a second sine) and `mon_1/2` (a second recorder) are plain ports
//! for the null nodes of the private server. `midi_out` sends MIDI to Bubbleton's `midi_in`.
use bubbleton::audio::Backend;
use bubbleton::device::{DevKind, Device, Processor};
use bubbleton::engine::{EngineHandle, Meter, Slot, StripCfg};
use bubbleton::model::{AudioCfg, Entry, Input, Kind, Out, PluginDesc, Strip};
use bubbleton::ui::App;
use jack::{
    AsyncClient, AudioIn, AudioOut, Client, ClientOptions, Control, MidiOut, Port, PortFlags, PortSpec, ProcessHandler,
    ProcessScope, RawMidi,
};
use parking_lot::Mutex;
use std::alloc::{GlobalAlloc, Layout, System};
use std::any::Any;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------------------------
// Allocation counter for the audio thread (test j). A thread counts once `Spy::process` ran on it.

struct Counting;
static RT_ALLOCS: AtomicUsize = AtomicUsize::new(0);
static RT_FREES: AtomicUsize = AtomicUsize::new(0);
thread_local! { static RT: Cell<bool> = const { Cell::new(false) }; }

fn on_rt() -> bool {
    RT.try_with(Cell::get).unwrap_or(false)
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if on_rt() {
            RT_ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if on_rt() {
            RT_FREES.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        if on_rt() {
            RT_ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

// Exercise the real callback paths with no server or hardware.
#[test]
fn voice_capture_and_engine_exchange_do_not_allocate_or_free() {
    let v = bubbleton::builtin::voice::VoiceCleaner::new();
    v.prepare(8000., 257);
    v.start_learn();
    let tone = std::array::from_fn::<_, 257, _>(|i| 0.02 * (std::f32::consts::TAU * i as f32 / 64.).sin());
    let counts = || (RT_ALLOCS.load(Ordering::Relaxed), RT_FREES.load(Ordering::Relaxed));
    let before = counts();
    RT.set(true);
    for _ in 0..94 {
        let (mut l, mut r) = (tone, tone);
        v.process(&mut l, &mut r);
    }
    RT.set(false);
    assert!(v.poll_learn());
    assert!(!v.profile_tones().unwrap().is_empty());
    let (mut l, mut r) = (tone, tone);
    RT.set(true);
    v.process(&mut l, &mut r);
    RT.set(false);
    v.forget_noise();
    RT.set(true);
    v.process(&mut l, &mut r);
    RT.set(false);
    assert_eq!(counts(), before);
}

// ---------------------------------------------------------------------------------------------
/// Offline use of the callback allocation counter. No backend or server is opened.
#[test]
fn device_timing_parking_and_midi_wake_do_not_allocate() {
    let mut app = App::blank(bubbleton::model::Session::default());
    let mut rack = PluginDesc::rack();
    rack.chains.as_mut().unwrap()[0].plugins.push(util(0.0));
    let ch = &mut app.chans[0];
    ch.s.midi = Some(0);
    ch.s.plugins.push(rack);
    ch.live = bubbleton::device::load_chain(&ch.s.plugins, 48000.0, 128, &mut vec![]);
    app.rebuild_engine();
    let mut engine = app.engine.engine.lock();
    let counts = || (RT_ALLOCS.load(Ordering::Relaxed), RT_FREES.load(Ordering::Relaxed));
    let before = counts();
    RT.with(|rt| rt.set(true));
    engine.process(&[], &mut [], 1_440_128, &[]);
    let parked = app.chans[0].meter.parked.load(Ordering::Relaxed);
    engine.process(&[], &mut [], 128, &[[0x90, 60, 127]]);
    RT.with(|rt| rt.set(false));
    assert_eq!(counts(), before);
    assert!(parked && !app.chans[0].meter.parked.load(Ordering::Relaxed));
}

// Safety: never the real server.

fn guard() {
    let remote = std::env::var("PIPEWIRE_REMOTE").unwrap_or_default();
    let rt = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    let home = std::env::var("HOME").unwrap_or_default();
    assert!(
        remote.starts_with('/') && !remote.starts_with("/run/user/"),
        "PIPEWIRE_REMOTE must name the private server's socket, got {remote:?}"
    );
    assert!(
        !rt.starts_with("/run/user/"),
        "XDG_RUNTIME_DIR must be private, got {rt:?}"
    );
    assert!(
        home.contains("/tmp/") || home.contains("scratchpad"),
        "HOME must be a scratch folder, got {home:?}"
    );
    // Config, cache and Documents (presets, impulse responses) must all resolve inside HOME:
    // an inherited XDG_CONFIG_HOME would otherwise point them at the user's real folders.
    for p in [
        bubbleton::paths::config_dir(),
        bubbleton::paths::scan_cache_file(),
        bubbleton::paths::ir_dir(),
        bubbleton::paths::presets_dir(),
    ] {
        assert!(
            p.starts_with(&home),
            "{} is outside the private HOME {home}",
            p.display()
        );
    }
}

const FREQ: f64 = 997.0;
const FIX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/plugins");

// ---------------------------------------------------------------------------------------------
// The probe client.

/// An audio port with extra flags (physical, terminal), as a sound card's ports have.
struct Phys(PortFlags);
unsafe impl PortSpec for Phys {
    fn jack_port_type(&self) -> &str {
        "32 bit float mono audio"
    }
    fn jack_flags(&self) -> PortFlags {
        self.0 | PortFlags::IS_PHYSICAL | PortFlags::IS_TERMINAL
    }
    fn jack_buffer_size(&self) -> libc::c_ulong {
        0
    }
}

const REC_CAP: usize = 48000 * 4;
/// Recorded channels: cap_1, cap_2, mon_1, mon_2, cap_3, cap_4.
const NREC: usize = 6;

struct Sh {
    /// Amplitudes of sine_1..sine_4.
    amps: [AtomicU32; 4],
    amp2: AtomicU32,
    /// 0: sines; n > 0: sine_1..4 carry an impulse of their amplitude every n samples instead.
    pulse: AtomicU32,
    rec: AtomicBool,
    buf: Mutex<[Vec<f32>; NREC]>,
    /// Messages to send (output index, bytes, length 2 or 3).
    midi: Mutex<Vec<(usize, [u8; 3], usize)>>,
    cycles: AtomicU32,
    xruns: AtomicU32,
}

struct ProbeProc {
    sh: Arc<Sh>,
    sine: [Port<Phys>; 4],
    cap: [Port<Phys>; 4],
    feed: [Port<AudioOut>; 2],
    mon: [Port<AudioIn>; 2],
    midi: [Port<MidiOut>; 2],
    phase: f64,
    t: u64,
}

struct Notes(Arc<Sh>);
impl jack::NotificationHandler for Notes {
    fn xrun(&mut self, _: &Client) -> Control {
        self.0.xruns.fetch_add(1, Ordering::Relaxed);
        Control::Continue
    }
}

impl ProcessHandler for ProbeProc {
    fn process(&mut self, c: &Client, ps: &ProcessScope) -> Control {
        let n = ps.n_frames();
        let f = n as usize;
        let sr = c.sample_rate() as f64;
        let a: [f32; 4] = std::array::from_fn(|k| f32::from_bits(self.sh.amps[k].load(Ordering::Relaxed)));
        let a2 = f32::from_bits(self.sh.amp2.load(Ordering::Relaxed));
        let pulse = self.sh.pulse.load(Ordering::Relaxed) as u64;
        let step = std::f64::consts::TAU * FREQ / sr;
        // SAFETY: our own ports' buffers for this cycle, `f` samples each.
        let sl = |p: &Port<Phys>| unsafe { std::slice::from_raw_parts_mut(p.buffer(n) as *mut f32, f) };
        let s: [&mut [f32]; 4] = [
            sl(&self.sine[0]),
            sl(&self.sine[1]),
            sl(&self.sine[2]),
            sl(&self.sine[3]),
        ];
        let (f0, f1) = {
            let [x, y] = &mut self.feed;
            (x.as_mut_slice(ps), y.as_mut_slice(ps))
        };
        for i in 0..f {
            let w = (self.phase + step * i as f64).sin() as f32;
            let v = if pulse > 0 {
                if (self.t + i as u64).is_multiple_of(pulse) {
                    1.0
                } else {
                    0.0
                }
            } else {
                w
            };
            for k in 0..4 {
                s[k][i] = v * a[k];
            }
            f0[i] = w * a2;
            f1[i] = w * a2;
        }
        self.t += f as u64;
        self.phase = (self.phase + step * f as f64) % std::f64::consts::TAU;
        if self.sh.rec.load(Ordering::Relaxed)
            && let Some(mut b) = self.sh.buf.try_lock()
        {
            let ins: [&[f32]; NREC] = [
                unsafe { std::slice::from_raw_parts(self.cap[0].buffer(n) as *const f32, f) },
                unsafe { std::slice::from_raw_parts(self.cap[1].buffer(n) as *const f32, f) },
                self.mon[0].as_slice(ps),
                self.mon[1].as_slice(ps),
                unsafe { std::slice::from_raw_parts(self.cap[2].buffer(n) as *const f32, f) },
                unsafe { std::slice::from_raw_parts(self.cap[3].buffer(n) as *const f32, f) },
            ];
            for (v, s) in b.iter_mut().zip(ins) {
                let room = REC_CAP - v.len();
                v.extend_from_slice(&s[..f.min(room)]);
            }
        }
        let [m0, m1] = &mut self.midi;
        let mut w = [m0.writer(ps), m1.writer(ps)];
        if let Some(mut q) = self.sh.midi.try_lock() {
            for (o, m, n) in q.drain(..) {
                let _ = w[o].write(&RawMidi {
                    time: 0,
                    bytes: &m[..n],
                });
            }
        }
        self.sh.cycles.fetch_add(1, Ordering::Relaxed);
        Control::Continue
    }
}

struct Probe {
    ac: AsyncClient<Notes, ProbeProc>,
    sh: Arc<Sh>,
}

impl Probe {
    fn new() -> Probe {
        let (c, _) = Client::new("Probe", ClientOptions::NO_START_SERVER).expect("private server reachable");
        let sine = std::array::from_fn(|k| {
            c.register_port(&format!("sine_{}", k + 1), Phys(PortFlags::IS_OUTPUT))
                .unwrap()
        });
        let cap = std::array::from_fn(|k| {
            c.register_port(&format!("cap_{}", k + 1), Phys(PortFlags::IS_INPUT))
                .unwrap()
        });
        let feed = [
            c.register_port("feed_1", AudioOut::default()).unwrap(),
            c.register_port("feed_2", AudioOut::default()).unwrap(),
        ];
        let mon = [
            c.register_port("mon_1", AudioIn::default()).unwrap(),
            c.register_port("mon_2", AudioIn::default()).unwrap(),
        ];
        let midi = [
            c.register_port("midi_out", MidiOut::default()).unwrap(),
            c.register_port("midi_out2", MidiOut::default()).unwrap(),
        ];
        let sh = Arc::new(Sh {
            amps: [
                AtomicU32::new(0.25f32.to_bits()),
                AtomicU32::new(0.25f32.to_bits()),
                AtomicU32::new(0),
                AtomicU32::new(0),
            ],
            amp2: AtomicU32::new(0f32.to_bits()),
            pulse: AtomicU32::new(0),
            rec: AtomicBool::new(false),
            buf: Mutex::new(std::array::from_fn(|_| Vec::with_capacity(REC_CAP))),
            midi: Mutex::new(Vec::with_capacity(64)),
            cycles: AtomicU32::new(0),
            xruns: AtomicU32::new(0),
        });
        let ac = c
            .activate_async(
                Notes(sh.clone()),
                ProbeProc {
                    sh: sh.clone(),
                    sine,
                    cap,
                    feed,
                    mon,
                    midi,
                    phase: 0.0,
                    t: 0,
                },
            )
            .unwrap();
        let p = Probe { ac, sh };
        let t0 = Instant::now();
        while p.sh.cycles.load(Ordering::Relaxed) < 3 && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            p.sh.cycles.load(Ordering::Relaxed) >= 3,
            "the private graph does not run"
        );
        p
    }

    fn amp(&self, a: f32) {
        self.amps([a, a, 0.0, 0.0]);
    }
    fn amps(&self, a: [f32; 4]) {
        for (c, v) in self.sh.amps.iter().zip(a) {
            c.store(v.to_bits(), Ordering::Relaxed);
        }
    }
    fn pulse(&self, every: u32) {
        self.sh.pulse.store(every, Ordering::Relaxed);
    }
    fn amp2(&self, a: f32) {
        self.sh.amp2.store(a.to_bits(), Ordering::Relaxed);
    }
    fn connect(&self, a: &str, b: &str) {
        self.ac
            .as_client()
            .connect_ports_by_name(a, b)
            .unwrap_or_else(|e| panic!("connect {a} -> {b}: {e:?}"));
    }
    fn send_midi(&self, m: [u8; 3]) {
        self.sh.midi.lock().push((0, m, 3));
    }
    fn send_midi_on(&self, out: usize, m: [u8; 3]) {
        self.sh.midi.lock().push((out, m, 3));
    }
    fn send_midi2(&self, st: u8, d1: u8) {
        self.sh.midi.lock().push((0, [st, d1, 0], 2));
    }
    fn ports(&self, pat: &str) -> Vec<String> {
        self.ac.as_client().ports(Some(pat), None, PortFlags::empty())
    }
}

/// Levels of one recording: RMS and peak of cap_1, cap_2, mon_1, mon_2, cap_3, cap_4.
#[derive(Debug, Clone, Copy)]
struct Lv {
    rms: [f64; NREC],
    peak: [f64; NREC],
    finite: bool,
    n: usize,
}

fn db(x: f64) -> f64 {
    20.0 * x.max(1e-12).log10()
}

/// RMS of the probe sine at amplitude `a`.
fn sine_rms(a: f32) -> f64 {
    a as f64 / 2f64.sqrt()
}

/// Calls `tick` every 20 ms for `ms`.
fn run(tick: &mut dyn FnMut(), ms: u64) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(ms) {
        tick();
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Lets changes settle (`settle` ms), then records `ms` and returns the raw recording.
fn record(p: &Probe, tick: &mut dyn FnMut(), settle: u64, ms: u64) -> [Vec<f32>; NREC] {
    run(tick, settle);
    {
        let mut b = p.sh.buf.lock();
        for v in b.iter_mut() {
            v.clear();
        }
    }
    p.sh.rec.store(true, Ordering::Relaxed);
    run(tick, ms);
    p.sh.rec.store(false, Ordering::Relaxed);
    p.sh.buf.lock().clone()
}

/// Lets changes settle (`settle` ms), then records `ms` and measures.
fn measure(p: &Probe, tick: &mut dyn FnMut(), settle: u64, ms: u64) -> Lv {
    levels(&record(p, tick, settle, ms))
}

fn levels(b: &[Vec<f32>; NREC]) -> Lv {
    let mut lv = Lv {
        rms: [0.0; NREC],
        peak: [0.0; NREC],
        finite: true,
        n: b[0].len(),
    };
    for (k, v) in b.iter().enumerate() {
        let n = v.len().max(1) as f64;
        lv.rms[k] = (v.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>() / n).sqrt();
        lv.peak[k] = v.iter().fold(0.0f64, |m, &x| m.max((x as f64).abs()));
        lv.finite &= v.iter().all(|x| x.is_finite());
    }
    lv
}

fn near_db(got: f64, want: f64, tol: f64, what: &str) {
    let (g, w) = (db(got), db(want));
    eprintln!("{what}: {g:.3} dB (want {w:.3} dB)");
    assert!((g - w).abs() <= tol, "{what}: got {g:.3} dB, want {w:.3} dB");
}

fn silent(x: f64, what: &str) {
    eprintln!("{what}: {:.1} dB (want silence)", db(x));
    assert!(db(x) < -100.0, "{what}: {:.1} dB is not silence", db(x));
}

// ---------------------------------------------------------------------------------------------
// Sessions and the real App.

fn track(name: &str, n_returns: usize) -> Strip {
    Strip::new(Kind::Track, name, 1, n_returns)
}

fn master() -> Strip {
    Strip::new(Kind::Master, "Master", 0, 0)
}

fn probe_cfg() -> AudioCfg {
    AudioCfg {
        asio: false,
        asio_driver: String::new(),
        wasapi_in: "Probe".into(),
        wasapi_out: "Probe".into(),
        sr: 0,
        block: 0,
    }
}

fn plugin(path: &str) -> PluginDesc {
    PluginDesc {
        uid: 0,
        path: path.into(),
        cid: String::new(),
        name: String::new(),
        enabled: true,
        state: String::new(),
        chains: None,
        sidechain: None,
        folded: false,
    }
}

/// Writes a session with `strips` and starts the real `ui::App` on it (no window), ticking
/// until plugins are loaded and audio runs.
fn start_app(strips: Vec<Strip>, cfg: AudioCfg, midi_in: Vec<String>) -> App {
    let (mut s, _) = bubbleton::persist::load_session_from(std::path::Path::new("/nonexistent/session.json"));
    s.strips = strips;
    s.audio = cfg;
    // A non-empty catalogue: no plugin scan at start.
    s.plugins = vec![Entry {
        name: "x".into(),
        path: "builtin:utility".into(),
        cid: String::new(),
        vst3: false,
    }];
    s.plugin_dirs = Vec::new();
    s.midi_in = midi_in;
    s.autostart_set = true;
    s.seen_version = bubbleton::model::VERSION.into();
    bubbleton::persist::save_session(&s).expect("session written");
    let mut app = App::new();
    let t0 = Instant::now();
    while (app.audio.is_none() || app.loading) && t0.elapsed() < Duration::from_secs(30) {
        app.tick();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(app.audio.is_some(), "audio did not start: status {:?}", app.status);
    eprintln!(
        "info: {:?}  status: {:?}",
        app.audio.as_ref().unwrap().info(),
        app.status
    );
    app
}

fn edit(app: &mut App, f: impl FnOnce(&mut App)) {
    f(app);
    app.need_sync = true;
}

fn stop_app(mut app: App) {
    app.shutdown();
    drop(app);
}

// ---------------------------------------------------------------------------------------------
// a. fader, pan, mute, solo

#[test]
#[ignore]
fn a_track_levels() {
    guard();
    let p = Probe::new();
    let mut t2 = track("T2", 0);
    t2.active = false;
    t2.vol = -20.0;
    let mut app = start_app(vec![track("T1", 0), t2, master()], probe_cfg(), vec![]);
    let inp = sine_rms(0.25);
    let mut tick = || app.tick();
    let lv = measure(&p, &mut tick, 300, 400);
    eprintln!("samples recorded: {}", lv.n);
    assert!(lv.n > 10000);
    near_db(lv.rms[0], inp, 0.02, "a1 0 dB centre L");
    near_db(lv.rms[1], inp, 0.02, "a1 0 dB centre R");

    edit(&mut app, |a| a.chans[0].s.vol = -6.0);
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    near_db(lv.rms[0], inp * 10f64.powf(-6.0 / 20.0), 0.02, "a2 -6 dB fader L");
    near_db(lv.rms[1], inp * 10f64.powf(-6.0 / 20.0), 0.02, "a2 -6 dB fader R");

    edit(&mut app, |a| {
        a.chans[0].s.vol = 0.0;
        a.chans[0].s.pan = -1.0;
    });
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    near_db(lv.rms[0], inp, 0.02, "a3 hard left L");
    silent(lv.rms[1], "a3 hard left R");

    // Half left: gL = min(1, sqrt2 cos(pi/8)) = 1, gR = sqrt2 sin(pi/8) = 0.5412 (-5.33 dB).
    edit(&mut app, |a| a.chans[0].s.pan = -0.5);
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    let gr = (2f64.sqrt() * (std::f64::consts::PI / 8.0).sin()).min(1.0);
    near_db(lv.rms[0], inp, 0.02, "a4 pan -0.5 L");
    near_db(lv.rms[1], inp * gr, 0.02, "a4 pan -0.5 R");

    edit(&mut app, |a| {
        a.chans[0].s.pan = 0.0;
        a.chans[0].s.active = false;
    });
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    silent(lv.rms[0], "a5 inactive L");
    silent(lv.rms[1], "a5 inactive R");

    // T1 on again; T2 on and soloed at -20 dB: only T2 is heard.
    edit(&mut app, |a| {
        a.chans[0].s.active = true;
        a.chans[1].s.active = true;
        a.chans[1].s.solo = true;
    });
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    near_db(lv.rms[0], inp * 0.1, 0.02, "a6 other track soloed: only T2 (-20 dB) L");
    near_db(lv.rms[1], inp * 0.1, 0.02, "a6 other track soloed: only T2 (-20 dB) R");
    stop_app(app);
}

// ---------------------------------------------------------------------------------------------
// b. send to a return

#[test]
#[ignore]
fn b_send_and_direct() {
    guard();
    let p = Probe::new();
    let mut t = track("T1", 1);
    t.sends = vec![0.0];
    let ret = Strip::new(Kind::Return, "A", 2, 0);
    let mut app = start_app(vec![t, ret, master()], probe_cfg(), vec![]);
    let inp = sine_rms(0.25);
    let lv = measure(&p, &mut || app.tick(), 300, 400);
    // Direct path + post-fader send path through Return A, both at unity and in phase: x2.
    near_db(lv.rms[0], inp * 2.0, 0.02, "b1 direct + send L");
    near_db(lv.rms[1], inp * 2.0, 0.02, "b1 direct + send R");
    // Send only (track to "Sends only"): x1.
    edit(&mut app, |a| a.chans[0].s.out = Out::SendsOnly);
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    near_db(lv.rms[0], inp, 0.02, "b2 send only L");
    // Post-fader send follows the fader: -6 dB fader, send only -> -6 dB.
    edit(&mut app, |a| a.chans[0].s.vol = -6.0);
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    near_db(
        lv.rms[0],
        inp * 10f64.powf(-6.0 / 20.0),
        0.02,
        "b3 post-fader send at -6 dB fader L",
    );
    // Pre-fader return: the fader no longer changes the send.
    edit(&mut app, |a| a.chans[1].s.pre = true);
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    near_db(lv.rms[0], inp, 0.02, "b4 pre-fader return L");
    stop_app(app);
}

// ---------------------------------------------------------------------------------------------
// c. Limiter on the Master, Utility -12 dB

fn f32hex(v: &[f32]) -> String {
    bubbleton::model::hex_encode(&v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>())
}

#[test]
#[ignore]
fn c_limiter_and_utility() {
    guard();
    let p = Probe::new();
    p.amp(0.9);
    let mut t = track("T1", 0);
    t.vol = 6.0; // 0.9 * 2 = 1.8 peak into the Master
    let mut m = master();
    m.plugins
        .push(PluginDesc::builtin(bubbleton::model::BUILTIN_LIMITER, "Limiter"));
    let mut app = start_app(vec![t, m], probe_cfg(), vec![]);
    let lv = measure(&p, &mut || app.tick(), 500, 600);
    let ceil = 10f64.powf(-0.3 / 20.0);
    eprintln!(
        "c1 limiter: peak L {:.5} R {:.5}, ceiling {ceil:.5} (input peak 1.796)",
        lv.peak[0], lv.peak[1]
    );
    assert!(
        lv.peak[0] <= ceil + 1e-4 && lv.peak[1] <= ceil + 1e-4,
        "limiter output above ceiling"
    );
    assert!(lv.peak[0] > 0.5, "limiter output too low");
    stop_app(app);

    p.amp(0.25);
    let mut t = track("T1", 0);
    t.plugins.push(util(-12.0));
    let mut app = start_app(vec![t, master()], probe_cfg(), vec![]);
    let lv = measure(&p, &mut || app.tick(), 300, 400);
    near_db(
        lv.rms[0],
        sine_rms(0.25) * 10f64.powf(-12.0 / 20.0),
        0.02,
        "c2 Utility -12 dB L",
    );
    near_db(
        lv.rms[1],
        sine_rms(0.25) * 10f64.powf(-12.0 / 20.0),
        0.02,
        "c2 Utility -12 dB R",
    );
    // Device off: dry.
    edit(&mut app, |a| a.chans[0].s.plugins[0].enabled = false);
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    near_db(lv.rms[0], sine_rms(0.25), 0.02, "c3 Utility off L");
    stop_app(app);
}

// ---------------------------------------------------------------------------------------------
// d. VST3 and VST2 effects

fn plugin_check(p: &Probe, path: &str, what: &str) {
    // A hot input (peak 2.0 = +6 dBFS) so the compressor's default threshold (0 dB) is crossed.
    p.amp(2.0);
    let mut t = track("T1", 0);
    t.plugins.push(plugin(path));
    let mut app = start_app(vec![t, master()], probe_cfg(), vec![]);
    let st = app.status.clone();
    assert!(
        matches!(app.chans[0].live.first(), Some(bubbleton::device::Live::Dev(_))),
        "{what} did not load: status {st:?}"
    );
    let on = measure(p, &mut || app.tick(), 800, 600);
    let dry = sine_rms(2.0);
    eprintln!(
        "{what} on: L {:.3} dB R {:.3} dB (dry {:.3} dB), finite {}",
        db(on.rms[0]),
        db(on.rms[1]),
        db(dry),
        on.finite
    );
    assert!(on.finite, "{what}: non-finite output");
    assert!(db(on.rms[0]) > -40.0, "{what}: silent");
    assert!(
        (db(on.rms[0]) - db(dry)).abs() > 0.5,
        "{what}: on does not differ from dry"
    );
    edit(&mut app, |a| a.chans[0].s.plugins[0].enabled = false);
    let off = measure(p, &mut || app.tick(), 200, 400);
    near_db(off.rms[0], dry, 0.02, &format!("{what} off = dry L"));
    near_db(off.rms[1], dry, 0.02, &format!("{what} off = dry R"));
    stop_app(app);
    p.amp(0.25);
}

#[test]
#[ignore]
fn d_vst3_effect() {
    guard();
    let p = Probe::new();
    plugin_check(
        &p,
        &format!("{FIX}/zam-plugins/lib/vst3/ZamComp.vst3"),
        "d1 VST3 ZamComp",
    );
}

#[test]
#[ignore]
fn d_vst2_effect() {
    guard();
    let p = Probe::new();
    plugin_check(
        &p,
        &format!("{FIX}/zam-plugins/lib/vst/ZamComp-vst.so"),
        "d2 VST2 ZamComp",
    );
}

// ---------------------------------------------------------------------------------------------
// e. MIDI track with Dexed

#[test]
#[ignore]
fn e_midi_dexed() {
    guard();
    let p = Probe::new();
    p.amp(0.0);
    let mut t = track("Synth", 0);
    t.midi = Some(0);
    t.input = Input::None;
    t.plugins.push(plugin(&format!("{FIX}/dexed/lib/vst3/Dexed.vst3")));
    let mut app = start_app(vec![t, master()], probe_cfg(), vec!["Probe:midi_out".into()]);
    assert!(
        matches!(app.chans[0].live.first(), Some(bubbleton::device::Live::Dev(_))),
        "Dexed did not load: {:?}",
        app.status
    );
    let conns = p.ports("^Bubbleton:midi_in$");
    eprintln!("midi_in exists: {conns:?}; status {:?}", app.status);
    let quiet = measure(&p, &mut || app.tick(), 300, 300);
    eprintln!("e0 before note: {:.1} dB", db(quiet.rms[0]));
    p.send_midi([0x90, 60, 100]);
    let on = measure(&p, &mut || app.tick(), 150, 500);
    eprintln!(
        "e1 note on: L {:.1} dB R {:.1} dB, finite {}",
        db(on.rms[0]),
        db(on.rms[1]),
        on.finite
    );
    assert!(on.finite && db(on.rms[0]) > -50.0, "no sound after note-on");
    p.send_midi([0x80, 60, 0]);
    let off = measure(&p, &mut || app.tick(), 1500, 500);
    eprintln!("e2 1.5 s after note off: {:.1} dB", db(off.rms[0]));
    assert!(db(off.rms[0]) < db(on.rms[0]) - 40.0, "note-off did not end the note");
    // A 2-byte Program Change (and Channel Pressure) reaches Dexed without
    // harm; the next note still sounds.
    p.send_midi2(0xC0, 5);
    p.send_midi2(0xD0, 64);
    run(&mut || app.tick(), 300);
    p.send_midi([0x90, 64, 100]);
    let on2 = measure(&p, &mut || app.tick(), 150, 500);
    eprintln!(
        "e3 note after program change 5: {:.1} dB, finite {}",
        db(on2.rms[0]),
        on2.finite
    );
    assert!(on2.finite && db(on2.rms[0]) > -50.0, "no sound after program change");
    p.send_midi([0x80, 64, 0]);
    run(&mut || app.tick(), 300);
    stop_app(app);
}

/// Records what a MIDI track's device is given.
struct MidiSpy(Mutex<Vec<[u8; 3]>>);
impl Processor for MidiSpy {
    fn prepare(&self, _: f64, _: usize) {}
    fn process(&self, _: &mut [f32], _: &mut [f32]) {}
    fn midi(&self, ev: &[[u8; 3]]) {
        // Test code: a short lock and a push within the reserved capacity.
        if let Some(mut v) = self.0.try_lock() {
            for e in ev {
                if v.len() < v.capacity() {
                    v.push(*e);
                }
            }
        }
    }
    fn state(&self) -> Vec<u8> {
        Vec::new()
    }
    fn set_state(&self, _: &[u8]) {}
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
#[ignore]
fn e_midi_two_byte_messages() {
    guard();
    let p = Probe::new();
    let h = EngineHandle::new();
    let mut b = Backend::start(&probe_cfg(), h.clone(), bubbleton::midi::Shared::new()).expect("backend");
    assert!(b.set_midi_inputs(&["Probe:midi_out".into()]).is_empty());
    let spy = Arc::new(Device {
        path: "spy".into(),
        cid: String::new(),
        name: "MidiSpy".into(),
        kind: DevKind::Vst3,
        enabled: AtomicBool::new(true),
        busy_ns: Default::default(),
        invalid: Default::default(),
        imp: Box::new(MidiSpy(Mutex::new(Vec::with_capacity(64)))),
    });
    let base = StripCfg {
        id: 1,
        kind: Kind::Track,
        parent: 0,
        input: Input::None,
        in_ports: b.ports("", true),
        out: Out::Master,
        out_ports: b.ports("", false),
        vol: 0.0,
        pan: 0.0,
        sends: vec![],
        active: true,
        solo: false,
        pre: false,
        midi: Some(0),
        slots: vec![Slot::Dev(spy.clone())],
        meter: Arc::new(Meter::default()),
    };
    let m = StripCfg {
        id: 2,
        kind: Kind::Master,
        input: Input::None,
        out: Out::Ext(Input::Stereo(0)),
        midi: None,
        slots: vec![],
        meter: Arc::new(Meter::default()),
        ..base
    };
    let track = StripCfg {
        id: 1,
        kind: Kind::Track,
        parent: 0,
        input: Input::None,
        in_ports: b.ports("", true),
        out: Out::Master,
        out_ports: b.ports("", false),
        vol: 0.0,
        pan: 0.0,
        sends: vec![],
        active: true,
        solo: false,
        pre: false,
        midi: Some(0),
        slots: vec![Slot::Dev(spy.clone())],
        meter: Arc::new(Meter::default()),
    };
    h.rebuild(vec![track, m], b.info().sr, b.info().block);
    std::thread::sleep(Duration::from_millis(200));
    p.send_midi2(0xC2, 7);
    p.send_midi2(0xD2, 99);
    p.send_midi([0x92, 60, 1]);
    std::thread::sleep(Duration::from_millis(300));
    let got = spy.imp.as_any().downcast_ref::<MidiSpy>().unwrap().0.lock().clone();
    eprintln!("e4 events given to the MIDI track's device: {got:02X?}");
    assert_eq!(got, vec![[0xC2, 7, 0], [0xD2, 99, 0], [0x92, 60, 1]]);
}

// ---------------------------------------------------------------------------------------------
// Rate and block requests through the client, not the environment.

#[test]
#[ignore]
fn k_rate_and_block_requests() {
    guard();
    let _p = Probe::new();
    let mut rows = Vec::new();
    for (sr, block) in [(44100u32, 512usize), (96000, 128), (48000, 1024), (48000, 64), (0, 0)] {
        let mut cfg = probe_cfg();
        cfg.sr = sr;
        cfg.block = block;
        let t0 = Instant::now();
        let b = Backend::start(&cfg, EngineHandle::new(), bubbleton::midi::Shared::new()).expect("backend");
        let i = b.info().clone();
        let ms = t0.elapsed().as_millis();
        eprintln!(
            "k requested {sr} Hz / {block} -> Info {} Hz / {} smp, latency {:.2} ms (start took {ms} ms)",
            i.sr, i.block, i.latency_ms
        );
        assert!(
            std::env::var_os("PIPEWIRE_QUANTUM").is_none(),
            "process environment changed"
        );
        rows.push((sr, block, i.sr as u32, i.block));
        drop(b);
        std::thread::sleep(Duration::from_millis(300));
    }
    for (sr, block, got_sr, got_block) in rows {
        if sr != 0 {
            assert_eq!((got_sr, got_block), (sr, block), "request {sr}/{block}");
        } else {
            assert_eq!(
                (got_sr, got_block),
                (48000, 256),
                "server defaults once nothing is forced"
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// f. per-strip input and output devices

#[test]
#[ignore]
fn f_strip_devices() {
    guard();
    let p = Probe::new();
    // The second sine goes into the null source "Test Source 2"; its monitor ports are what a
    // strip with "Audio From: Test Source 2" reads. "Test Sink 2"'s monitor is recorded on mon_*.
    p.connect("Probe:feed_1", "Test Source 2:playback_FL");
    p.connect("Probe:feed_2", "Test Source 2:playback_FR");
    p.connect("Test Sink 2:monitor_FL", "Probe:mon_1");
    p.connect("Test Sink 2:monitor_FR", "Probe:mon_2");
    let mut a = track("From S2", 0);
    a.in_dev = "Test Source 2".into();
    let mut b = track("To K2", 0);
    b.out = Out::Ext(Input::Stereo(0));
    b.out_dev = "Test Sink 2".into();
    b.active = false;
    let mut app = start_app(vec![a, b, master()], probe_cfg(), vec![]);
    eprintln!("Bubbleton ports: {:?}", p.ports("^Bubbleton:"));
    // Main sine off, second sine on: only the strip reading Test Source 2 plays, to the Master.
    p.amp(0.0);
    p.amp2(0.25);
    let lv = measure(&p, &mut || app.tick(), 400, 400);
    near_db(
        lv.rms[0],
        sine_rms(0.25),
        0.05,
        "f1 input from Test Source 2 -> main out L",
    );
    near_db(
        lv.rms[1],
        sine_rms(0.25),
        0.05,
        "f1 input from Test Source 2 -> main out R",
    );
    silent(lv.rms[2], "f1 Test Sink 2 while its strip is off");
    // Main sine on, strip A off, strip B on: signal on Test Sink 2 only.
    p.amp(0.25);
    p.amp2(0.0);
    edit(&mut app, |a| {
        a.chans[0].s.active = false;
        a.chans[1].s.active = true;
    });
    let lv = measure(&p, &mut || app.tick(), 300, 400);
    near_db(lv.rms[2], sine_rms(0.25), 0.05, "f2 strip to Test Sink 2 L");
    near_db(lv.rms[3], sine_rms(0.25), 0.05, "f2 strip to Test Sink 2 R");
    silent(lv.rms[0], "f2 main out L");
    silent(lv.rms[1], "f2 main out R");
    stop_app(app);
}

// ---------------------------------------------------------------------------------------------
// g. devices_changed, h. missing output

fn pw_tool(args: &[&str]) -> String {
    let bin = std::env::var("PW_BIN").expect("PW_BIN (from private-pipewire.sh env)");
    let o = std::process::Command::new(format!("{bin}/{}", args[0]))
        .args(&args[1..])
        .output()
        .expect("pw tool runs");
    String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)
}

#[test]
#[ignore]
fn g_devices_changed() {
    guard();
    let _p = Probe::new();
    let mut b = Backend::start(&probe_cfg(), EngineHandle::new(), bubbleton::midi::Shared::new()).expect("backend");
    std::thread::sleep(Duration::from_millis(400));
    let first = b.devices_changed();
    eprintln!("g0 after start: {first}");
    // Bubbleton's own registrations: an extra input group.
    b.set_extra(&[("Test Source 2".into(), true)]);
    std::thread::sleep(Duration::from_millis(400));
    let own = b.devices_changed();
    eprintln!("g1 after own extra group: {own}");
    let out = pw_tool(&[
        "pw-cli",
        "create-node",
        "adapter",
        "{ factory.name=support.null-audio-sink node.name=\"Late Sink\" media.class=Audio/Sink audio.position=[FL FR] object.linger=true adapter.auto-port-config={ mode=dsp monitor=false control=false position=preserve } }",
    ]);
    eprintln!("pw-cli: {}", out.trim());
    let t0 = Instant::now();
    let mut seen = 0;
    while t0.elapsed() < Duration::from_millis(1500) {
        if b.devices_changed() {
            seen += 1;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    eprintln!(
        "g2 new node: devices_changed true {seen} time(s); listed: {:?}",
        bubbleton::audio::all_sources(false)
    );
    let id = out.split_whitespace().find_map(|w| w.parse::<u32>().ok());
    if let Some(id) = id {
        pw_tool(&["pw-cli", "destroy", &id.to_string()]);
    }
    drop(b);
    assert!(!own, "own ports set devices_changed");
    assert_eq!(seen, 1, "a new node must set devices_changed exactly once");
}

#[test]
#[ignore]
fn h_missing_output_falls_back() {
    guard();
    let _p = Probe::new();
    let mut cfg = probe_cfg();
    cfg.wasapi_out = "No Such Device".into();
    let b = Backend::start(&cfg, EngineHandle::new(), bubbleton::midi::Shared::new()).expect("falls back");
    let devs = bubbleton::audio::devices(false);
    eprintln!("h playback devices {devs:?}; out_name {:?}", b.info().out_name);
    assert_eq!(b.info().out_name, devs[0].name);
    assert!(b.info().out_ch == devs[0].channels);
}

// ---------------------------------------------------------------------------------------------
// j. CPU with 8 ZamComp tracks; no allocation in the audio callback

struct Spy;
impl Processor for Spy {
    fn prepare(&self, _: f64, _: usize) {}
    fn process(&self, _: &mut [f32], _: &mut [f32]) {
        RT.with(|c| c.set(true));
    }
    fn state(&self) -> Vec<u8> {
        Vec::new()
    }
    fn set_state(&self, _: &[u8]) {}
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
#[ignore]
fn j_cpu_and_no_alloc() {
    guard();
    let p = Probe::new();
    let h = EngineHandle::new();
    let b = Backend::start(&probe_cfg(), h.clone(), bubbleton::midi::Shared::new()).expect("backend");
    let (sr, block) = (b.info().sr, b.info().block);
    let zc = format!("{FIX}/zam-plugins/lib/vst3/ZamComp.vst3");
    let mut cfgs = Vec::new();
    for i in 0..8 {
        let d = bubbleton::device::load(&plugin(&zc), sr, block).expect("ZamComp loads");
        cfgs.push(StripCfg {
            id: i + 1,
            kind: Kind::Track,
            parent: 0,
            input: Input::Stereo(0),
            in_ports: b.ports("", true),
            out: Out::Master,
            out_ports: b.ports("", false),
            vol: -18.0,
            pan: 0.0,
            sends: vec![],
            active: true,
            solo: false,
            pre: false,
            midi: None,
            slots: vec![Slot::Dev(d)],
            meter: Arc::new(Meter::default()),
        });
    }
    let spy = Arc::new(Device {
        path: "spy".into(),
        cid: String::new(),
        name: "Spy".into(),
        kind: DevKind::Utility,
        enabled: AtomicBool::new(true),
        busy_ns: Default::default(),
        invalid: Default::default(),
        imp: Box::new(Spy),
    });
    cfgs.push(StripCfg {
        id: 100,
        kind: Kind::Master,
        parent: 0,
        input: Input::None,
        in_ports: b.ports("", true),
        out: Out::Ext(Input::Stereo(0)),
        out_ports: b.ports("", false),
        vol: 0.0,
        pan: 0.0,
        sends: vec![],
        active: true,
        solo: false,
        pre: false,
        midi: None,
        slots: vec![Slot::Dev(spy)],
        meter: Arc::new(Meter::default()),
    });
    h.rebuild(cfgs, sr, block);
    std::thread::sleep(Duration::from_millis(300));
    let (a0, f0) = (RT_ALLOCS.load(Ordering::Relaxed), RT_FREES.load(Ordering::Relaxed));
    let lv = measure(&p, &mut || {}, 0, 3000);
    let (a1, f1) = (RT_ALLOCS.load(Ordering::Relaxed), RT_FREES.load(Ordering::Relaxed));
    let cpu = h.cpu.get();
    eprintln!(
        "j sr {sr} block {block}: cpu {cpu:.4}; output {:.1} dB, finite {}",
        db(lv.rms[0]),
        lv.finite
    );
    eprintln!(
        "j allocations on the audio thread in 3 s: {} allocs/reallocs, {} frees (before window: {a0}/{f0})",
        a1 - a0,
        f1 - f0
    );
    assert!(lv.finite && db(lv.rms[0]) > -60.0);
    assert!(cpu > 0.0 && cpu < 0.5, "cpu {cpu}");
    assert_eq!(a1 - a0, 0, "audio thread allocated");
    assert_eq!(f1 - f0, 0, "audio thread freed");
    drop(b);
}

// ---------------------------------------------------------------------------------------------
// i. another program forces a buffer size: audio plays on

/// Counts as "the audio thread", and notes the prepares and the largest block.
#[derive(Default)]
struct Watch {
    prepared: AtomicUsize,
    largest: AtomicUsize,
}
impl Processor for Watch {
    fn prepare(&self, _: f64, _: usize) {
        self.prepared.fetch_add(1, Ordering::Relaxed);
    }
    fn process(&self, l: &mut [f32], _: &mut [f32]) {
        RT.with(|c| c.set(true));
        self.largest.fetch_max(l.len(), Ordering::Relaxed);
    }
    fn state(&self) -> Vec<u8> {
        Vec::new()
    }
    fn set_state(&self, _: &[u8]) {}
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// A client that records Bubbleton's first output while its flag is set. Unlike the Probe it feeds
/// nothing back, so the graph gives it every sample in the cycle it is made, at any buffer size.
#[allow(clippy::type_complexity)]
fn tape() -> (Box<dyn Any>, Arc<Mutex<Vec<f32>>>, Arc<AtomicBool>) {
    let (c, _) = Client::new("Tape", ClientOptions::NO_START_SERVER).expect("private server reachable");
    let port = c.register_port("in", AudioIn::default()).unwrap();
    let sound = Arc::new(Mutex::new(Vec::with_capacity(REC_CAP)));
    let on = Arc::new(AtomicBool::new(false));
    let (s, o) = (sound.clone(), on.clone());
    let ac = c
        .activate_async(
            (),
            jack::contrib::ClosureProcessHandler::new(move |_: &Client, ps: &ProcessScope| {
                if o.load(Ordering::Relaxed) {
                    let mut s = s.lock();
                    let room = REC_CAP - s.len();
                    let x = port.as_slice(ps);
                    s.extend_from_slice(&x[..x.len().min(room)]);
                }
                Control::Continue
            }),
        )
        .unwrap();
    ac.as_client()
        .connect_ports_by_name("Bubbleton:out_1", "Tape:in")
        .unwrap();
    (Box::new(ac), sound, on)
}

/// The serial of Bubbleton's node. The server never gives one twice.
fn node_serial() -> String {
    let nodes = pw_tool(&["pw-cli", "ls", "Node"]);
    let ours = nodes
        .split("\tid ")
        .find(|n| n.contains("node.name = \"Bubbleton\""))
        .expect("Bubbleton has a node");
    let serial = ours.lines().find(|l| l.contains("object.serial")).expect("a serial");
    serial.trim().to_string()
}

#[test]
#[ignore]
fn i_buffer_size_changes_play_on() {
    guard();
    let _p = Probe::new();
    let mut cfg = probe_cfg();
    cfg.block = 128;
    // Not the Probe: a loop through it would change its length with the buffer.
    cfg.wasapi_out = "Test Sink".into();
    let mut app = start_app(vec![track("T1", 0), master()], cfg, vec![]);
    let watch = Arc::new(Device {
        path: "watch".into(),
        cid: String::new(),
        name: "Watch".into(),
        kind: DevKind::Utility,
        enabled: AtomicBool::new(true),
        busy_ns: Default::default(),
        invalid: Default::default(),
        imp: Box::new(Watch::default()),
    });
    app.chans[1]
        .s
        .plugins
        .push(PluginDesc::builtin(BUILTIN_UTILITY, "Utility"));
    app.chans[1].live.push(Live::Dev(watch.clone()));
    app.need_rebuild = true;
    let tape = tape();
    run(&mut || app.tick(), 500);

    // Another program forces a size and lets go: the same client plays on without a gap.
    let watch = watch.imp.as_any().downcast_ref::<Watch>().unwrap();
    let node = node_serial();
    let engine_block = app.audio.as_ref().unwrap().max_block();
    assert_eq!(engine_block, 128);
    let rt = || (RT_ALLOCS.load(Ordering::Relaxed), RT_FREES.load(Ordering::Relaxed));
    let before = rt();
    // Each sample of a steady sine follows from the two before it: a gap, a repeat or a click
    // anywhere breaks that.
    let k = 2.0 * (std::f64::consts::TAU * FREQ / 48000.0).cos();
    let follows = |w: &[f32]| (w[2] as f64 - k * w[1] as f64 + w[0] as f64).abs() < 1e-5;
    app.status.clear();
    let mut was = 128;
    for forced in [512, 0, 32, 0, 2048, 0] {
        let want = if forced == 0 { 128 } else { forced as usize };
        tape.1.lock().clear();
        tape.2.store(true, Ordering::Relaxed);
        set_quantum(forced);
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(500) {
            assert!(!app.audio.as_ref().unwrap().restart_wanted(), "restart at {want}");
            app.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        tape.2.store(false, Ordering::Relaxed);
        let info = app.audio.as_ref().unwrap().info();
        assert_eq!(info.block, want);
        assert!((info.latency_ms - 2000.0 * want as f64 / info.sr).abs() < 1e-9);
        assert_eq!(app.status.contains(&format!("to {want} samples")), want != 128);
        assert_eq!(app.status.is_empty(), want == 128, "{:?}", app.status);
        assert_eq!(app.sess.audio.block, 128, "the chosen size stays");

        // libjack itself may skip a client's cycle, or hand it an empty input, while it tells it
        // the new size. Nothing beyond that one cycle may be missing.
        let sound = tape.1.lock().clone();
        assert!(sound.len() > 48000 / 5, "{} samples at {want}", sound.len());
        let broken: Vec<usize> = (2..sound.len()).filter(|&i| !follows(&sound[i - 2..=i])).collect();
        let gap = broken.last().map_or(0, |l| l - broken[0] - 1);
        eprintln!("i {was} -> {want}: {gap} samples missing of {}", sound.len());
        assert!(gap <= was.max(want), "{was} -> {want}: {gap} samples missing");
        let loud = sound.iter().map(|&x| (x as f64).powi(2)).sum::<f64>() / (sound.len() - gap) as f64;
        near_db(loud.sqrt(), sine_rms(0.25), 0.1, "i level");
        was = want;
    }
    assert_eq!(rt(), before, "audio thread allocated or freed");
    assert_eq!(watch.prepared.load(Ordering::Relaxed), 0, "devices were prepared again");
    assert_eq!(
        watch.largest.load(Ordering::Relaxed),
        engine_block,
        "longest block of a device"
    );
    assert_eq!(node_serial(), node, "a new client");
    drop(tape);
    stop_app(app);
}

// ---------------------------------------------------------------------------------------------
// z. restart: forced rate, daemon killed and started again (runs last)

#[test]
#[ignore]
fn z_restart() {
    guard();
    let dir = std::env::var("PW_DIR").expect("PW_DIR = the private-pipewire.sh folder");
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tools/private-pipewire.sh");
    let p = Probe::new();
    let mut app = start_app(vec![track("T1", 0), master()], probe_cfg(), vec![]);

    let out = pw_tool(&["pw-metadata", "-n", "settings", "0", "clock.force-rate", "44100"]);
    eprintln!("i2 force-rate 44100: {}", out.lines().last().unwrap_or(""));
    let lv = measure(&p, &mut || app.tick(), 1500, 400);
    let info = app.audio.as_ref().map(|a| a.info().clone());
    eprintln!(
        "i2 after rate change: info {info:?}, status {:?}, level {:.2} dB",
        app.status,
        db(lv.rms[0])
    );
    pw_tool(&["pw-metadata", "-n", "settings", "0", "clock.force-rate", "0"]);
    run(&mut || app.tick(), 1500);
    let rate_ok = info.as_ref().is_some_and(|i| i.sr == 44100.0);

    // Kill the daemon.
    drop(p);
    let st = std::process::Command::new(script)
        .args(["stop", &dir])
        .status()
        .unwrap();
    eprintln!("i3 daemon stopped: {st}");
    let t0 = Instant::now();
    let mut wanted = false;
    while t0.elapsed() < Duration::from_secs(3) && !wanted {
        wanted = app.audio.as_ref().is_some_and(|a| a.restart_wanted());
        std::thread::sleep(Duration::from_millis(20));
    }
    eprintln!("i3 restart_wanted after daemon killed: {wanted}");
    run(&mut || app.tick(), 1500);
    eprintln!(
        "i3 after tick: audio running {}, status {:?}",
        app.audio.is_some(),
        app.status
    );
    let dead_status = app.status.clone();

    let st = std::process::Command::new(script)
        .args(["start", &dir])
        .output()
        .unwrap();
    eprintln!("i4 daemon started again: {}", st.status);
    std::thread::sleep(Duration::from_millis(500));
    let p = Probe::new();
    let lv = measure(&p, &mut || app.tick(), 3000, 400);
    eprintln!(
        "i4 3 s later: audio running {}, status {:?}, level {:.2} dB",
        app.audio.is_some(),
        app.status,
        db(lv.rms[0])
    );
    let recovered = app.audio.is_some() && (db(lv.rms[0]) - db(sine_rms(0.25))).abs() < 0.05;
    stop_app(app);
    assert!(rate_ok, "rate change not followed");
    assert!(wanted, "daemon loss did not ask for a restart");
    assert!(
        dead_status.starts_with("Audio device error: "),
        "status after loss: {dead_status:?}"
    );
    assert!(recovered, "app did not recover after the daemon came back");
}

/// Not a check: keeps a Probe running for `PROBE_SECS` seconds, for runs of the real app under
/// `tools/run-isolated.sh` with `AUDIO_ENV` naming the private server. Skipped when it is unset.
#[test]
#[ignore]
fn probe_hold() {
    let Some(secs) = std::env::var("PROBE_SECS").ok().and_then(|s| s.parse().ok()) else {
        return;
    };
    guard();
    let p = Probe::new();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) && p.sh.cycles.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(100));
    }
}

// =============================================================================================
// Second pass: the parts of the signal path the first pass did not reach (m1..m12).
// Every measured line is printed as "what: got (want)"; see the report for the table.

use bubbleton::builtin::ircapture::{self, IrCapture};
use bubbleton::builtin::irloader::IrLoader;
use bubbleton::device::{DeviceRef, Live};
use bubbleton::model::{BUILTIN_IRCAPTURE, BUILTIN_IRLOADER, BUILTIN_UTILITY, ChainDesc, Map, Target};
use bubbleton::ui::{BrowserTarget, Cmd, DevLoc};

fn gl(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// Ids 1, 2, ... in list order (Strip::new leaves 0, which `repair` would renumber and so
/// clear every group link).
fn ids(v: &mut [Strip]) {
    for (i, s) in v.iter_mut().enumerate() {
        s.id = i as u32 + 1;
    }
}

/// A Utility at `db` with every other control at its default. The state lists all seven
/// parameters: a shorter one restores nothing and would leave the Utility at 0 dB.
fn util(db: f32) -> PluginDesc {
    let mut u = PluginDesc::builtin(BUILTIN_UTILITY, "Utility");
    u.state = f32hex(&[db, 100.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    u
}

/// An IR Capture of 0.5 s, saved at the engine rate as 32-bit float.
fn ir_capture() -> PluginDesc {
    let mut d = PluginDesc::builtin(BUILTIN_IRCAPTURE, "IR Capture");
    d.state = f32hex(&[0.5, 0.0, 1.0]);
    d
}

/// The hand-written built-in states of this file load as written (runs without a server).
#[test]
fn hand_written_states_restore_their_values() {
    let loaded = |d: &PluginDesc| {
        let (_, dev) = bubbleton::builtin::create(&d.path).expect("built-in");
        dev.set_state(&bubbleton::model::hex_decode(&d.state));
        dev.params().iter().map(|p| p.get()).collect::<Vec<f32>>()
    };
    for db in [-12.0, -6.0, -3.0, -1.0, 0.0] {
        assert_eq!(loaded(&util(db)), [db, 100.0, 0.0, 0.0, 0.0, 0.0, 0.0], "util({db})");
    }
    let ir = ir_dev(ir_state(80.0, -3.0, 0.0, std::path::Path::new("/ir.wav")));
    assert_eq!(loaded(&ir), [80.0, -3.0, 0.0]);
    assert_eq!(loaded(&ir_capture()), [0.5, 0.0, 1.0]);
}

fn live_dev(app: &App, ch: usize, slot: usize) -> DeviceRef {
    match &app.chans[ch].live[slot] {
        Live::Dev(d) => d.clone(),
        _ => panic!("strip {ch} slot {slot} is not a loaded device: {:?}", app.status),
    }
}

/// Index of the first sample whose magnitude reaches `thr`.
fn first_above(x: &[f32], thr: f32) -> Option<usize> {
    x.iter().position(|v| v.abs() >= thr)
}

/// Longest run of samples with |x| < thr.
fn longest_quiet(x: &[f32], thr: f32) -> usize {
    let (mut best, mut run) = (0, 0);
    for v in x {
        if v.abs() < thr {
            run += 1;
            best = best.max(run);
        } else {
            run = 0;
        }
    }
    best
}

// ---------------------------------------------------------------------------------------------
// m1. inputs

#[test]
#[ignore]
fn m1_inputs() {
    guard();
    let p = Probe::new();
    // Four different levels on capture channels 1..4.
    p.amps([0.25, 0.125, 0.0625, 0.03125]);
    let mut t = track("T1", 0);
    t.input = Input::Mono(0);
    let mut app = start_app(vec![t, master()], probe_cfg(), vec![]);
    let info = app.audio.as_ref().unwrap().info().clone();
    eprintln!("m1 main device: {} capture ch, {} playback ch", info.in_ch, info.out_ch);
    assert_eq!(info.in_ch, 4, "Probe has 4 capture ports");
    let lv = measure(&p, &mut || app.tick(), 300, 400);
    near_db(lv.rms[0], sine_rms(0.25), 0.02, "m1.1 Mono(ch1) -> L");
    near_db(
        lv.rms[1],
        sine_rms(0.25),
        0.02,
        "m1.1 Mono(ch1) -> R (same samples, no attenuation)",
    );
    edit(&mut app, |a| a.chans[0].s.input = Input::Mono(1));
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    near_db(lv.rms[0], sine_rms(0.125), 0.02, "m1.2 Mono(ch2) -> L");
    near_db(lv.rms[1], sine_rms(0.125), 0.02, "m1.2 Mono(ch2) -> R");
    edit(&mut app, |a| a.chans[0].s.input = Input::None);
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    silent(lv.rms[0], "m1.3 input None L");
    silent(lv.rms[1], "m1.3 input None R");
    edit(&mut app, |a| a.chans[0].s.input = Input::Stereo(1));
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    near_db(lv.rms[0], sine_rms(0.0625), 0.02, "m1.4 Stereo(3/4) L = ch3");
    near_db(lv.rms[1], sine_rms(0.03125), 0.02, "m1.4 Stereo(3/4) R = ch4");
    edit(&mut app, |a| a.chans[0].s.input = Input::Stereo(2));
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    silent(lv.rms[0], "m1.5 Stereo(5/6) on a 4-channel device L");
    silent(lv.rms[1], "m1.5 Stereo(5/6) R");
    assert!(lv.finite);
    edit(&mut app, |a| a.chans[0].s.input = Input::Mono(7));
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    silent(lv.rms[0], "m1.6 Mono(ch8) on a 4-channel device L");
    stop_app(app);
    p.amp(0.25);
}

// ---------------------------------------------------------------------------------------------
// m2. groups

#[test]
#[ignore]
fn m2_groups() {
    guard();
    let p = Probe::new();
    let inp = sine_rms(0.25);
    let g = Strip::new(Kind::Group, "G", 3, 1);
    let mut v = vec![
        g,
        track("T1", 1),
        track("T2", 1),
        track("T3", 1),
        Strip::new(Kind::Return, "A", 2, 0),
        master(),
    ];
    ids(&mut v);
    v[1].parent = 1;
    v[2].parent = 1;
    v[3].active = false;
    let mut app = start_app(v, probe_cfg(), vec![]);
    let m = |app: &mut App, s: u64| measure(&p, &mut || app.tick(), s, 400);
    let lv = m(&mut app, 300);
    near_db(lv.rms[0], 2.0 * inp, 0.02, "m2.1 group of two unity tracks: sum L");
    near_db(lv.rms[1], 2.0 * inp, 0.02, "m2.1 sum R");
    edit(&mut app, |a| a.chans[0].s.vol = -6.0);
    let lv = m(&mut app, 200);
    near_db(
        lv.rms[0],
        2.0 * inp * gl(-6.0),
        0.02,
        "m2.2 group fader -6 dB on the sum",
    );
    edit(&mut app, |a| {
        a.chans[0].s.vol = 0.0;
        a.chans[0].s.pan = -1.0;
    });
    let lv = m(&mut app, 200);
    near_db(lv.rms[0], 2.0 * inp, 0.02, "m2.3 group pan hard left L");
    silent(lv.rms[1], "m2.3 group pan hard left R");
    edit(&mut app, |a| {
        a.chans[0].s.pan = 0.0;
        a.chans[0].s.active = false;
    });
    let lv = m(&mut app, 200);
    silent(lv.rms[0], "m2.4 group off L");
    edit(&mut app, |a| {
        a.chans[0].s.active = true;
        a.chans[1].s.out = Out::Ext(Input::Stereo(1));
    });
    let lv = m(&mut app, 200);
    near_db(
        lv.rms[0],
        inp,
        0.02,
        "m2.5 member T1 to Ext 3/4: main L carries T2 only",
    );
    near_db(lv.rms[4], inp, 0.02, "m2.5 member T1 on out 3");
    near_db(lv.rms[5], inp, 0.02, "m2.5 member T1 on out 4");
    edit(&mut app, |a| {
        a.chans[1].s.out = Out::Master;
        a.chans[0].s.sends[0] = 0.0;
    });
    let lv = m(&mut app, 200);
    near_db(
        lv.rms[0],
        4.0 * inp,
        0.02,
        "m2.6 group send 0 dB to Return A: group + return",
    );
    edit(&mut app, |a| {
        a.chans[0].s.sends[0] = -70.0;
        a.chans[3].s.active = true;
    });
    let lv = m(&mut app, 200);
    near_db(lv.rms[0], 3.0 * inp, 0.02, "m2.7 group + T3 outside");
    edit(&mut app, |a| a.chans[1].s.solo = true);
    let lv = m(&mut app, 200);
    near_db(lv.rms[0], inp, 0.02, "m2.8 solo member T1: T1 via its group only");
    edit(&mut app, |a| {
        a.chans[1].s.solo = false;
        a.chans[0].s.solo = true;
    });
    let lv = m(&mut app, 200);
    near_db(lv.rms[0], 2.0 * inp, 0.02, "m2.9 solo the group: both members, not T3");
    edit(&mut app, |a| {
        a.chans[0].s.solo = false;
        a.chans[0].s.folded = true;
    });
    let lv = m(&mut app, 200);
    near_db(lv.rms[0], 3.0 * inp, 0.02, "m2.10 folded group = unfolded (group + T3)");
    stop_app(app);
}

// ---------------------------------------------------------------------------------------------
// m3. solo across kinds

#[test]
#[ignore]
fn m3_solo_kinds() {
    guard();
    let p = Probe::new();
    let inp = sine_rms(0.25);
    let mut t1 = track("T1", 1);
    t1.sends = vec![0.0];
    let mut mt = track("MIDI", 1);
    mt.midi = Some(0);
    mt.input = Input::None;
    let mut v = vec![t1, track("T2", 1), mt, Strip::new(Kind::Return, "A", 2, 0), master()];
    ids(&mut v);
    let mut app = start_app(v, probe_cfg(), vec![]);
    let m = |app: &mut App, s: u64| measure(&p, &mut || app.tick(), s, 400);
    let lv = m(&mut app, 300);
    near_db(lv.rms[0], 3.0 * inp, 0.02, "m3.1 T1 direct + T1 via Return A + T2");
    edit(&mut app, |a| a.chans[1].s.solo = true);
    let lv = m(&mut app, 200);
    near_db(lv.rms[0], inp, 0.02, "m3.2 solo T2: T1 and its send silent");
    edit(&mut app, |a| {
        a.chans[1].s.solo = false;
        a.chans[0].s.solo = true;
    });
    let lv = m(&mut app, 200);
    near_db(
        lv.rms[0],
        2.0 * inp,
        0.02,
        "m3.3 solo T1: T1 direct + Return A still sounds",
    );
    edit(&mut app, |a| a.chans[1].s.solo = true);
    let lv = m(&mut app, 200);
    near_db(lv.rms[0], 3.0 * inp, 0.02, "m3.4 solo T1 and T2");
    edit(&mut app, |a| {
        a.chans[0].s.solo = false;
        a.chans[1].s.solo = false;
        a.chans[3].s.solo = true;
    });
    let lv = m(&mut app, 200);
    near_db(lv.rms[0], 3.0 * inp, 0.02, "m3.5 solo flag on a Return: ignored");
    edit(&mut app, |a| {
        a.chans[3].s.solo = false;
        a.chans[2].s.solo = true;
    });
    let lv = m(&mut app, 200);
    silent(lv.rms[0], "m3.6 solo the (silent) MIDI track: audio tracks muted");
    stop_app(app);
}

// ---------------------------------------------------------------------------------------------
// m4. racks

fn rack2(c1: Vec<PluginDesc>, c2: Vec<PluginDesc>) -> PluginDesc {
    let mut r = PluginDesc::rack();
    let mut a = ChainDesc::new("Chain 1");
    a.plugins = c1;
    let mut b = ChainDesc::new("Chain 2");
    b.plugins = c2;
    r.chains = Some(vec![a, b]);
    r
}

#[test]
#[ignore]
fn m4_racks() {
    guard();
    let p = Probe::new();
    let inp = sine_rms(0.25);
    let mut t = track("T1", 0);
    t.plugins.push(rack2(vec![util(-6.0)], vec![util(-12.0)]));
    let mut app = start_app(vec![t, master()], probe_cfg(), vec![]);
    let m = |app: &mut App, s: u64| measure(&p, &mut || app.tick(), s, 400);
    let lv = m(&mut app, 300);
    near_db(
        lv.rms[0],
        inp * (gl(-6.0) + gl(-12.0)),
        0.02,
        "m4.1 chains -6 dB and -12 dB sum",
    );
    fn ch(a: &mut App, i: usize) -> &mut ChainDesc {
        &mut a.chans[0].s.plugins[0].chains.as_mut().unwrap()[i]
    }
    edit(&mut app, |a| ch(a, 1).vol = -6.0);
    let lv = m(&mut app, 200);
    near_db(
        lv.rms[0],
        inp * (gl(-6.0) + gl(-18.0)),
        0.02,
        "m4.2 chain 2 volume -6 dB",
    );
    edit(&mut app, |a| ch(a, 0).pan = -1.0);
    let lv = m(&mut app, 200);
    near_db(
        lv.rms[0],
        inp * (gl(-6.0) + gl(-18.0)),
        0.02,
        "m4.3 chain 1 pan hard left: L",
    );
    near_db(
        lv.rms[1],
        inp * gl(-18.0),
        0.02,
        "m4.3 chain 1 pan hard left: R = chain 2 only",
    );
    edit(&mut app, |a| {
        ch(a, 0).pan = 0.0;
        ch(a, 1).active = false;
    });
    let lv = m(&mut app, 200);
    near_db(lv.rms[0], inp * gl(-6.0), 0.02, "m4.4 chain 2 off");
    edit(&mut app, |a| a.chans[0].s.plugins[0].enabled = false);
    let lv = m(&mut app, 200);
    near_db(lv.rms[0], inp, 0.02, "m4.5 rack off: dry");
    stop_app(app);

    let mut t = track("T1", 0);
    t.plugins.push(rack2(vec![util(-6.0)], vec![]));
    let mut app = start_app(vec![t, master()], probe_cfg(), vec![]);
    let lv = measure(&p, &mut || app.tick(), 300, 400);
    near_db(
        lv.rms[0],
        inp * (gl(-6.0) + 1.0),
        0.02,
        "m4.6 empty chain passes dry into the sum",
    );
    stop_app(app);

    let mut t = track("T1", 0);
    let mut r = PluginDesc::rack();
    r.chains = Some(vec![]);
    t.plugins.push(r);
    let mut app = start_app(vec![t, master()], probe_cfg(), vec![]);
    let lv = measure(&p, &mut || app.tick(), 300, 400);
    near_db(lv.rms[0], inp, 0.02, "m4.7 rack with no chains: dry");
    stop_app(app);

    let mut mm = master();
    mm.plugins.push(rack2(vec![util(-6.0)], vec![util(-12.0)]));
    let mut app = start_app(vec![track("T1", 0), mm], probe_cfg(), vec![]);
    let lv = measure(&p, &mut || app.tick(), 300, 400);
    near_db(lv.rms[0], inp * (gl(-6.0) + gl(-12.0)), 0.02, "m4.8 rack on the Master");
    stop_app(app);
}

// ---------------------------------------------------------------------------------------------
// m5. Master: Post/Pre, fader, pan, output pair, Ext strips beside it

#[test]
#[ignore]
fn m5_master() {
    guard();
    let p = Probe::new();
    let inp = sine_rms(0.25);
    let mut t = track("T1", 2);
    t.out = Out::SendsOnly;
    t.vol = -6.0;
    t.pan = -1.0;
    t.sends = vec![0.0, -70.0];
    let mut v = vec![
        t,
        Strip::new(Kind::Return, "A", 2, 0),
        Strip::new(Kind::Return, "B", 3, 0),
        master(),
    ];
    ids(&mut v);
    let mut app = start_app(v, probe_cfg(), vec![]);
    let m = |app: &mut App, s: u64| measure(&p, &mut || app.tick(), s, 400);
    let lv = m(&mut app, 300);
    near_db(
        lv.rms[0],
        inp * gl(-6.0),
        0.02,
        "m5.1 Return A Post: send after fader (-6) L",
    );
    silent(lv.rms[1], "m5.1 Return A Post: send after pan (hard left) R");
    // The Master's "Post/Pre" button i toggles Return i's `pre`.
    edit(&mut app, |a| a.chans[1].s.pre = true);
    let lv = m(&mut app, 200);
    near_db(lv.rms[0], inp, 0.02, "m5.2 Return A Pre: before fader L");
    near_db(lv.rms[1], inp, 0.02, "m5.2 Return A Pre: before pan R");
    edit(&mut app, |a| a.chans[0].s.sends = vec![-70.0, 0.0]);
    let lv = m(&mut app, 200);
    near_db(lv.rms[0], inp * gl(-6.0), 0.02, "m5.3 send to Return B (still Post) L");
    silent(lv.rms[1], "m5.3 Return B Post R");
    edit(&mut app, |a| {
        a.chans[3].s.vol = -6.0;
        a.chans[3].s.pan = 0.5;
    });
    let lv = m(&mut app, 200);
    let (pl, _) = (1.0f64, 0.0);
    let pr = (2f64.sqrt() * (0.75 * std::f64::consts::FRAC_PI_2).sin()).min(1.0);
    let pl2 = (2f64.sqrt() * (0.75 * std::f64::consts::FRAC_PI_2).cos()).min(1.0);
    let _ = (pl, pr);
    near_db(
        lv.rms[0],
        inp * gl(-12.0) * pl2,
        0.02,
        "m5.4 Master fader -6, pan +0.5: L",
    );
    stop_app(app);

    // Master to outputs 3/4 with a track writing to 1/2 directly beside it.
    let mut t2 = track("Direct", 0);
    t2.out = Out::Ext(Input::Stereo(0));
    t2.vol = -12.0;
    let mut mm = master();
    mm.out = Out::Ext(Input::Stereo(1));
    let mut app = start_app(vec![track("T1", 0), t2, mm], probe_cfg(), vec![]);
    let lv = measure(&p, &mut || app.tick(), 300, 400);
    near_db(lv.rms[4], inp, 0.02, "m5.5 Master on out 3");
    near_db(lv.rms[5], inp, 0.02, "m5.5 Master on out 4");
    near_db(lv.rms[0], inp * gl(-12.0), 0.02, "m5.6 Ext 1/2 strip beside it: out 1");
    near_db(lv.rms[1], inp * gl(-12.0), 0.02, "m5.6 out 2");
    edit(&mut app, |a| a.chans[2].s.out = Out::Ext(Input::Mono(3)));
    let lv = measure(&p, &mut || app.tick(), 200, 400);
    near_db(lv.rms[5], inp, 0.02, "m5.7 Master to Mono out 4: (L+R)/2");
    silent(lv.rms[4], "m5.7 out 3 empty");
    stop_app(app);
}

// ---------------------------------------------------------------------------------------------
// m6. IR Loader

fn ir_state(mix: f32, gain: f32, norm: f32, path: &std::path::Path) -> String {
    let mut b: Vec<u8> = [mix, gain, norm].iter().flat_map(|x| x.to_le_bytes()).collect();
    b.extend_from_slice(path.to_string_lossy().as_bytes());
    bubbleton::model::hex_encode(&b)
}

fn ir_dev(state: String) -> PluginDesc {
    let mut d = PluginDesc::builtin(BUILTIN_IRLOADER, "IR Loader");
    d.state = state;
    d
}

fn write_ir(name: &str, rate: u32, taps: &[(usize, f32)], len: usize) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(std::env::var("HOME").unwrap()).join("irs");
    std::fs::create_dir_all(&dir).unwrap();
    let mut v = vec![0f32; len];
    for &(i, a) in taps {
        v[i] = a;
    }
    let p = dir.join(name);
    bubbleton::dsp::wav::write(&p, rate, &[&v], bubbleton::dsp::wav::Format::Float32).unwrap();
    p
}

/// Dry on cap_1 (track "Dry" to out 1/2), wet on cap_3 (track with the device to out 3/4).
/// Returns (offset, value) of every wet sample above 1e-3 relative to the dry impulse.
fn ir_taps(p: &Probe, app: &mut App, what: &str) -> Vec<(i64, f32)> {
    let r = record(p, &mut || app.tick(), 300, 400);
    let p0 = first_above(&r[0], 0.25).expect("dry impulse recorded");
    let w = &r[4];
    let taps: Vec<(i64, f32)> = (p0.saturating_sub(50)..(p0 + 4000).min(w.len()))
        .filter(|&i| w[i].abs() > 1e-3)
        .map(|i| (i as i64 - p0 as i64, w[i]))
        .collect();
    let shown: Vec<String> = taps.iter().take(12).map(|(d, v)| format!("{d}:{v:.4}")).collect();
    eprintln!(
        "{what}: dry impulse {:.4} at {p0}; wet taps {} ({} above 1e-3)",
        r[0][p0],
        shown.join(" "),
        taps.len()
    );
    assert!(r[4].iter().all(|x| x.is_finite()));
    taps
}

fn tap_at(t: &[(i64, f32)], d: i64) -> f32 {
    t.iter().find(|x| x.0 == d).map_or(0.0, |x| x.1)
}

fn ir_session(dev: PluginDesc) -> Vec<Strip> {
    let mut wet = track("Wet", 0);
    wet.out = Out::Ext(Input::Stereo(1));
    wet.plugins.push(dev);
    let mut dry = track("Dry", 0);
    dry.out = Out::Ext(Input::Stereo(0));
    let mut mm = master();
    mm.out = Out::Ext(Input::None);
    vec![wet, dry, mm]
}

#[test]
#[ignore]
fn m6_ir_loader() {
    guard();
    let p = Probe::new();
    p.amp(0.5);
    p.pulse(12000);
    let ir1 = write_ir("delay100_half.wav", 48000, &[(100, 0.5)], 200);
    let ir2 = write_ir("two_tap.wav", 48000, &[(0, 1.0), (48, -0.5)], 64);
    let ir3 = write_ir("delay200_at96k.wav", 96000, &[(200, 0.5)], 400);
    let unit = write_ir("unit.wav", 48000, &[(0, 1.0)], 1);

    let mut app = start_app(ir_session(ir_dev(ir_state(100.0, 0.0, 0.0, &ir1))), probe_cfg(), vec![]);
    let st = live_dev(&app, 0, 0)
        .imp
        .as_any()
        .downcast_ref::<IrLoader>()
        .unwrap()
        .status_text();
    eprintln!("m6 status: {st}");
    let t = ir_taps(&p, &mut app, "m6.1 IR 0.5 at 100 smp, Mix 100, Normalize off");
    eprintln!(
        "m6.1 tap at +100: {:.5} (want 0.25), at 0: {:.5} (want 0)",
        tap_at(&t, 100),
        tap_at(&t, 0)
    );
    assert!((tap_at(&t, 100) - 0.25).abs() < 1e-4 && t.len() == 1, "m6.1");
    let d = live_dev(&app, 0, 0);
    d.imp.params()[0].set(50.0);
    let t = ir_taps(&p, &mut app, "m6.2 Mix 50 %");
    eprintln!(
        "m6.2 dry part {:.5} (want 0.25), wet part {:.5} (want 0.125)",
        tap_at(&t, 0),
        tap_at(&t, 100)
    );
    assert!(
        (tap_at(&t, 0) - 0.25).abs() < 1e-4 && (tap_at(&t, 100) - 0.125).abs() < 1e-4,
        "m6.2"
    );
    d.imp.params()[0].set(0.0);
    let t = ir_taps(&p, &mut app, "m6.3 Mix 0 %");
    assert!((tap_at(&t, 0) - 0.5).abs() < 1e-4 && t.len() == 1, "m6.3");
    d.imp.params()[0].set(100.0);
    d.imp.params()[2].set(1.0);
    let t = ir_taps(&p, &mut app, "m6.4 Normalize on (IR energy 0.25 -> gain 2)");
    eprintln!("m6.4 tap at +100: {:.5} (want 0.5)", tap_at(&t, 100));
    assert!((tap_at(&t, 100) - 0.5).abs() < 1e-4, "m6.4");
    stop_app(app);

    let mut app = start_app(ir_session(ir_dev(ir_state(100.0, 0.0, 0.0, &ir2))), probe_cfg(), vec![]);
    let t = ir_taps(&p, &mut app, "m6.5 two-tap IR (1.0 at 0, -0.5 at 48)");
    eprintln!(
        "m6.5 taps: {:.5} at 0 (want 0.5), {:.5} at 48 (want -0.25)",
        tap_at(&t, 0),
        tap_at(&t, 48)
    );
    assert!(
        (tap_at(&t, 0) - 0.5).abs() < 1e-4 && (tap_at(&t, 48) + 0.25).abs() < 1e-4 && t.len() == 2,
        "m6.5"
    );
    stop_app(app);

    let mut app = start_app(ir_session(ir_dev(ir_state(100.0, 0.0, 0.0, &ir3))), probe_cfg(), vec![]);
    let t = ir_taps(&p, &mut app, "m6.6 IR at 96 kHz, 0.5 at 200 smp (2.083 ms)");
    let pk = t
        .iter()
        .fold((0i64, 0f32), |m, x| if x.1.abs() > m.1.abs() { *x } else { m });
    let sum: f32 = t.iter().map(|x| x.1).sum();
    eprintln!(
        "m6.6 peak at {} smp = {:.3} ms (want 100 smp = 2.083 ms), peak {:.4}, tap sum {:.4}",
        pk.0,
        pk.0 as f64 / 48.0,
        pk.1,
        sum
    );
    assert_eq!(pk.0, 100, "m6.6 delay in ms changed by the resampling");
    stop_app(app);

    // 20 s IR: decaying noise, 48 kHz.
    let n = 48000 * 20;
    let mut x: u32 = 12345;
    let long: Vec<f32> = (0..n)
        .map(|i| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            ((x >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * (-(i as f32) / 48000.0 * 0.35).exp()
        })
        .collect();
    let lp = std::path::PathBuf::from(std::env::var("HOME").unwrap()).join("irs/long20s.wav");
    bubbleton::dsp::wav::write(&lp, 48000, &[&long], bubbleton::dsp::wav::Format::Float32).unwrap();
    p.pulse(0);
    p.amp(0.25);
    let t0 = Instant::now();
    let mut app = start_app(ir_session(ir_dev(ir_state(100.0, 0.0, 1.0, &lp))), probe_cfg(), vec![]);
    eprintln!(
        "m6.7 session with a 20 s IR started in {:.2} s",
        t0.elapsed().as_secs_f64()
    );
    let x0 = p.sh.xruns.load(Ordering::Relaxed);
    let lv = measure(&p, &mut || app.tick(), 1000, 3000);
    let cpu = app.engine.cpu.get();
    let xr = p.sh.xruns.load(Ordering::Relaxed) - x0;
    eprintln!(
        "m6.7 20 s IR: cpu {:.1} % of the block time, xruns seen by the Probe in 4 s: {xr}, wet {:.1} dB, finite {}",
        cpu * 100.0,
        db(lv.rms[4]),
        lv.finite
    );
    assert!(lv.finite && cpu < 0.9 && xr == 0, "m6.7");
    stop_app(app);

    // Swap while audio runs: unit IR -> delayed IR -> unit IR, sine input.
    let mut app = start_app(
        ir_session(ir_dev(ir_state(100.0, 0.0, 0.0, &unit))),
        probe_cfg(),
        vec![],
    );
    let d = live_dev(&app, 0, 0);
    let swap = |app: &mut App, to: &std::path::Path| {
        let mut k = 0;
        let r = record(
            &p,
            &mut || {
                app.tick();
                k += 1;
                if k == 8 {
                    d.imp.as_any().downcast_ref::<IrLoader>().unwrap().load_ir(to);
                }
            },
            0,
            400,
        );
        assert!(k > 8);
        (
            longest_quiet(&r[4], 1e-3),
            r[4].iter().all(|x| x.is_finite()),
            levels(&r).rms[4],
        )
    };
    run(&mut || app.tick(), 300);
    let (gap, fin, _) = swap(&mut app, &ir1);
    eprintln!(
        "m6.8 swap unit -> (0.5 at 100 smp): longest silence {gap} smp (spec: new IR starts from silence, so up to its 100 smp delay), finite {fin}"
    );
    assert!(fin && gap <= 101, "m6.8");
    run(&mut || app.tick(), 300);
    let (gap, fin, _) = swap(&mut app, &unit);
    eprintln!(
        "m6.9 swap (0.5 at 100) -> unit: longest silence {gap} smp (want <= 1: sine zero crossings only), finite {fin}"
    );
    assert!(fin && gap <= 2, "m6.9");
    stop_app(app);
    p.amp(0.25);
}

// ---------------------------------------------------------------------------------------------
// m7. IR Capture with real audio

#[test]
#[ignore]
fn m7_ir_capture() {
    guard();
    let p = Probe::new();
    let ir1 = write_ir("cap_delay100_half.wav", 48000, &[(100, 0.5)], 200);
    let mut t = track("T1", 0);
    t.plugins = vec![
        ir_capture(),
        util(-6.0),
        ir_dev(ir_state(100.0, 0.0, 0.0, &ir1)),
        ir_capture(),
    ];
    let mut app = start_app(vec![t, master()], probe_cfg(), vec![]);
    let dir = bubbleton::paths::ir_dir();
    eprintln!("m7 IR folder: {}", dir.display());
    let home = std::env::var("HOME").unwrap();
    assert!(dir.starts_with(&home), "IR folder outside the private HOME");
    let _ = std::fs::remove_dir_all(&dir);
    let src = live_dev(&app, 0, 0);
    for (round, amp) in [(1, 0.25f32), (2, 0.0)] {
        p.amp(amp);
        run(&mut || app.tick(), 300);
        src.imp.as_any().downcast_ref::<IrCapture>().unwrap().start_capture();
        let busy = ircapture::is_capturing();
        let lv = measure(&p, &mut || app.tick(), 30, 300);
        eprintln!(
            "m7.{round} input {amp}: capturing {busy}; output during capture L {:.1} dB R {:.1} dB",
            db(lv.rms[0]),
            db(lv.rms[1])
        );
        let t0 = Instant::now();
        while ircapture::status().starts_with("Capturing") && t0.elapsed() < Duration::from_secs(4) {
            app.tick();
            std::thread::sleep(Duration::from_millis(20));
        }
        let st = ircapture::status();
        eprintln!("m7.{round} status after {:.2} s: {st:?}", t0.elapsed().as_secs_f64());
        let f = dir.join(format!("Captured IR {round:03}.wav"));
        let w = bubbleton::dsp::wav::read(&f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        let c = &w.channels[0];
        let pre = c.iter().take(100).fold(0f32, |m, x| m.max(x.abs()));
        let post = c.iter().skip(101).fold(0f32, |m, x| m.max(x.abs()));
        eprintln!(
            "m7.{round} file: {} Hz, {} ch, {} frames; x[100] = {:.5} (want {:.5} = FIR 0.5 x Utility -6 dB); max |x| before 100: {pre:.5}, after: {post:.5}",
            w.rate,
            w.file_channels,
            c.len(),
            c.get(100).copied().unwrap_or(0.0),
            0.5 * gl(-6.0)
        );
        assert!(
            lv.rms[0] < 1e-6 && lv.rms[1] < 1e-6,
            "outputs not silent during the capture"
        );
        assert!(
            st.starts_with(&format!(
                "Saved Captured IR {round:03}.wav (48 kHz, 32-bit float, mono, "
            )),
            "{st}"
        );
        assert!((c[100] as f64 - 0.5 * gl(-6.0)).abs() < 1e-4, "IR tap");
        if amp == 0.0 {
            assert!(pre < 1e-6 && post < 1e-6, "clean capture has only the tap");
        }
    }
    stop_app(app);
    p.amp(0.25);
}

// ---------------------------------------------------------------------------------------------
// m8. LUFS readout; m9. meters

/// |H(e^jw)|^2 of the K-weighting at `f` Hz for rate `fs`, from the engine's own coefficients.
fn k_weight_pow(f: f64, fs: f64) -> f64 {
    let w = std::f64::consts::TAU * f / fs;
    let h = |c: [f64; 5]| {
        let (zr, zi) = (w.cos(), -w.sin());
        let (z2r, z2i) = ((2.0 * w).cos(), -(2.0 * w).sin());
        let nr = c[0] + c[1] * zr + c[2] * z2r;
        let ni = c[1] * zi + c[2] * z2i;
        let dr = 1.0 + c[3] * zr + c[4] * z2r;
        let di = c[3] * zi + c[4] * z2i;
        (nr * nr + ni * ni) / (dr * dr + di * di)
    };
    h(bubbleton::dsp::lufs::shelf_coefs(fs)) * h(bubbleton::dsp::lufs::highpass_coefs(fs))
}

#[test]
#[ignore]
fn m8_lufs() {
    guard();
    let p = Probe::new();
    let a = (0.1 * 2f64.sqrt()) as f32; // -20 dBFS RMS per channel
    p.amp(a);
    let mut app = start_app(vec![track("T1", 0), master()], probe_cfg(), vec![]);
    let sr = app.audio.as_ref().unwrap().info().sr;
    let k = k_weight_pow(FREQ, sr);
    let want = 10.0 * (2.0 * 0.01 * k).log10() - 0.691;
    eprintln!(
        "m8 K-weighting at 997 Hz, {sr} Hz: {:+.4} dB; expected short-term loudness {want:.3} LUFS",
        10.0 * k.log10()
    );
    let lufs = app.chans[0].meter.clone();
    let t0 = Instant::now();
    let mut trace = Vec::new();
    while t0.elapsed() < Duration::from_millis(4500) {
        app.tick();
        trace.push((t0.elapsed().as_secs_f64(), lufs.lufs.get()));
        std::thread::sleep(Duration::from_millis(20));
    }
    let last = trace.last().unwrap().1 as f64;
    let first_fin = trace.iter().find(|x| x.1.is_finite()).map_or(-1.0, |x| x.0);
    let settled = trace
        .iter()
        .find(|x| (x.1 as f64 - last).abs() < 0.05)
        .map_or(-1.0, |x| x.0);
    let at = |t: f64| trace.iter().find(|x| x.0 >= t).map_or(f32::NAN, |x| x.1);
    eprintln!(
        "m8.1 after 4.5 s: {last:.3} LUFS (want {want:.3}); first finite at {first_fin:.2} s, within 0.05 dB of final at {settled:.2} s; at 1.5 s {:.2}, 2.5 s {:.2}",
        at(1.5),
        at(2.5)
    );
    eprintln!(
        "m8.2 rise time first finite -> settled: {:.2} s (spec: 3 s window of 30 x 100 ms blocks)",
        settled - first_fin
    );
    p.amp(0.0);
    let t1 = Instant::now();
    let mut gone = -1.0;
    while t1.elapsed() < Duration::from_millis(4000) {
        app.tick();
        if gone < 0.0 && lufs.lufs.get() == f32::NEG_INFINITY {
            gone = t1.elapsed().as_secs_f64();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    eprintln!(
        "m8.3 silence: reads {} after 4 s (want -inf); became -inf {gone:.2} s after the input stopped (window 3 s)",
        lufs.lufs.get()
    );
    assert!((last - want).abs() < 0.05, "LUFS value");
    assert!(lufs.lufs.get() == f32::NEG_INFINITY);
    assert!(
        (settled - first_fin) > 2.6 && (settled - first_fin) < 3.3,
        "window length"
    );
    assert!(gone > 2.7 && gone < 3.4, "silence after the window");
    stop_app(app);
    p.amp(0.25);
}

#[test]
#[ignore]
fn m9_meters() {
    guard();
    let p = Probe::new();
    let mut app = start_app(vec![track("T1", 0), master()], probe_cfg(), vec![]);
    use bubbleton::ui::frame::{decay, decay_factor};
    // The UI's per-frame read, as `ui::frame::frame` does it.
    let mut disp = 0f32;
    let mut last = Instant::now();
    let mut frame = |app: &mut App, disp: &mut f32| {
        app.tick();
        let dt = last.elapsed().as_secs_f32();
        last = Instant::now();
        *disp = decay(app.chans[0].meter.peak[0].swap(0.0), *disp, decay_factor(dt));
    };
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(500) {
        frame(&mut app, &mut disp);
        std::thread::sleep(Duration::from_millis(16));
    }
    eprintln!(
        "m9.1 displayed peak with a 0.25 sine: {:.4} = {:.2} dBFS (want 0.25 = -12.04)",
        disp,
        db(disp as f64)
    );
    assert!((disp - 0.25).abs() < 0.002);
    p.amp(0.0);
    // Find the moment the engine peak drops, then read the display 1 s later.
    let mut t_drop = None;
    let mut at1 = 0f32;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(2500) {
        let before = app.chans[0].meter.peak[0].get();
        frame(&mut app, &mut disp);
        if t_drop.is_none() && before == 0.0 && disp < 0.25 {
            t_drop = Some(Instant::now());
        }
        if let Some(t) = t_drop
            && t.elapsed() >= Duration::from_secs(1)
            && at1 == 0.0
        {
            at1 = disp;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    eprintln!(
        "m9.2 display 1 s after the signal stopped: {:.2} dBFS (want -12.04 - 24 = -36.04, 24 dB/s)",
        db(at1 as f64)
    );
    assert!((db(at1 as f64) + 36.04).abs() < 1.0);
    // Clip mark: DC exactly at 1.0 and just below.
    p.pulse(1);
    for (a, want) in [(1.0f32, true), (0.999, false), (1.05, true)] {
        p.amp(a);
        disp = 0.0;
        run(&mut || app.tick(), 200);
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(300) {
            frame(&mut app, &mut disp);
            std::thread::sleep(Duration::from_millis(16));
        }
        eprintln!(
            "m9.3 DC {a}: displayed peak {disp:.5}, clip mark (disp >= 1.0) {} (want {want})",
            disp >= 1.0
        );
        assert_eq!(disp >= 1.0, want);
    }
    p.pulse(0);
    p.amp(0.25);
    stop_app(app);
}

// ---------------------------------------------------------------------------------------------
// m10. MIDI

#[test]
#[ignore]
fn m10_midi_map_and_inputs() {
    guard();
    let p = Probe::new();
    p.pulse(1); // DC 0.25: the output is the gain envelope
    let mut v = vec![track("T1", 0), master()];
    ids(&mut v);
    let (mut s, _) = bubbleton::persist::load_session_from(std::path::Path::new("/nonexistent/session.json"));
    let _ = &mut s;
    let mut app = start_app(v, probe_cfg(), vec!["Probe:midi_out".into()]);
    app.sess.maps = vec![Map {
        msg: [0xB0, 7],
        target: Target::Vol(1),
        min: 0.0,
        max: 1.0,
    }];
    run(&mut || app.tick(), 200);
    let block = app.audio.as_ref().unwrap().info().block;
    p.send_midi([0xB0, 7, 0]);
    let lv = measure(&p, &mut || app.tick(), 300, 200);
    silent(lv.rms[0], "m10.1 CC7 = 0 -> fader -inf");
    p.send_midi([0xB0, 7, 127]);
    let r = record(&p, &mut || app.tick(), 0, 400);
    let x = &r[0];
    let step = x.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
    let fin = *x.last().unwrap();
    let want = 0.25 * gl(6.0) as f32;
    eprintln!(
        "m10.2 CC7 0 -> 127 while audio runs: level {fin:.4} (want {want:.4} = +6 dB); largest step between samples {step:.5} (one-block ramp allows {:.5}); vol in the model {:.2} dB",
        want / block as f32,
        app.chans[0].s.vol
    );
    assert!((fin - want).abs() < 1e-3 && step <= want / block as f32 * 1.01);
    // Map Mode: the CC is learnt / shown, not applied.
    app.map_mode = true;
    app.midi.map_mode.store(true, Ordering::Relaxed);
    p.send_midi([0xB0, 7, 0]);
    let lv = measure(&p, &mut || app.tick(), 300, 200);
    near_db(
        lv.rms[0],
        want as f64,
        0.05,
        "m10.3 Map Mode on: CC7 = 0 does not move the fader",
    );
    app.map_mode = false;
    app.midi.map_mode.store(false, Ordering::Relaxed);
    run(&mut || app.tick(), 100);
    // A second MIDI output that is not selected.
    p.send_midi_on(1, [0xB0, 7, 0]);
    let lv = measure(&p, &mut || app.tick(), 300, 200);
    near_db(
        lv.rms[0],
        want as f64,
        0.05,
        "m10.4 CC from an unselected input (midi_out2) ignored",
    );
    app.sess.midi_in = vec!["Probe:midi_out".into(), "Probe:midi_out2".into()];
    app.reopen_midi();
    run(&mut || app.tick(), 300);
    p.send_midi_on(1, [0xB0, 7, 0]);
    let lv = measure(&p, &mut || app.tick(), 300, 200);
    silent(lv.rms[0], "m10.5 both inputs selected: CC from midi_out2 applies");
    stop_app(app);
    p.pulse(0);
}

#[test]
#[ignore]
fn m10_midi_channel_and_release() {
    guard();
    let p = Probe::new();
    p.amp(0.0);
    let mut t = track("Synth", 0);
    t.midi = Some(2);
    t.input = Input::None;
    t.plugins.push(plugin(&format!("{FIX}/dexed/lib/vst3/Dexed.vst3")));
    let mut app = start_app(vec![t, master()], probe_cfg(), vec!["Probe:midi_out".into()]);
    assert!(
        matches!(app.chans[0].live.first(), Some(Live::Dev(_))),
        "Dexed did not load: {:?}",
        app.status
    );
    p.send_midi([0x90, 60, 100]);
    let lv = measure(&p, &mut || app.tick(), 150, 400);
    eprintln!(
        "m10.6 channel filter 2, note on channel 1: {:.1} dB (want silence)",
        db(lv.rms[0])
    );
    p.send_midi([0x80, 60, 0]);
    assert!(db(lv.rms[0]) < -80.0);
    p.send_midi([0x91, 60, 100]);
    let on = measure(&p, &mut || app.tick(), 150, 400);
    eprintln!("m10.7 note on channel 2: {:.1} dB", db(on.rms[0]));
    assert!(db(on.rms[0]) > -50.0);
    // Track off while the note is held, back on later: the release list ended the note.
    edit(&mut app, |a| a.chans[0].s.active = false);
    run(&mut || app.tick(), 2000);
    edit(&mut app, |a| a.chans[0].s.active = true);
    let back = measure(&p, &mut || app.tick(), 200, 400);
    eprintln!(
        "m10.8 track switched off with the note held, on again 2 s later: {:.1} dB (want silence: note released)",
        db(back.rms[0])
    );
    assert!(db(back.rms[0]) < -80.0, "held note still sounding after switch-off");
    stop_app(app);
    p.amp(0.25);
}

// ---------------------------------------------------------------------------------------------
// m11. stress: rebuilds every 50 ms while audio runs

/// Largest difference between `x` and the best-fitting 997 Hz sine (amplitude and phase by
/// least squares), and the fitted amplitude.
fn sine_error(x: &[f32], sr: f64) -> (f64, f64) {
    let w = std::f64::consts::TAU * FREQ / sr;
    let (mut s, mut c) = (0.0, 0.0);
    for (i, &v) in x.iter().enumerate() {
        s += v as f64 * (w * i as f64).sin();
        c += v as f64 * (w * i as f64).cos();
    }
    let n = x.len() as f64;
    let (a, b) = (2.0 * s / n, 2.0 * c / n);
    let err = x
        .iter()
        .enumerate()
        .map(|(i, &v)| (v as f64 - a * (w * i as f64).sin() - b * (w * i as f64).cos()).abs())
        .fold(0.0, f64::max);
    (err, (a * a + b * b).sqrt())
}

/// Counts as "the audio thread" once it runs a device's process.
struct RtMark;
impl Processor for RtMark {
    fn prepare(&self, _: f64, _: usize) {}
    fn process(&self, _: &mut [f32], _: &mut [f32]) {
        RT.with(|c| c.set(true));
    }
    fn state(&self) -> Vec<u8> {
        Vec::new()
    }
    fn set_state(&self, _: &[u8]) {}
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
#[ignore]
fn m11_stress_rebuilds() {
    guard();
    let p = Probe::new();
    let mut v = vec![];
    for i in 0..20 {
        let mut t = track(&format!("T{i}"), 0);
        t.plugins.push(util(0.0));
        if i > 0 {
            t.input = Input::None;
        }
        v.push(t);
    }
    v.push(master());
    let mut app = start_app(v, probe_cfg(), vec![]);
    // A marker device on the Master so the allocation counter knows the audio thread.
    let mark = Arc::new(Device {
        path: "mark".into(),
        cid: String::new(),
        name: "Mark".into(),
        kind: DevKind::Utility,
        enabled: AtomicBool::new(true),
        busy_ns: Default::default(),
        invalid: Default::default(),
        imp: Box::new(RtMark),
    });
    let mi = app.chans.len() - 1;
    app.chans[mi]
        .s
        .plugins
        .push(PluginDesc::builtin(BUILTIN_UTILITY, "Utility"));
    app.chans[mi].live.push(Live::Dev(mark));
    app.need_rebuild = true;
    run(&mut || app.tick(), 300);
    let sr = app.audio.as_ref().unwrap().info().sr;
    let x0 = p.sh.xruns.load(Ordering::Relaxed);
    let (a0, f0) = (RT_ALLOCS.load(Ordering::Relaxed), RT_FREES.load(Ordering::Relaxed));
    let mut k = 0u32;
    let mut rebuilds = 0u32;
    let mut worst: f64 = 0.0;
    let mut amp_min: f64 = 1.0;
    let mut finite = true;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(20) {
        let r = record(
            &p,
            &mut || {
                // Every 50 ms (ticks are 20 ms apart: every 2nd/3rd tick) one structural change on
                // strips other than T0.
                k += 1;
                if k.is_multiple_of(2) {
                    match (k / 2) % 4 {
                        0 => {
                            app.queue(Cmd::InsertDev(BrowserTarget { strip: 10, chain: None }, util(-3.0)));
                        }
                        1 => {
                            let last = app.chans[10].s.plugins.len() - 1;
                            app.queue(Cmd::DeleteDev(DevLoc {
                                strip: 10,
                                dev: last,
                                chain: None,
                            }));
                        }
                        2 => app.chans.swap(5, 6),
                        _ => {
                            app.chans.swap(5, 6);
                        }
                    }
                    if (k / 2) % 4 >= 2 {
                        app.need_rebuild = true;
                    }
                    bubbleton::ui::ops::run(&mut app);
                    rebuilds += 1;
                }
                app.tick();
            },
            0,
            3500,
        );
        finite &= r[0].iter().chain(&r[1]).all(|x| x.is_finite());
        let (e, a) = sine_error(&r[0], sr);
        worst = worst.max(e);
        amp_min = amp_min.min(a);
    }
    let (a1, f1) = (RT_ALLOCS.load(Ordering::Relaxed), RT_FREES.load(Ordering::Relaxed));
    let xr = p.sh.xruns.load(Ordering::Relaxed) - x0;
    let cpu = app.engine.cpu.get();
    eprintln!(
        "m11 20 s, {rebuilds} structural changes: finite {finite}; T0's sine: max error {worst:.6} (amp {amp_min:.4}); xruns {xr}; audio-thread allocs {} frees {}; cpu {:.1} %; status {:?}",
        a1 - a0,
        f1 - f0,
        cpu * 100.0,
        app.status
    );
    stop_app(app);
    assert!(finite, "NaN/inf in the output");
    assert_eq!(a1 - a0, 0, "audio thread allocated");
    assert_eq!(f1 - f0, 0, "audio thread freed");
    assert!(
        worst < 1e-4,
        "click on an unchanged strip at a rebuild: max error {worst}"
    );
}

// ---------------------------------------------------------------------------------------------
// m12. wolf-shaper VST2; a plugin that fails to load mid-session

#[test]
#[ignore]
fn m12_wolf_shaper_and_failed_load() {
    guard();
    let p = Probe::new();
    let inp = sine_rms(0.25);
    let mut t = track("T1", 0);
    t.plugins = vec![
        util(-6.0),
        plugin(&format!("{FIX}/wolf-shaper/lib/vst/wolf-shaper-vst.so")),
        util(0.0),
    ];
    let mut app = start_app(vec![t, master()], probe_cfg(), vec![]);
    assert!(
        matches!(app.chans[0].live.get(1), Some(Live::Dev(_))),
        "wolf-shaper did not load: {:?}",
        app.status
    );
    let lv = measure(&p, &mut || app.tick(), 500, 400);
    eprintln!(
        "m12.1 Utility -6 -> wolf-shaper (default curve) -> Utility: L {:.3} dB R {:.3} dB (input {:.3}), finite {}",
        db(lv.rms[0]),
        db(lv.rms[1]),
        db(inp),
        lv.finite
    );
    assert!(lv.finite && db(lv.rms[0]) > -40.0);
    let before = lv.rms[0];
    app.queue(Cmd::InsertDev(
        BrowserTarget { strip: 0, chain: None },
        plugin("/nonexistent/broken-plugin.so"),
    ));
    bubbleton::ui::ops::run(&mut app);
    let lv = measure(&p, &mut || app.tick(), 300, 400);
    eprintln!(
        "m12.2 after a failing insert: status {:?}; devices {}; level L {:.3} dB (before {:.3})",
        app.status,
        app.chans[0].s.plugins.len(),
        db(lv.rms[0]),
        db(before)
    );
    assert!(
        lv.finite && (db(lv.rms[0]) - db(before)).abs() < 0.05,
        "chain changed after a failed load"
    );
    stop_app(app);
}

// ---------------------------------------------------------------------------------------------
// s. start and stop the app many times, the stop at random moments (shutdown hangs).
// `STRESS_CYCLES` (default 4) cycles; `STRESS_SEED` picks the random sequence. A phase that
// takes more than 20 s (start: 60 s) is a hang: the watchdog prints it and raises SIGTRAP when
// `STRESS_TRAP` is set (run under gdb to get every thread's backtrace), else aborts.

/// Watchdog state: phase label and its start, in ms since `WD_EPOCH`; 0 = idle.
static WD_PHASE: Mutex<(&'static str, u64, u64)> = Mutex::new(("", 0, 0));
static WD_EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn wd_now() -> u64 {
    WD_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

fn wd_enter(phase: &'static str, limit_s: u64) {
    *WD_PHASE.lock() = (phase, wd_now(), limit_s * 1000);
}

fn wd_leave() {
    WD_PHASE.lock().1 = 0;
}

fn wd_spawn(cycle: Arc<AtomicU32>) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let (phase, t0, limit) = *WD_PHASE.lock();
            if t0 != 0 && wd_now() - t0 > limit {
                eprintln!(
                    "HANG: phase {phase:?} of cycle {} has run {} ms",
                    cycle.load(Ordering::Relaxed),
                    wd_now() - t0
                );
                if let Some(gdb) = std::env::var_os("STRESS_GDB") {
                    let pid = std::process::id().to_string();
                    let out = std::process::Command::new(gdb)
                        .args([
                            "-q",
                            "-batch",
                            "-p",
                            &pid,
                            "-ex",
                            "set pagination off",
                            "-ex",
                            "thread apply all bt",
                        ])
                        .output();
                    match out {
                        Ok(o) => eprintln!(
                            "{}{}",
                            String::from_utf8_lossy(&o.stdout),
                            String::from_utf8_lossy(&o.stderr)
                        ),
                        Err(e) => eprintln!("gdb: {e}"),
                    }
                }
                if std::env::var_os("STRESS_TRAP").is_some() {
                    // SAFETY: raising a signal on our own process.
                    unsafe { libc::raise(libc::SIGTRAP) };
                    std::thread::sleep(Duration::from_secs(5));
                }
                std::process::abort();
            }
        }
    });
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn write_session(strips: Vec<Strip>, cfg: AudioCfg) {
    let (mut s, _) = bubbleton::persist::load_session_from(std::path::Path::new("/nonexistent/session.json"));
    s.strips = strips;
    s.audio = cfg;
    s.plugins = vec![Entry {
        name: "x".into(),
        path: "builtin:utility".into(),
        cid: String::new(),
        vst3: false,
    }];
    s.plugin_dirs = Vec::new();
    s.autostart_set = true;
    s.seen_version = bubbleton::model::VERSION.into();
    bubbleton::persist::save_session(&s).expect("session written");
}

fn stress_session(rng: &mut Rng) -> Vec<Strip> {
    let mut t1 = track("T1", 0);
    t1.plugins.push(rack2(vec![util(-6.0)], vec![util(-12.0)]));
    let mut v = vec![t1];
    if rng.below(2) == 0 {
        let mut t2 = track("T2", 0);
        t2.plugins
            .push(plugin(&format!("{FIX}/zam-plugins/lib/vst3/ZamComp.vst3")));
        if rng.below(2) == 0 {
            t2.plugins
                .push(plugin(&format!("{FIX}/zam-plugins/lib/vst/ZamComp-vst.so")));
        }
        v.push(t2);
    }
    if rng.below(2) == 0 {
        let mut t3 = track("T3", 0);
        t3.input = Input::Stereo(0);
        t3.in_dev = "Test Source".into();
        t3.out = Out::Ext(Input::Stereo(0));
        t3.out_dev = "Test Sink 2".into();
        t3.plugins.push(util(-3.0));
        v.push(t3);
    }
    let mut mm = master();
    mm.plugins.push(rack2(vec![util(-6.0)], vec![util(-12.0)]));
    v.push(mm);
    ids(&mut v);
    v
}

fn set_quantum(q: u32) {
    pw_tool(&[
        "pw-metadata",
        "-n",
        "settings",
        "0",
        "clock.force-quantum",
        &q.to_string(),
    ]);
}

#[test]
#[ignore]
fn s_shutdown_stress() {
    guard();
    let cycles: u32 = std::env::var("STRESS_CYCLES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4);
    let seed: u64 = std::env::var("STRESS_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x9e37_79b9_7f4a_7c15);
    let mut rng = Rng(seed | 1);
    let cycle = Arc::new(AtomicU32::new(0));
    if std::env::var_os("STRESS_GDB").is_some() {
        // SAFETY: lets the watchdog's gdb attach to this process (Yama ptrace_scope 1).
        unsafe { libc::prctl(libc::PR_SET_PTRACER, libc::PR_SET_PTRACER_ANY, 0, 0, 0) };
    }
    wd_spawn(cycle.clone());
    let mut p = Some(Probe::new());
    let mut stats = [0u32; 7];
    let mut worst = Duration::ZERO;
    for n in 0..cycles {
        cycle.store(n, Ordering::Relaxed);
        if rng.below(6) == 0 {
            wd_enter("probe restart", 20);
            drop(p.take());
            p = Some(Probe::new());
        }
        let strips = stress_session(&mut rng);
        let has_t3 = strips.iter().any(|s| s.name == "T3");
        write_session(strips, probe_cfg());
        let mode = rng.below(7) as usize;
        stats[mode] += 1;
        wd_enter("App::new", 60);
        let mut app = App::new();
        wd_enter("start", 60);
        let running = |app: &mut App| {
            let t0 = Instant::now();
            while (app.audio.is_none() || app.loading) && t0.elapsed() < Duration::from_secs(30) {
                app.tick();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(app.audio.is_some(), "audio did not start: {:?}", app.status);
        };
        let mut quantum = None;
        match mode {
            // Right after start-up: the loader is running, no audio yet.
            0 => {}
            // A few ticks: the loader may finish and audio may be starting.
            1 => {
                for _ in 0..rng.below(40) {
                    app.tick();
                    std::thread::sleep(Duration::from_millis(rng.below(15)));
                }
            }
            // Audio just started.
            2 => running(&mut app),
            // A structural change, then stop at once.
            3 => {
                running(&mut app);
                app.chans[0].s.plugins.push(util(-1.0));
                app.touch_structure();
                app.tick();
            }
            // Extra device groups change (set_extra), then stop at once.
            4 => {
                running(&mut app);
                let k = app.chans.len() - 1;
                app.chans[0].s.out = Out::Ext(Input::Stereo(0));
                app.chans[0].s.out_dev = if has_t3 {
                    "Test Sink".into()
                } else {
                    "Test Sink 2".into()
                };
                app.chans[k.saturating_sub(1)].s.in_dev = "Test Source 2".into();
                app.touch_structure();
                app.tick();
            }
            // The server's quantum changes while running (audio plays on), stop at a
            // random moment around it.
            5 => {
                running(&mut app);
                let q = [128u32, 512, 1024, 64][rng.below(4) as usize];
                let delay = rng.below(300);
                quantum = Some(std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(delay));
                    set_quantum(q);
                }));
                let t0 = Instant::now();
                let dur = Duration::from_millis(rng.below(600));
                while t0.elapsed() < dur {
                    app.tick();
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            // Running with the probe recording, as the measuring tests do.
            _ => {
                running(&mut app);
                if let Some(p) = &p {
                    let ms = 50 + rng.below(400);
                    let _ = record(p, &mut || app.tick(), rng.below(300), ms);
                }
            }
        }
        wd_enter("stop", 20);
        let t0 = Instant::now();
        // Sometimes the probe goes at the same moment, as at the end of a test.
        // `STRESS_NO_PROBE_RACE` leaves this out: it is what reproduces the libjack hang in
        // `jack_deactivate` (see the report), which then wedges every JACK client of the process.
        let race = std::env::var_os("STRESS_NO_PROBE_RACE").is_none() && rng.below(5) == 0;
        let gone = race
            .then(|| p.take())
            .flatten()
            .map(|q| std::thread::spawn(move || drop(q)));
        stop_app(app);
        let took = t0.elapsed();
        worst = worst.max(took);
        if let Some(h) = gone {
            // Test side: the probe's own close, not the app's.
            wd_enter("probe drop (test side)", 20);
            h.join().unwrap();
            p = Some(Probe::new());
        }
        wd_leave();
        if let Some(h) = quantum {
            h.join().unwrap();
            set_quantum(0);
        }
        eprintln!("cycle {n} mode {mode} stop {took:?}");
    }
    eprintln!("s: {cycles} cycles clean, modes {stats:?}, slowest stop {worst:?}");
}
