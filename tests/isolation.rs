//! Plugins in their own processes: a hostile plugin (`clap_fixture.c`) crashes or freezes on
//! command, and the device it belongs to must pass its input on, come back once by itself, and
//! never allocate or click on the audio thread.
#![cfg(target_os = "linux")]
mod common;
use bubbleton::device::{self, DeviceRef, Health};
use bubbleton::model::PluginDesc;
use bubbleton::plugin::clap::{LATENCY_CHANGED, PLUGIN_EDITED};
use bubbleton::plugin::isolated;
use common::{build_clap, realtime::without_allocating};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

const RATE: f64 = 48000.0;
const BLOCK: usize = 256;

// Places and faults, as in the fixture. `ARMED` faults fire every time.
const PROCESS: u32 = 1;
const MAIN: u32 = 2;
const LOAD: u32 = 4;
const THREAD: u32 = 5;
const STATE: u32 = 6;
const SEGV: u32 = 1;
const ABORT: u32 = 2;
const EXIT: u32 = 3;
const HEAP: u32 = 4;
const LOOP: u32 = 5;
const ARMED: u32 = 0x100;

/// A folder with one copy of the test plugin. Tests take turns: health and edits are global.
struct Rig {
    dir: PathBuf,
    path: PathBuf,
    _turn: parking_lot::MutexGuard<'static, ()>,
}

static TURN: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

