//! IR Capture device and the one global capture session. Spec: `fx-ir` sections
//! 2.9 to 2.13. Uses `dsp::wav` and `dsp::resample`.
//!
//! The session is shared by every IR Capture device. The audio thread sees only atomics and the
//! record buffers, which it try-locks and never resizes; buffers are allocated and freed on the
//! UI thread (`start_capture`, `ui_tick`).
use crate::device::{Param, Processor};
use crate::dsp::{resample::resample, wav};
use parking_lot::Mutex;
use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// "Save At" choices: text and rate in Hz (0 = the engine rate at capture time).
pub const RATES: [(&str, f64); 6] = [
    ("Project", 0.0),
    ("44.1 kHz", 44100.0),
    ("48 kHz", 48000.0),
    ("88.2 kHz", 88200.0),
    ("96 kHz", 96000.0),
    ("192 kHz", 192000.0),
];

const IDLE: u8 = 0;
const ARMED: u8 = 1;
const CAPTURING: u8 = 2;
const DONE: u8 = 3;
const ONLY_ONE: u8 = 4;

const DEFAULT_RATE: f64 = 48000.0;

const TXT_CAPTURING: &str = "Capturing...";
const TXT_NO_AUDIO: &str = "IR Capture got no audio. Is its track on, and are both IR Capture devices switched on?";
const TXT_ONLY_ONE: &str = "Only one IR Capture is running. Add a second one after the plugin you want to capture.";
const TXT_NOTHING: &str =
    "Nothing reached the second IR Capture. Put them in this order on one track: IR Capture, your plugin, IR Capture.";
const TXT_CLIPPED: &str = ". It clipped: save as 32-bit float instead";

/// Session state number (0 idle, 1 armed, 2 capturing, 3 done, 4 only one device).
static STATE: AtomicU8 = AtomicU8::new(IDLE);
/// Id of the source device, 0 = none.
static SOURCE: AtomicUsize = AtomicUsize::new(0);
/// Samples the source has processed since it sent the impulse.
static SRC_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Recording length `n` in samples.
static CAP_N: AtomicUsize = AtomicUsize::new(0);
/// Capture rate (f64 bits).
static CAP_RATE: AtomicU64 = AtomicU64::new(DEFAULT_RATE.to_bits());
/// Source of device ids; ids start at 1 so that 0 means "no source".
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

struct Rec {
    l: Vec<f32>,
    r: Vec<f32>,
    pos: usize,
}

/// Record buffers. The audio thread only try-locks this.
static REC: Mutex<Rec> = parking_lot::const_mutex(Rec {
    l: Vec::new(),
    r: Vec::new(),
    pos: 0,
});

/// UI-thread part of the session.
struct Session {
    status: String,
    started: Option<Instant>,
    save_rate: f64,
    float: bool,
}

static SESSION: Mutex<Session> = parking_lot::const_mutex(Session {
    status: String::new(),
    started: None,
    save_rate: 0.0,
    float: true,
});

pub struct IrCapture {
    id: usize,
    params: [Param; 3],
    /// Engine rate from the last `prepare` (f64 bits).
    rate: AtomicU64,
}

impl Default for IrCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl IrCapture {
    pub fn new() -> IrCapture {
        IrCapture {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            params: [
                Param::new("Length", "s", 0.1, 10.0, 2.0),
                Param::new("Save At", "rate", 0.0, 5.0, 0.0),
                Param::new("Format", "fmt", 0.0, 1.0, 1.0),
            ],
            rate: AtomicU64::new(DEFAULT_RATE.to_bits()),
        }
    }

    /// UI thread: the "Capture IR" click on this device. Ignored while a capture is armed or
    /// running, and while a finished one waits for the next [`ui_tick`] to save it.
    pub fn start_capture(&self) {
        start_at(self, Instant::now());
    }

    fn engine_rate(&self) -> f64 {
        f64::from_bits(self.rate.load(Ordering::Relaxed))
    }