impl Rig {
    /// `None` without a C compiler.
    fn new(name: &str) -> Option<Rig> {
        let turn = TURN.lock();
        isolated::enable(Some(env!("CARGO_BIN_EXE_bubbleton").into()));
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Relaxed);
        let dir = std::env::temp_dir().join(format!("bubbleton-isolation-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(dir.join(format!("{name}.cmd")), [0; 12]).unwrap();
        build_clap(&path).then_some(Rig { dir, path, _turn: turn })
    }

    fn desc(&self, state: &str) -> PluginDesc {
        let mut d = PluginDesc::builtin(&self.path.to_string_lossy(), "Test plugin");
        d.state = state.into();
        d
    }

    fn load(&self, state: &str) -> DeviceRef {
        // The plugin of the device before must not take the next fault.
        isolated::wait_closed();
        device::load(&self.desc(state), RATE, BLOCK).unwrap()
    }

    /// Makes the plugin fail at the next pass through `place`.
    fn fail(&self, place: u32, fault: u32) {
        let f = std::fs::File::options()
            .write(true)
            .open(format!("{}.cmd", self.path.display()))
            .unwrap();
        f.write_all_at(&fault.to_le_bytes(), 4).unwrap();
        f.write_all_at(&place.to_le_bytes(), 0).unwrap();
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// One callback with a constant input of 1. Its deadline is that of a much longer block, so that
/// a busy test machine does not make a healthy plugin late.
fn block(dev: &DeviceRef) -> [f32; BLOCK] {
    let (mut l, mut r) = ([1.0; BLOCK], [1.0; BLOCK]);
    without_allocating(|| {
        isolated::callback_begin(0, BLOCK * 20, RATE);
        dev.imp.process(&mut l, &mut r);
        isolated::callback_end();
    });
    assert_eq!(l, r);
    l
}

/// Plays until the output has settled at `level`. Returns everything played.
fn play_until(dev: &DeviceRef, level: f32) -> Vec<f32> {
    let mut all = Vec::new();
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let out = block(dev);
        all.extend_from_slice(&out);
        if out.iter().all(|x| (x - level).abs() < 1e-6) {
            return all;
        }
        assert!(Instant::now() < end, "stuck at {}, not {level}", out[BLOCK - 1]);
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The output moves between two levels in no less than about 5 ms, and never leaves them.
fn assert_no_click(from: f32, sound: &[f32], low: f32, high: f32) {
    let mut last = from;
    for (i, &x) in sound.iter().enumerate() {
        assert!((low - 1e-4..=high + 1e-4).contains(&x), "sample {i} is {x}");
        assert!((x - last).abs() < 0.01, "a click at sample {i}: {last} to {x}");
        last = x;
    }
}

fn wait_health(dev: &DeviceRef, what: &str, ok: impl Fn(&Health) -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !ok(&dev.imp.health()) {
        assert!(Instant::now() < end, "{what}: still {:?}", dev.imp.health());
        isolated::poll();
        block(dev);
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn an_effect_that_fails_in_audio_passes_its_input_on_and_comes_back() {
    let Some(rig) = Rig::new("Hostile.clap") else { return };
    // Gain 0x40 / 256 = 0.25.
    for fault in [SEGV, ABORT, EXIT, HEAP, LOOP] {
        let dev = rig.load("40");
        assert_eq!(dev.imp.latency_samples(), 64);
        play_until(&dev, 0.25);
        rig.fail(PROCESS, fault);
        if fault == HEAP {
            // Damage to the heap may go unnoticed for long. No crash is as good as one.
            let sound: Vec<f32> = (0..200)
                .flat_map(|_| {
                    std::thread::sleep(Duration::from_millis(1));
                    block(&dev)
                })
                .collect();
            assert_no_click(0.25, &sound, 0.25, 1.0);
            continue;
        }
        assert_no_click(0.25, &play_until(&dev, 1.0), 0.25, 1.0);
        // The delay stays compensated while the plugin is away.
        assert_eq!(dev.imp.latency_samples(), 64);
        let back = play_until(&dev, 0.25);
        assert_no_click(1.0, &back, 0.25, 1.0);
        assert_eq!(dev.imp.health(), Health::Running, "fault {fault}");
        // Told once, however quick the restart was.
        assert!(dev.imp.take_restart().is_some(), "fault {fault}");
        assert_eq!(dev.imp.take_restart(), None);
        // The warning stays until it is dismissed.
        assert!(
            dev.imp.warning().unwrap().ends_with("and was started again"),
            "fault {fault}"
        );
        dev.imp.dismiss_crash();
        assert_eq!(dev.imp.warning(), None);
        assert_eq!(dev.imp.state(), [0x40]);
    }
}

/// The engine cuts a callback longer than its block into pieces. A plugin that freezes in the
/// first one must leave time for all the others, not only for the rest of its own piece.
#[test]
fn a_frozen_plugin_leaves_time_for_the_rest_of_a_cut_callback() {
    let Some(rig) = Rig::new("Hostile.clap") else { return };
    let dev = rig.load("40");
    play_until(&dev, 0.25);
    // Eight pieces in a period of 170 ms, each with 8 ms of other work after the plugin.
    let frames = BLOCK * 32;
    let callback = || {
        let t0 = Instant::now();
        isolated::callback_begin(0, frames, RATE);
        for _ in 0..8 {
            let (mut l, mut r) = ([1.0; BLOCK], [1.0; BLOCK]);
            dev.imp.process(&mut l, &mut r);
            std::thread::sleep(Duration::from_millis(8));
        }
        isolated::callback_end();
        t0.elapsed()
    };
    callback();
    callback();
    rig.fail(PROCESS, LOOP);
    let took = callback();
    let period = Duration::from_secs_f64(frames as f64 / RATE);
    // It was waited for, and everything still fitted.
    assert!(took > period / 2 && took < period, "{took:?} of {period:?}");
}

#[test]
fn a_second_failure_leaves_it_bypassed_until_reload() {
    let Some(rig) = Rig::new("Hostile.clap") else { return };
    let dev = rig.load("");
    dev.imp.set_state(&[0x40]);
    play_until(&dev, 0.25);
    for health in ["restarting", "crashed"] {
        rig.fail(PROCESS, SEGV);
        play_until(&dev, 1.0);
        if health == "restarting" {
            play_until(&dev, 0.25);
        }
    }
    wait_health(&dev, "second crash", |h| matches!(h, Health::Crashed(_)));
    assert!(dev.imp.health().trouble().unwrap().contains("crashed"));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(block(&dev), [1.0; BLOCK]);
    // The saved state is still there for the session, and changes to it are kept.
    assert_eq!(dev.imp.state(), [0x40]);
    dev.imp.set_state(&[0x80]);
    dev.imp.reload();
    assert_no_click(1.0, &play_until(&dev, 0.5), 0.5, 1.0);
    assert_eq!(dev.imp.health(), Health::Running);
    // After a reload by hand one automatic restart is allowed again.
    rig.fail(PROCESS, SEGV);
    play_until(&dev, 1.0);
    play_until(&dev, 0.5);
}

#[test]
fn a_reload_by_hand_leaves_the_automatic_restart() {
    let Some(rig) = Rig::new("Hostile.clap") else { return };
    let dev = rig.load("40");
    play_until(&dev, 0.25);
    dev.imp.reload();
    play_until(&dev, 1.0);
    play_until(&dev, 0.25);
    assert_eq!(dev.imp.warning(), None, "a reload is not a crash");
    rig.fail(PROCESS, SEGV);
    play_until(&dev, 1.0);
    play_until(&dev, 0.25);
}

/// A logout sends SIGTERM to all processes. The mixer must still get the plugins' last edits.
#[test]
fn a_plugin_outlives_the_signals_of_a_logout() {
    let Some(rig) = Rig::new("Hostile.clap") else { return };
    let dev = rig.load("40");
    play_until(&dev, 0.25);
    let me = std::process::id().to_string();
    let mut told = 0;
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let stat = std::fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
        // "pid (name) state parent ..."
        let parent = stat.rsplit(") ").next().and_then(|s| s.split(' ').nth(1));
        if parent == Some(me.as_str()) {
            for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                // SAFETY: a child of this test.
                unsafe { libc::kill(name.parse().unwrap(), signal) };
            }
            told += 1;
        }
    }
    assert!(told > 0);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(block(&dev), [0.25; BLOCK]);
    assert_eq!(dev.imp.state(), [0x40]);
    assert_eq!(dev.imp.health(), Health::Running);
}

#[test]
fn a_dead_instrument_is_silent() {
    let Some(rig) = Rig::new("HostileSynth.clap") else {
        return;
    };
    let dev = rig.load("");
    assert!(dev.imp.is_instrument());
    assert!(block(&dev).iter().any(|&x| x > 0.4));
    rig.fail(PROCESS, ARMED | SEGV);
    let end = play_until(&dev, 0.0);
    assert!(end.iter().all(|x| x.abs() <= 0.51));
    wait_health(&dev, "crash", |h| matches!(h, Health::Crashed(_)));
    assert_eq!(block(&dev), [0.0; BLOCK]);
}

#[test]
fn a_frozen_main_thread_keeps_the_sound() {
    let Some(rig) = Rig::new("Hostile.clap") else { return };
    let dev = rig.load("40");
    play_until(&dev, 0.25);
    rig.fail(MAIN, LOOP);
    std::thread::sleep(Duration::from_millis(100));
    let asked = Instant::now();
    assert_eq!(dev.imp.state(), [0x40]);
    assert!(asked.elapsed() < Duration::from_secs(4));
    assert_eq!(dev.imp.health(), Health::NotAnswering);
    // The interface is held up once, not at every call.
    let asked = Instant::now();
    dev.imp.state();
    dev.imp.open_editor();
    dev.imp.close_editor();
    assert!(asked.elapsed() < Duration::from_millis(200));
    assert_eq!(block(&dev), [0.25; BLOCK]);
    dev.imp.reload();
    play_until(&dev, 1.0);
    play_until(&dev, 0.25);
    assert_eq!(dev.imp.health(), Health::Running);
}

#[test]
fn a_crash_outside_audio_is_survived() {
    let Some(rig) = Rig::new("Hostile.clap") else { return };
    for (place, fault) in [(MAIN, SEGV), (MAIN, EXIT), (THREAD, ABORT), (STATE, SEGV)] {
        let dev = rig.load("40");
        play_until(&dev, 0.25);
        rig.fail(place, fault);
        // The last known state, also when reading it is what kills the plugin.
        assert_eq!(dev.imp.state(), [0x40]);
        play_until(&dev, 1.0);
        play_until(&dev, 0.25);
    }
}

#[test]
fn a_crash_while_loading_still_gives_a_device() {
    let Some(rig) = Rig::new("Hostile.clap") else { return };
    // Once: the second start works.
    rig.fail(LOAD, SEGV);
    let dev = rig.load("40");
    LATENCY_CHANGED.store(false, Relaxed);
    play_until(&dev, 0.25);
    drop(dev);
    // Every time: bypassed, with its state kept for the session.
    rig.fail(LOAD, ARMED | ABORT);
    let dev = rig.load("40");
    wait_health(&dev, "crash", |h| matches!(h, Health::Crashed(_)));
    assert_eq!(dev.name, "Test plugin");
    assert_eq!(dev.imp.state(), [0x40]);
    assert_eq!(play_until(&dev, 1.0).last(), Some(&1.0));
    rig.fail(0, 0);
    dev.imp.reload();
    play_until(&dev, 0.25);
    assert!(LATENCY_CHANGED.load(Relaxed), "the delay compensation must follow");
}

#[test]
fn a_file_that_is_no_plugin_is_an_error() {
    let Some(rig) = Rig::new("Hostile.clap") else { return };
    let mut desc = rig.desc("");
    desc.path = rig.dir.join("missing.clap").to_string_lossy().into_owned();
    assert!(device::load(&desc, RATE, BLOCK).is_err());
}

/// The same plugin as `clap_audio_state_and_lifecycle` in `scan_probe.rs`, which checks every
/// event, key sample and lifecycle call it is given.
#[test]
fn midi_sidechain_state_latency_and_edits_cross_over() {
    let Some(rig) = Rig::new("Gain.CLAP") else { return };
    let mut desc = rig.desc("02ab");
    desc.name.clear();
    desc.cid = "org.example.gain".into();
    let dev = device::load(&desc, RATE, 4).unwrap();
    assert_eq!((dev.name.as_str(), dev.cid.as_str()), ("Gain", "org.example.gain"));
    let wait = |what: &str, ok: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(5);
        while !ok() {
            assert!(Instant::now() < end, "{what}");
            isolated::poll();
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    LATENCY_CHANGED.store(false, Relaxed);
    wait("latency", &|| dev.imp.latency_samples() == 37);
    assert!(dev.imp.has_sidechain());
    assert!(!dev.imp.is_instrument());
    dev.imp.set_sidechain_active(true);
    // The switch is a message of its own, before this answer.
    assert_eq!(dev.imp.state(), [2, 0xab]);
    let (mut l, mut r) = ([1.0; 7], [3.0; 7]);
    without_allocating(|| {
        dev.imp
            .midi(&[[0x93, 60, 127], [0x83, 60, 42], [0x93, 60, 0], [0xb3, 7, 99]]);
        dev.imp
            .process_with_sidechain(&mut l, &mut r, Some((&[0.25; 7], &[-0.5; 7])));
    });
    assert_eq!((l, r), ([2.25; 7], [5.5; 7]));
    dev.imp.set_sidechain_active(false);
    dev.imp.set_state(&[3, 0xab]);
    dev.imp
        .process_with_sidechain(&mut l, &mut r, Some((&[1.0; 7], &[2.0; 7])));
    assert_eq!((l, r), ([6.75; 7], [16.5; 7]));
    // The plugin restarts itself with another latency.
    LATENCY_CHANGED.store(false, Relaxed);
    dev.imp.midi(&[[0xb0, 1, 0]]);
    dev.imp.process(&mut l[..4], &mut r[..4]);
    wait("new latency", &|| dev.imp.latency_samples() == 38);
    assert!(LATENCY_CHANGED.load(Relaxed));
    // An edit made by the plugin.
    PLUGIN_EDITED.store(false, Relaxed);
    dev.imp.midi(&[[0xb0, 3, 0]]);
    dev.imp.process(&mut l[..4], &mut r[..4]);
    wait("edit", &|| PLUGIN_EDITED.load(Relaxed));
    assert_eq!(dev.imp.state(), [5, 0xab]);
    // Dropping the device closes the plugin in order: the last letter is its destroy call.
    drop(dev);
    let asked = Instant::now();
    isolated::wait_closed();
    assert!(asked.elapsed() < Duration::from_secs(2));
    let trace = std::fs::read_to_string(rig.dir.join("Gain.CLAP.events")).unwrap();
    assert!(trace.ends_with("DX\n"), "{trace:?}");
}