    /// Audio thread, state 2.
    fn capturing(&self, l: &mut [f32], r: &mut [f32]) {
        let n_b = l.len();
        if SOURCE.load(Ordering::Acquire) == self.id {
            let count = SRC_COUNT.load(Ordering::Relaxed) + n_b;
            SRC_COUNT.store(count, Ordering::Relaxed);
            let rate = f64::from_bits(CAP_RATE.load(Ordering::Relaxed));
            if count > CAP_N.load(Ordering::Relaxed) + rate.floor() as usize {
                let _ = STATE.compare_exchange(CAPTURING, ONLY_ONE, Ordering::AcqRel, Ordering::Relaxed);
            }
        } else if let Some(mut rec) = REC.try_lock() {
            let Rec { l: rl, r: rr, pos } = &mut *rec;
            let k = n_b
                .min(rl.len().saturating_sub(*pos))
                .min(rr.len().saturating_sub(*pos));
            rl[*pos..*pos + k].copy_from_slice(&l[..k]);
            rr[*pos..*pos + k].copy_from_slice(&r[..k]);
            *pos += k;
            if *pos >= rl.len() {
                let _ = STATE.compare_exchange(CAPTURING, DONE, Ordering::AcqRel, Ordering::Relaxed);
            }
        }
        l.fill(0.0);
        r.fill(0.0);
    }
}

fn start_at(dev: &IrCapture, now: Instant) {
    // Starting replaces the record buffers and the session's save settings, so it may only
    // leave states that hold nothing to keep: IDLE, or ONLY_ONE (a failed session with no
    // recording). DONE holds a finished recording until `tick` saves it (at most a frame later),
    // so a click then is refused rather than throwing the recording away. The audio thread
    // never leaves IDLE, DONE or ONLY_ONE, so this check cannot go stale before the store
    // below; every other transition is a compare-exchange or happens on this thread.
    if matches!(STATE.load(Ordering::Acquire), ARMED | CAPTURING | DONE) {
        return;
    }
    let fe = dev.engine_rate();
    let n = ((fe * dev.params[0].get() as f64).floor() as usize).max(64);
    let idx = (dev.params[1].get().round().max(0.0) as usize).min(5);
    {
        let mut rec = REC.lock();
        rec.l = vec![0.0; n];
        rec.r = vec![0.0; n];
        rec.pos = 0;
    }
    {
        let mut s = SESSION.lock();
        s.status = TXT_CAPTURING.to_string();
        s.started = Some(now);
        s.save_rate = RATES[idx].1;
        s.float = dev.params[2].get() >= 0.5;
    }
    CAP_N.store(n, Ordering::Relaxed);
    CAP_RATE.store(fe.to_bits(), Ordering::Relaxed);
    SOURCE.store(0, Ordering::Relaxed);
    SRC_COUNT.store(0, Ordering::Relaxed);
    STATE.store(ARMED, Ordering::Release);
}

/// True while the global session is armed or capturing (the button then reads "Capturing...").
pub fn is_capturing() -> bool {
    matches!(STATE.load(Ordering::Acquire), ARMED | CAPTURING)
}

/// Global capture status text shared by every IR Capture panel; "" before the first capture.
pub fn status() -> String {
    SESSION.lock().status.clone()
}

/// UI thread, once per frame: time-out, "only one device" and "done" handling. When a capture
/// is done it turns the recording into the WAV file and updates the status text.
pub fn ui_tick() {
    tick(crate::paths::ir_dir, Instant::now());
}

/// [`ui_tick`] with the IR folder and the clock given. The folder is only looked up when a file
/// is about to be written.
fn tick(dir: impl FnOnce() -> PathBuf, now: Instant) {
    match STATE.load(Ordering::Acquire) {
        ARMED => {
            let started = SESSION.lock().started;
            let timed_out = started.is_some_and(|t| now.saturating_duration_since(t).as_secs() > 2);
            if timed_out
                && STATE
                    .compare_exchange(ARMED, IDLE, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                take_buffers();
                SESSION.lock().status = TXT_NO_AUDIO.to_string();
            }
        }
        CAPTURING => {
            // No audio reaches the session any more (the source device was deleted or its
            // track switched off, with no second device recording): give up once the source
            // would have finished on its own. The original stays in "Capturing..." until
            // restart; this is a deliberate difference.
            let started = SESSION.lock().started;
            let n = CAP_N.load(Ordering::Relaxed);
            let rate = f64::from_bits(CAP_RATE.load(Ordering::Relaxed));
            let late = started.is_some_and(|t| now.saturating_duration_since(t) > capture_deadline(n, rate));
            if late
                && STATE
                    .compare_exchange(CAPTURING, IDLE, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                take_buffers();
                CAP_RATE.store(DEFAULT_RATE.to_bits(), Ordering::Relaxed);
                SESSION.lock().status = TXT_NO_AUDIO.to_string();
            }
        }
        ONLY_ONE => {
            STATE.store(IDLE, Ordering::Release);
            take_buffers();
            SESSION.lock().status = TXT_ONLY_ONE.to_string();
        }
        DONE => {
            let (l, r) = take_buffers();
            let cap_rate = f64::from_bits(CAP_RATE.swap(DEFAULT_RATE.to_bits(), Ordering::Relaxed));
            STATE.store(IDLE, Ordering::Release);
            let (save_rate, float) = {
                let s = SESSION.lock();
                (s.save_rate, s.float)
            };
            let text = match render(l, r, cap_rate, save_rate) {
                Ok(ir) => save(&dir(), &ir, float),
                Err(e) => e,
            };
            SESSION.lock().status = text;
        }
        _ => {}
    }
}

/// Longest a capture of `n` samples at `rate` can take in real time before the UI gives up:
/// the recording, the source's own one-second limit, and two seconds of margin.
fn capture_deadline(n: usize, rate: f64) -> Duration {
    let rate = if rate > 0.0 { rate } else { DEFAULT_RATE };
    Duration::from_secs_f64(n as f64 / rate + 3.0)
}

/// Takes the record buffers out of the session (freeing them here, on the UI thread).
fn take_buffers() -> (Vec<f32>, Vec<f32>) {
    let mut rec = REC.lock();
    rec.pos = 0;
    (std::mem::take(&mut rec.l), std::mem::take(&mut rec.r))
}

/// A finished impulse response, before it is written.
struct Rendered {
    l: Vec<f32>,
    r: Vec<f32>,
    mono: bool,
    /// Rate of `l` and `r`.
    fs: f64,
}

/// Spec 2.10 steps 1 to 5. The error is the status text.
fn render(mut l: Vec<f32>, mut r: Vec<f32>, cap_rate: f64, save_rate: f64) -> Result<Rendered, String> {
    // A non-finite sample from the captured plugin reads as silence: `max` would skip it in the
    // peak, and the resampler would smear it over its neighbours into the saved file.
    l.iter_mut()
        .chain(r.iter_mut())
        .for_each(|x| *x = if x.is_finite() { *x * 2.0 } else { 0.0 });
    let peak = l.iter().chain(&r).fold(0.0f32, |m, x| m.max(x.abs()));
    if peak < 1e-6 {
        return Err(TXT_NOTHING.to_string());
    }
    let thr = peak * 1e-6;
    let len = l.len().min(r.len());
    let last = (0..len).rev().find(|&i| l[i].abs().max(r[i].abs()) > thr);
    let end = last.map_or(0, |i| i + 1).max(64).min(len);
    l.truncate(end);
    r.truncate(end);
    let mono = l.iter().zip(&r).all(|(a, b)| (a - b).abs() <= thr);
    let fs = if save_rate > 0.0 { save_rate } else { cap_rate };
    Ok(Rendered {
        l: resample(&l, cap_rate, fs),
        r: resample(&r, cap_rate, fs),
        mono,
        fs,
    })
}

/// First free `Captured IR {:03}.wav` in `dir`.
fn free_name(dir: &Path) -> PathBuf {
    let mut i: u64 = 1;
    loop {
        let p = dir.join(format!("Captured IR {i:03}.wav"));
        if !p.exists() {
            return p;
        }
        i += 1;
    }
}

/// Spec 2.10 steps 6 to 10. Returns the status text.
fn save(dir: &Path, ir: &Rendered, float: bool) -> String {
    if let Err(e) = std::fs::create_dir_all(dir) {
        return format!("Couldn't create {}: {e}", dir.display());
    }
    let path = free_name(dir);
    let chans: Vec<&[f32]> = if ir.mono { vec![&ir.l] } else { vec![&ir.l, &ir.r] };
    let fmt = if float {
        wav::Format::Float32
    } else {
        wav::Format::Pcm24
    };
    if let Err(e) = wav::write(&path, ir.fs.round() as u32, &chans, fmt) {
        return format!("Couldn't save the IR: {e}");
    }
    let clipped = !float && ir.l.iter().chain(&ir.r).any(|x| x.abs() > 1.0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!(
        "Saved {name} ({} kHz, {}, {}, {:.2} s){}",
        ir.fs / 1000.0,
        if float { "32-bit float" } else { "24-bit" },
        if ir.mono { "mono" } else { "stereo" },
        ir.l.len() as f64 / ir.fs,
        if clipped { TXT_CLIPPED } else { "" },
    )
}

impl Processor for IrCapture {
    fn is_busy(&self) -> bool {
        is_capturing()
    }

    fn prepare(&self, sr: f64, _max_block: usize) {
        self.rate.store(sr.to_bits(), Ordering::Relaxed);
    }

    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        let n = l.len().min(r.len());
        let (l, r) = (&mut l[..n], &mut r[..n]);
        match STATE.load(Ordering::Acquire) {
            ARMED => {
                if STATE
                    .compare_exchange(ARMED, CAPTURING, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    SOURCE.store(self.id, Ordering::Release);
                    SRC_COUNT.store(n, Ordering::Relaxed);
                    l.fill(0.0);
                    r.fill(0.0);
                    if n > 0 {
                        l[0] = 0.5;
                        r[0] = 0.5;
                    }
                }
            }
            CAPTURING => self.capturing(l, r),
            _ => {}
        }
    }

    fn params(&self) -> &[Param] {
        &self.params
    }

    fn state(&self) -> Vec<u8> {
        super::params_state(&self.params)
    }

    fn set_state(&self, bytes: &[u8]) {
        super::set_params_state(&self.params, bytes);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{hex_decode, hex_encode};

    /// The session is global: scenario tests take this lock.
    static SERIAL: Mutex<()> = parking_lot::const_mutex(());

    fn dev(rate: f64, length: f32) -> IrCapture {
        let d = IrCapture::new();
        d.prepare(rate, 64);
        d.params[0].set(length);
        d
    }

    fn reset() {
        STATE.store(IDLE, Ordering::Release);
        take_buffers();
        SESSION.lock().status.clear();
    }

    fn no_dir() -> PathBuf {
        panic!("no file is written in this test")
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bubbleton-ircapture-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// Gain 0.5 and a 3-sample delay, across blocks.
    struct Fake {
        hist: [[f32; 3]; 2],
    }

    impl Fake {
        fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
            for (c, buf) in [l, r].into_iter().enumerate() {
                for x in buf.iter_mut() {
                    let h = &mut self.hist[c];
                    let out = h[0];
                    *h = [h[1], h[2], *x * 0.5];
                    *x = out;
                }
            }
        }
    }

    #[test]
    fn state_bytes() {
        let d = IrCapture::new();
        assert_eq!(hex_encode(&d.state()), "00000040000000000000803f");
        let e = IrCapture::new();
        e.set_state(&hex_decode("0000a0400000a0400000000000"));
        assert_eq!(e.params[0].get(), 5.0);
        assert_eq!(e.params[1].get(), 5.0);
        assert_eq!(e.params[2].get(), 0.0);
        d.set_state(&e.state());
        assert_eq!(d.state(), e.state());
    }

    #[test]
    fn arming_capture_wakes_an_idle_strip_even_with_silent_output() {
        use crate::device::Live;
        use crate::model::{BUILTIN_IRCAPTURE, PluginDesc};
        let _g = SERIAL.lock();
        reset();
        let mut app = crate::ui::App::blank(crate::model::Session::default());
        let desc = PluginDesc::builtin(BUILTIN_IRCAPTURE, "IR Capture");
        let source = app.load_device(&desc).unwrap();
        let sink = app.load_device(&desc).unwrap();
        app.chans[0].s.plugins = vec![desc.clone(), desc];
        app.chans[0].live = vec![Live::Dev(source.clone()), Live::Dev(sink)];
        app.rebuild_engine();
        let parked = &app.chans[0].meter.parked;
        let mut engine = app.engine.engine.lock();
        engine.process(&[], &mut [], 1_440_000, &[]);
        assert!(parked.load(Ordering::Relaxed));
        source.imp.as_any().downcast_ref::<IrCapture>().unwrap().start_capture();
        engine.process(&[], &mut [], 128, &[]);
        assert!(!parked.load(Ordering::Relaxed));
        assert_eq!(STATE.load(Ordering::Acquire), CAPTURING);
        reset();
    }

    #[test]
    fn two_devices_capture() {
        let _g = SERIAL.lock();
        reset();
        let a = dev(48000.0, 0.1);
        let b = dev(48000.0, 0.1);
        let mut fake = Fake { hist: [[0.0; 3]; 2] };
        a.start_capture();
        assert!(is_capturing());
        assert!(a.is_busy() && b.is_busy());
        assert_eq!(status(), "Capturing...");
        let (mut l, mut r) = (vec![0.0f32; 64], vec![0.0f32; 64]);
        let mut first = true;
        for _ in 0..200 {
            l.fill(0.1);
            r.fill(0.1);
            a.process(&mut l, &mut r);
            if first {
                assert_eq!(l[0], 0.5);
                assert!(l[1..].iter().all(|&x| x == 0.0));
                first = false;
            }
            fake.process(&mut l, &mut r);
            b.process(&mut l, &mut r);
            if STATE.load(Ordering::Acquire) == DONE {
                break;
            }
            assert!(l.iter().chain(&r).all(|&x| x == 0.0), "silence while capturing");
        }
        assert_eq!(STATE.load(Ordering::Acquire), DONE);
        assert!(!is_capturing());
        assert!(!a.is_busy() && !b.is_busy());
        // Done: both devices pass audio through.
        l.fill(0.3);
        a.process(&mut l, &mut r);
        assert_eq!(l[5], 0.3);

        let (rl, rr) = {
            let rec = REC.lock();
            (rec.l.clone(), rec.r.clone())
        };
        assert_eq!(rl.len(), 4800);
        assert_eq!(rl[3], 0.25);
        let ir = render(rl, rr, 48000.0, 0.0).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ir.l[3], 0.5);
        assert_eq!(ir.l.len(), 64);
        assert!(ir.mono);

        let dir = temp_dir("two");
        tick(|| dir.clone(), Instant::now());
        assert_eq!(STATE.load(Ordering::Acquire), IDLE);
        assert_eq!(
            status(),
            "Saved Captured IR 001.wav (48 kHz, 32-bit float, mono, 0.00 s)"
        );
        assert!(dir.join("Captured IR 001.wav").exists());
        let _ = std::fs::remove_dir_all(&dir);

        // Saving at another rate, 24-bit, stereo (L and R differ).
        let mut l2 = vec![0.0f32; 4800];
        let mut r2 = vec![0.0f32; 4800];
        l2[0] = 0.5;
        r2[100] = 0.25;
        let ir = render(l2, r2, 48000.0, RATES[4].1).unwrap_or_else(|e| panic!("{e}"));
        assert!(!ir.mono);
        assert_eq!(ir.l.len(), 202);
        let dir = temp_dir("stereo");
        assert_eq!(
            save(&dir, &ir, false),
            "Saved Captured IR 001.wav (96 kHz, 24-bit, stereo, 0.00 s)"
        );
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            render(vec![0.0; 64], vec![0.0; 64], 48000.0, 0.0).err().as_deref(),
            Some(TXT_NOTHING)
        );
        reset();
    }

    #[test]
    fn only_one_device() {
        let _g = SERIAL.lock();
        reset();
        let a = dev(48000.0, 0.1);
        a.start_capture();
        let (mut l, mut r) = (vec![0.0f32; 64], vec![0.0f32; 64]);
        let mut blocks = 0;
        while STATE.load(Ordering::Acquire) != ONLY_ONE {
            a.process(&mut l, &mut r);
            blocks += 1;
            assert!(blocks < 2000);
        }
        // counter = 64 * blocks must first exceed 4800 + 48000.
        assert_eq!(blocks, (4800 + 48000) / 64 + 1);
        tick(no_dir, Instant::now());
        assert_eq!(STATE.load(Ordering::Acquire), IDLE);
        assert_eq!(status(), TXT_ONLY_ONE);
        reset();
    }

    #[test]
    fn no_audio_time_out() {
        let _g = SERIAL.lock();
        reset();
        let a = dev(48000.0, 2.0);
        let t0 = Instant::now();
        start_at(&a, t0);
        // A click while armed is ignored.
        a.params[0].set(1.0);
        a.start_capture();
        assert_eq!(REC.lock().l.len(), 96000);
        tick(no_dir, t0 + Duration::from_millis(2999));
        assert!(is_capturing());
        tick(no_dir, t0 + Duration::from_secs(3));
        assert!(!is_capturing());
        assert_eq!(status(), TXT_NO_AUDIO);
        reset();
    }

    /// The source device deleted during a capture, no second device: the session returns to
    /// idle after the deadline instead of staying in "Capturing..." (open point of the spec).
    #[test]
    fn source_deleted_while_capturing_times_out() {
        let _g = SERIAL.lock();
        reset();
        let t0 = Instant::now();
        {
            // The source device, deleted at the end of this block.
            let a = dev(48000.0, 2.0);
            start_at(&a, t0);
            let (mut l, mut r) = (vec![0.0f32; 64], vec![0.0f32; 64]);
            a.process(&mut l, &mut r);
            assert_eq!(STATE.load(Ordering::Acquire), CAPTURING);
        }
        assert_eq!(capture_deadline(96000, 48000.0), Duration::from_secs(5));
        tick(no_dir, t0 + Duration::from_millis(4999));
        assert!(is_capturing());
        assert_eq!(status(), TXT_CAPTURING);
        tick(no_dir, t0 + Duration::from_millis(5001));
        assert!(!is_capturing());
        assert_eq!(status(), TXT_NO_AUDIO);
        assert!(REC.lock().l.is_empty());
        // A new capture can start afterwards.
        let b = dev(48000.0, 0.1);
        b.start_capture();
        assert!(is_capturing());
        reset();
    }

    /// A FIR "plugin" with `(delay, gain)` taps per channel. Keeps the whole input history
    /// (test only).
    struct Fir {
        taps: [Vec<(usize, f32)>; 2],
        hist: [Vec<f32>; 2],
    }

    impl Fir {
        fn new(tl: &[(usize, f32)], tr: &[(usize, f32)]) -> Fir {
            Fir {
                taps: [tl.to_vec(), tr.to_vec()],
                hist: [Vec::new(), Vec::new()],
            }
        }
        fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
            for (c, buf) in [l, r].into_iter().enumerate() {
                for x in buf.iter_mut() {
                    self.hist[c].push(*x);
                    let n = self.hist[c].len() - 1;
                    *x = self.taps[c]
                        .iter()
                        .filter(|(d, _)| *d <= n)
                        .map(|(d, g)| g * self.hist[c][n - d])
                        .sum();
                }
            }
        }
    }

    /// Runs source, system, recorder block by block until the session is done or reports only
    /// one device. `each` runs after every block. Returns the number of blocks.
    fn run(
        a: &IrCapture,
        b: &IrCapture,
        sys: &mut dyn FnMut(&mut [f32], &mut [f32]),
        block: usize,
        each: &mut dyn FnMut(usize),
    ) -> usize {
        let (mut l, mut r) = (vec![0.0f32; block], vec![0.0f32; block]);
        for i in 0..10_000 {
            l.fill(0.1);
            r.fill(-0.1);
            a.process(&mut l, &mut r);
            sys(&mut l, &mut r);
            b.process(&mut l, &mut r);
            assert!(l.iter().chain(&r).all(|&x| x == 0.0), "silence while capturing");
            each(i);
            if matches!(STATE.load(Ordering::Acquire), DONE | ONLY_ONE) {
                return i + 1;
            }
        }
        panic!("capture never finished");
    }

    #[test]
    fn captures_into_files() {
        let _g = SERIAL.lock();
        reset();
        let dir = temp_dir("files");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Captured IR 001.wav"), b"").unwrap();
        let a = dev(44100.0, 0.1);
        let b = dev(44100.0, 0.1);

        // Idle: pass-through.
        let (mut l, mut r) = (vec![0.25f32; 16], vec![-0.5f32; 16]);
        a.process(&mut l, &mut r);
        assert!(l.iter().all(|&x| x == 0.25) && r.iter().all(|&x| x == -0.5));

        // 1. A short stereo FIR, float, Save At "Project". n = floor(44100 * 0.1) = 4410, which
        // is not a multiple of the block, so the last copy is partial.
        let hl = [(2, 0.5), (5, -0.25), (9, 0.125)];
        let hr = [(0, 0.75), (3, 0.5)];
        let mut fir = Fir::new(&hl, &hr);
        a.start_capture();
        let ptr = REC.lock().l.as_ptr();
        let blocks = run(&a, &b, &mut |l, r| fir.process(l, r), 100, &mut |i| {
            if i == 0 {
                // A click while capturing is ignored; a rate change does not touch the capture.
                b.params[0].set(1.0);
                b.start_capture();
                a.prepare(96000.0, 64);
            }
        });
        assert_eq!(blocks, 45);
        assert_eq!(STATE.load(Ordering::Acquire), DONE);
        {
            let rec = REC.lock();
            assert_eq!(rec.l.len(), 4410);
            assert_eq!(rec.l.as_ptr(), ptr, "no reallocation while capturing");
        }
        let d = dir.clone();
        tick(move || d, Instant::now());
        assert_eq!(
            status(),
            "Saved Captured IR 002.wav (44.1 kHz, 32-bit float, stereo, 0.00 s)"
        );
        let w = wav::read(&dir.join("Captured IR 002.wav")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((w.rate, w.channels.len(), w.channels[0].len()), (44100, 2, 64));
        let mut want = [vec![0.0f32; 64], vec![0.0f32; 64]];
        for (c, taps) in [&hl[..], &hr[..]].into_iter().enumerate() {
            for &(k, g) in taps {
                want[c][k] = g;
            }
        }
        assert_eq!(w.channels[0], want[0]);
        assert_eq!(w.channels[1], want[1]);
        a.prepare(44100.0, 64);

        // 2. A pure delay of 7 samples, 24-bit, Save At 48 kHz: mono, resampled to
        // ceil(64 * 48000 / 44100) = 70 frames, peak near 7 * 48000 / 44100 = 7.6.
        let mut delay = Fir::new(&[(7, 1.0)], &[(7, 1.0)]);
        a.params[1].set(2.0);
        a.params[2].set(0.0);
        a.start_capture();
        run(&a, &b, &mut |l, r| delay.process(l, r), 64, &mut |_| {});
        let d = dir.clone();
        tick(move || d, Instant::now());
        assert_eq!(status(), "Saved Captured IR 003.wav (48 kHz, 24-bit, mono, 0.00 s)");
        let w = wav::read(&dir.join("Captured IR 003.wav")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((w.rate, w.channels.len(), w.channels[0].len()), (48000, 1, 70));
        let peak = (0..70)
            .max_by(|&i, &j| w.channels[0][i].abs().total_cmp(&w.channels[0][j].abs()))
            .unwrap();
        assert!(peak == 7 || peak == 8, "peak at {peak}");
        let want = resample(
            &{
                let mut v = vec![0.0f32; 64];
                v[7] = 1.0;
                v
            },
            44100.0,
            48000.0,
        );
        for (x, y) in w.channels[0].iter().zip(&want) {
            // Quantisation step 2^-23 plus the 8388607 vs 8388608 scale difference.
            assert!((x - y).abs() <= 2.0 / 8388607.0, "{x} vs {y}");
        }

        // 3. Gain 4 in 24-bit clips (recorded 2.0, times 2 = 4.0).
        let mut loud = Fir::new(&[(0, 4.0)], &[(0, 4.0)]);
        a.params[1].set(0.0);
        a.start_capture();
        run(&a, &b, &mut |l, r| loud.process(l, r), 64, &mut |_| {});
        let d = dir.clone();
        tick(move || d, Instant::now());
        assert_eq!(
            status(),
            "Saved Captured IR 004.wav (44.1 kHz, 24-bit, mono, 0.00 s). It clipped: save as 32-bit float instead"
        );

        // 4. Nothing reaches the recorder: no file.
        a.start_capture();
        run(
            &a,
            &b,
            &mut |l, r| {
                l.fill(0.0);
                r.fill(0.0)
            },
            64,
            &mut |_| {},
        );
        tick(no_dir, Instant::now());
        assert_eq!(status(), TXT_NOTHING);
        assert!(!dir.join("Captured IR 005.wav").exists());

        // 5. The folder cannot be created (a file is in the way).
        let blocker = dir.join("file");
        std::fs::write(&blocker, b"").unwrap();
        let mut one = Fir::new(&[(0, 1.0)], &[(0, 1.0)]);
        a.start_capture();
        run(&a, &b, &mut |l, r| one.process(l, r), 64, &mut |_| {});
        let target = blocker.join("sub");
        let t = target.clone();
        tick(move || t, Instant::now());
        assert!(
            status().starts_with(&format!("Couldn't create {}: ", target.display())),
            "{}",
            status()
        );
        assert_eq!(STATE.load(Ordering::Acquire), IDLE);

        let _ = std::fs::remove_dir_all(&dir);
        reset();
    }

    #[test]
    fn file_numbering() {
        let dir = temp_dir("num");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(free_name(&dir), dir.join("Captured IR 001.wav"));
        std::fs::write(dir.join("Captured IR 001.wav"), b"").unwrap();
        std::fs::write(dir.join("Captured IR 003.wav"), b"").unwrap();
        assert_eq!(free_name(&dir), dir.join("Captured IR 002.wav"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn click_while_done_keeps_the_finished_capture() {
        let _g = SERIAL.lock();
        reset();
        let a = dev(48000.0, 0.1);
        {
            let mut rec = REC.lock();
            rec.l = vec![0.0; 4800];
            rec.r = vec![0.0; 4800];
            rec.l[3] = 0.25;
            rec.r[3] = 0.25;
            rec.pos = 4800;
        }
        CAP_RATE.store(48000f64.to_bits(), Ordering::Relaxed);
        STATE.store(DONE, Ordering::Release);
        a.start_capture();
        let dir = temp_dir("done-click");
        tick(|| dir.clone(), Instant::now());
        let saved = dir.join("Captured IR 001.wav").exists();
        let _ = std::fs::remove_dir_all(&dir);
        reset();
        assert!(saved, "the finished capture was discarded by the click");
    }

    #[test]
    fn a_click_starts_again_once_nothing_is_left_to_keep() {
        let _g = SERIAL.lock();
        reset();
        let a = dev(48000.0, 0.1);
        // ONLY_ONE holds no recording: a click starts a new capture straight away.
        STATE.store(ONLY_ONE, Ordering::Release);
        a.start_capture();
        assert_eq!(STATE.load(Ordering::Acquire), ARMED);
        assert_eq!(REC.lock().l.len(), 4800);
        // DONE: the click is refused, the recording stays; after the save a click starts.
        REC.lock().l[3] = 0.25;
        STATE.store(DONE, Ordering::Release);
        a.params[0].set(1.0);
        a.start_capture();
        assert_eq!(STATE.load(Ordering::Acquire), DONE);
        let rec = REC.lock();
        assert_eq!((rec.l.len(), rec.l[3]), (4800, 0.25));
        drop(rec);
        let dir = temp_dir("done-then-click");
        tick(|| dir.clone(), Instant::now());
        let saved = dir.join("Captured IR 001.wav").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(saved && status().starts_with("Saved"), "{}", status());
        a.start_capture();
        assert_eq!(STATE.load(Ordering::Acquire), ARMED);
        assert_eq!(REC.lock().l.len(), 48000);
        reset();
    }

    #[test]
    fn non_finite_captured_samples_render_as_silence() {
        let mut l = vec![0.0f32; 4800];
        l[0] = 0.5;
        l[50] = f32::NAN;
        l[60] = f32::INFINITY;
        let mut r = l.clone();
        r[70] = f32::NEG_INFINITY;
        // Resampled, so a NaN would spread over the sinc's width around it.
        let ir = render(l, r, 48000.0, RATES[4].1).unwrap_or_else(|e| panic!("{e}"));
        assert!(ir.l.iter().chain(&ir.r).all(|v| v.is_finite()));
        assert!(ir.mono, "the non-finite samples differ, their silence does not");
        let clean = render(
            [vec![0.5], vec![0.0; 4799]].concat(),
            [vec![0.5], vec![0.0; 4799]].concat(),
            48000.0,
            RATES[4].1,
        );
        assert_eq!(ir.l, clean.unwrap_or_else(|e| panic!("{e}")).l);
    }
}
