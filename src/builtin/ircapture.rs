//! IR Capture device and the one global capture session. Spec: `fx-ir` sections 2.9 to 2.13,
//! with the measurement of `model-misc` 2.3: the first device plays a periodic noise, the second
//! records one period of what comes back, and the IR is the circular deconvolution of the two.
//! Uses `dsp::wav` and `dsp::resample`.
//!
//! The session is shared by every IR Capture device. The audio thread sees only atomics and the
//! excitation and record buffers, which it try-locks and never resizes; buffers are allocated
//! and freed on the UI thread (`start_capture`, `ui_tick`).
use crate::device::{Param, Processor};
use crate::dsp::{resample::resample, wav};
use parking_lot::Mutex;
use rustfft::{FftPlanner, num_complex::Complex64};
use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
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
/// The engine was prepared again at another rate or block size during a capture.
const INTERRUPTED: u8 = 5;

const DEFAULT_RATE: f64 = 48000.0;

/// Seed of the xorshift32 generator that draws the excitation's phases.
const SEED: u32 = 0x2545_F491;
/// RMS level of the excitation, -20 dBFS.
const LEVEL: f64 = 0.1;

const TXT_NO_AUDIO: &str = "IR Capture got no audio. Is its track on, and are both IR Capture devices switched on?";
const TXT_ONLY_ONE: &str = "Only one IR Capture is running. Add a second one after the plugin you want to capture.";
const TXT_NOTHING: &str =
    "Nothing reached the second IR Capture. Put them in this order on one track: IR Capture, your plugin, IR Capture.";
const TXT_INTERRUPTED: &str = "The capture was interrupted. Try again.";

/// Session state number (0 idle, 1 armed, 2 capturing, 3 done, 4 only one device, 5 interrupted).
static STATE: AtomicU8 = AtomicU8::new(IDLE);
/// Id of the source device, 0 = none.
static SOURCE: AtomicUsize = AtomicUsize::new(0);
/// Id of the recording device (the first other IR Capture to run), 0 = none yet.
static RECORDER: AtomicUsize = AtomicUsize::new(0);
/// Set by the recorder in every block, cleared by the source: a source that finds it clear
/// runs alone.
static SEEN: AtomicBool = AtomicBool::new(false);
/// Samples the source has played since it took its role.
static SRC_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Period `n` of the excitation, in samples; also the recording length.
static CAP_N: AtomicUsize = AtomicUsize::new(0);
/// Warm-up before the recorded period: `k` whole periods.
static PRE: AtomicUsize = AtomicUsize::new(0);
/// Capture rate (f64 bits).
static CAP_RATE: AtomicU64 = AtomicU64::new(DEFAULT_RATE.to_bits());
/// Largest block size of the engine when the capture started.
static CAP_BLOCK: AtomicUsize = AtomicUsize::new(0);
/// Source of device ids; ids start at 1 so that 0 means "no device".
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

struct Rec {
    l: Vec<f32>,
    r: Vec<f32>,
}

/// Record buffers, one period long. The audio thread only try-locks this.
static REC: Mutex<Rec> = parking_lot::const_mutex(Rec {
    l: Vec::new(),
    r: Vec::new(),
});

/// One period of the excitation. The audio thread only try-locks this.
static EXC: Mutex<Vec<f32>> = parking_lot::const_mutex(Vec::new());

/// UI-thread part of the session.
struct Session {
    status: String,
    started: Option<Instant>,
    /// Length of the whole sequence in seconds.
    duration: f64,
    save_rate: f64,
    float: bool,
}

static SESSION: Mutex<Session> = parking_lot::const_mutex(Session {
    status: String::new(),
    started: None,
    duration: 0.0,
    save_rate: 0.0,
    float: true,
});

pub struct IrCapture {
    id: usize,
    params: [Param; 3],
    /// Engine rate from the last `prepare` (f64 bits).
    rate: AtomicU64,
    /// Largest block from the last `prepare`.
    block: AtomicUsize,
}

impl Default for IrCapture {
    fn default() -> Self {
        Self::new()
    }
}

/// Lengths of one capture: the period `n` and the warm-up `pre`, in samples, and the whole
/// sequence in seconds. `k = ceil(0.5 fe / n)` periods of warm-up give the system at least half
/// a second to settle; then one period is recorded and `k` more are waited for.
fn plan(fe: f64, length_s: f32) -> (usize, usize, f64) {
    let n = ((fe * length_s as f64).floor() as usize).max(64);
    let k = ((0.5 * fe / n as f64).ceil() as usize).max(1);
    let pre = k * n;
    (n, pre, (n + 2 * pre) as f64 / fe)
}

/// One period of the excitation: a flat spectrum (every bin of magnitude 1) with seeded random
/// phases, so the noise is periodic in `n` and every frequency is measured with the same
/// energy. RMS [`LEVEL`].
fn excitation(n: usize) -> Vec<f32> {
    let mut x = vec![Complex64::new(1.0, 0.0); n];
    let mut u = SEED;
    // Bins 0 and n/2 stay at 1; the others are mirrored so that the signal is real.
    for k in 1..n - n / 2 {
        u ^= u << 13;
        u ^= u >> 17;
        u ^= u << 5;
        let phi = std::f64::consts::TAU * u as f64 / 4_294_967_296.0;
        x[k] = Complex64::from_polar(1.0, phi);
        x[n - k] = x[k].conj();
    }
    FftPlanner::new().plan_fft_inverse(n).process(&mut x);
    let scale = LEVEL / (n as f64).sqrt();
    x.iter().map(|c| (c.re * scale) as f32).collect()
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
            block: AtomicUsize::new(0),
        }
    }

    /// UI thread: the "Capture IR" click on this device. Ignored while a capture is armed or
    /// running, and while a finished one waits for the next [`ui_tick`] to save it.
    pub fn start_capture(&self) {
        start_at(self, Instant::now());
    }

    fn engine_rate(&self) -> f64 {
        valid_rate(f64::from_bits(self.rate.load(Ordering::Relaxed)))
    }

    /// Audio thread, state 2. The source plays the excitation for `pre + n` samples, then
    /// silence; the recorder keeps the period from `pre` on. Every other output is silent.
    fn capturing(&self, l: &mut [f32], r: &mut [f32]) {
        let nb = l.len();
        let n = CAP_N.load(Ordering::Relaxed);
        let pre = PRE.load(Ordering::Relaxed);
        if SOURCE.load(Ordering::Acquire) == self.id {
            if !SEEN.swap(false, Ordering::AcqRel) {
                let _ = STATE.compare_exchange(CAPTURING, ONLY_ONE, Ordering::AcqRel, Ordering::Relaxed);
                l.fill(0.0);
                r.fill(0.0);
                return;
            }
            let c0 = SRC_COUNT.load(Ordering::Relaxed);
            match EXC.try_lock() {
                Some(exc) if exc.len() == n => {
                    for (i, (a, b)) in l.iter_mut().zip(r.iter_mut()).enumerate() {
                        let c = c0 + i;
                        let v = if c < pre + n { exc[c % n] } else { 0.0 };
                        *a = v;
                        *b = v;
                    }
                }
                _ => {
                    l.fill(0.0);
                    r.fill(0.0);
                }
            }
            SRC_COUNT.store(c0 + nb, Ordering::Release);
            return;
        }
        let recorder = match RECORDER.compare_exchange(0, self.id, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => true,
            Err(id) => id == self.id,
        };
        if recorder {
            SEEN.store(true, Ordering::Release);
            // The source ran first in this cycle, so its count already includes this block.
            let count = SRC_COUNT.load(Ordering::Acquire);
            if let Some(mut rec) = REC.try_lock() {
                let Rec { l: rl, r: rr } = &mut *rec;
                let len = rl.len().min(rr.len());
                for (i, (&a, &b)) in l.iter().zip(r.iter()).enumerate() {
                    if let Some(pos) = (count + i).checked_sub(nb + pre)
                        && pos < len
                    {
                        rl[pos] = a;
                        rr[pos] = b;
                    }
                }
            }
            if count >= n + 2 * pre {
                let _ = STATE.compare_exchange(CAPTURING, DONE, Ordering::AcqRel, Ordering::Relaxed);
            }
        }
        l.fill(0.0);
        r.fill(0.0);
    }
}

/// The rate a capture runs at: `sr`, or the default when it is not a usable rate.
fn valid_rate(sr: f64) -> f64 {
    if sr.is_finite() && sr > 0.0 { sr } else { DEFAULT_RATE }
}

fn start_at(dev: &IrCapture, now: Instant) {
    // Starting replaces the buffers and the session's save settings, so it may only leave
    // states that hold nothing to keep: IDLE, ONLY_ONE or INTERRUPTED (failed sessions with no
    // recording).
    // DONE holds a finished recording until `tick` saves it (at most a frame later), so a click
    // then is refused rather than throwing the recording away. The audio thread never leaves
    // IDLE, DONE, ONLY_ONE or INTERRUPTED, and `prepare` enters INTERRUPTED only from ARMED or
    // CAPTURING, so this check cannot go stale before the store below; every other transition
    // is a compare-exchange or happens on this thread.
    if matches!(STATE.load(Ordering::Acquire), ARMED | CAPTURING | DONE) {
        return;
    }
    let fe = dev.engine_rate();
    let (n, pre, duration) = plan(fe, dev.params[0].get());
    let idx = (dev.params[1].get().round().max(0.0) as usize).min(5);
    let exc = excitation(n);
    {
        let mut rec = REC.lock();
        rec.l = vec![0.0; n];
        rec.r = vec![0.0; n];
    }
    *EXC.lock() = exc;
    {
        let mut s = SESSION.lock();
        s.status = format!("Capturing, {duration:.1} s...");
        s.started = Some(now);
        s.duration = duration;
        s.save_rate = RATES[idx].1;
        s.float = dev.params[2].get() >= 0.5;
    }
    CAP_N.store(n, Ordering::Relaxed);
    PRE.store(pre, Ordering::Relaxed);
    CAP_RATE.store(fe.to_bits(), Ordering::Relaxed);
    CAP_BLOCK.store(dev.block.load(Ordering::Relaxed), Ordering::Relaxed);
    SOURCE.store(0, Ordering::Relaxed);
    RECORDER.store(0, Ordering::Relaxed);
    SEEN.store(false, Ordering::Relaxed);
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
            // The audio stopped reaching the session (a device deleted, its track switched off).
            let (started, duration) = {
                let s = SESSION.lock();
                (s.started, s.duration)
            };
            let late = started.is_some_and(|t| now.saturating_duration_since(t) > capture_deadline(duration));
            if late
                && STATE
                    .compare_exchange(CAPTURING, IDLE, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                take_buffers();
                CAP_RATE.store(DEFAULT_RATE.to_bits(), Ordering::Relaxed);
                SESSION.lock().status = TXT_INTERRUPTED.to_string();
            }
        }
        ONLY_ONE => {
            STATE.store(IDLE, Ordering::Release);
            take_buffers();
            SESSION.lock().status = TXT_ONLY_ONE.to_string();
        }
        INTERRUPTED => {
            STATE.store(IDLE, Ordering::Release);
            take_buffers();
            CAP_RATE.store(DEFAULT_RATE.to_bits(), Ordering::Relaxed);
            SESSION.lock().status = TXT_INTERRUPTED.to_string();
        }
        DONE => {
            let (exc, l, r) = take_buffers();
            let cap_rate = f64::from_bits(CAP_RATE.swap(DEFAULT_RATE.to_bits(), Ordering::Relaxed));
            STATE.store(IDLE, Ordering::Release);
            let (save_rate, float) = {
                let s = SESSION.lock();
                (s.save_rate, s.float)
            };
            let text = match render(&exc, l, r, cap_rate, save_rate) {
                Ok(ir) => save(&dir(), &ir, float),
                Err(e) => e,
            };
            SESSION.lock().status = text;
        }
        _ => {}
    }
}

/// Longest a capture of `duration` seconds may run before the UI gives up: one and a half times
/// the sequence plus five seconds.
fn capture_deadline(duration: f64) -> Duration {
    Duration::try_from_secs_f64(1.5 * duration + 5.0).unwrap_or(Duration::MAX)
}

/// Takes the excitation and the record buffers out of the session (freeing them here, on the
/// UI thread).
fn take_buffers() -> (Vec<f32>, Vec<f32>, Vec<f32>) {
    let exc = std::mem::take(&mut *EXC.lock());
    let mut rec = REC.lock();
    (exc, std::mem::take(&mut rec.l), std::mem::take(&mut rec.r))
}

/// A finished impulse response, before it is written.
struct Rendered {
    l: Vec<f32>,
    r: Vec<f32>,
    mono: bool,
    /// Rate of `l` and `r`.
    fs: f64,
}

/// The IR of each recorded period: `h = IFFT(Y conj(X) / |X|^2)`, with `X` the spectrum of the
/// excitation `s` and `Y` that of the recording, in f64. The excitation's bins all have the
/// same magnitude, so no regularisation is needed.
fn deconvolve(s: &[f32], recs: [&[f32]; 2]) -> [Vec<f32>; 2] {
    let n = s.len();
    if n == 0 || recs.iter().any(|y| y.len() != n) {
        return [vec![0.0; recs[0].len()], vec![0.0; recs[1].len()]];
    }
    let mut planner = FftPlanner::<f64>::new();
    let fwd = planner.plan_fft_forward(n);
    let inv = planner.plan_fft_inverse(n);
    let mut x: Vec<Complex64> = s.iter().map(|&v| Complex64::new(v as f64, 0.0)).collect();
    fwd.process(&mut x);
    recs.map(|y| {
        let mut h: Vec<Complex64> = y.iter().map(|&v| Complex64::new(v as f64, 0.0)).collect();
        fwd.process(&mut h);
        for (hk, xk) in h.iter_mut().zip(&x) {
            let den = xk.norm_sqr();
            *hk = if den > 0.0 {
                *hk * xk.conj() / den
            } else {
                Complex64::ZERO
            };
        }
        inv.process(&mut h);
        h.iter().map(|c| (c.re / n as f64) as f32).collect()
    })
}

/// Deconvolution, then spec 2.10 steps 2 to 5 (no extra gain). The error is the status text.
fn render(exc: &[f32], mut l: Vec<f32>, mut r: Vec<f32>, cap_rate: f64, save_rate: f64) -> Result<Rendered, String> {
    // A non-finite sample from the captured plugin reads as silence: the transform would spread
    // it over the whole response.
    l.iter_mut()
        .chain(r.iter_mut())
        .for_each(|x| *x = if x.is_finite() { *x } else { 0.0 });
    let [mut l, mut r] = deconvolve(exc, [&l, &r]);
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

/// Spec 2.10 steps 6 to 10. A 24-bit file is turned down by its peak when that is above full
/// scale, and the file records the gain so the IR Loader restores the level. Returns the
/// status text.
fn save(dir: &Path, ir: &Rendered, float: bool) -> String {
    if let Err(e) = std::fs::create_dir_all(dir) {
        return format!("Couldn't create {}: {e}", dir.display());
    }
    let path = free_name(dir);
    let chans: Vec<&[f32]> = if ir.mono { vec![&ir.l] } else { vec![&ir.l, &ir.r] };
    let (fmt, gain) = if float {
        (wav::Format::Float32, 1.0)
    } else {
        let peak = chans.iter().flat_map(|c| c.iter()).fold(0.0f32, |m, x| m.max(x.abs()));
        (wav::Format::Pcm24, peak.clamp(1.0, wav::MAX_GAIN))
    };
    if let Err(e) = wav::write_capture(&path, ir.fs.round() as u32, &chans, fmt, gain) {
        return format!("Couldn't save the IR: {e}");
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let turned_down = if gain > 1.0 {
        format!(
            ". Turned down {:.1} dB to fit in 24-bit: Bubbleton's IR Loader turns it back up, other programs won't",
            20.0 * gain.log10()
        )
    } else {
        String::new()
    };
    format!(
        "Saved {name} ({} kHz, {}, {}, {:.2} s){turned_down}",
        ir.fs / 1000.0,
        if float { "32-bit float" } else { "24-bit" },
        if ir.mono { "mono" } else { "stereo" },
        ir.l.len() as f64 / ir.fs,
    )
}

impl Processor for IrCapture {
    fn is_busy(&self) -> bool {
        is_capturing()
    }

    fn prepare(&self, sr: f64, max_block: usize) {
        self.rate.store(sr.to_bits(), Ordering::Relaxed);
        self.block.store(max_block, Ordering::Relaxed);
        // The excitation is planned in samples at the capture rate: after a change of rate the
        // recording would mix two rates and the file would carry the old one. A change of block
        // size restarts the audio in the same way. Every device is prepared again then, so any
        // one of them may end the capture; the UI tick reports it. STATE is read first: its
        // acquire makes the settings stored before arming visible.
        let state = STATE.load(Ordering::Acquire);
        if matches!(state, ARMED | CAPTURING)
            && (valid_rate(sr).to_bits() != CAP_RATE.load(Ordering::Relaxed)
                || max_block != CAP_BLOCK.load(Ordering::Relaxed))
        {
            // In this order, so a capture that leaves ARMED meanwhile is still caught.
            for from in [ARMED, CAPTURING] {
                let _ = STATE.compare_exchange(from, INTERRUPTED, Ordering::AcqRel, Ordering::Relaxed);
            }
        }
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
                    // The first block is silent: the recorder announces itself in it.
                    SOURCE.store(self.id, Ordering::Release);
                    l.fill(0.0);
                    r.fill(0.0);
                } else if STATE.load(Ordering::Acquire) == CAPTURING {
                    self.capturing(l, r);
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

    /// A unit impulse of `n` samples: deconvolving by it leaves a recording as it is.
    fn delta(n: usize) -> Vec<f32> {
        let mut v = vec![0.0; n];
        v[0] = 1.0;
        v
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
    fn sequence_lengths() {
        // n = max(floor(Length * fe), 64), k = ceil(0.5 fe / n), D = n (1 + 2k) / fe.
        assert_eq!(plan(48000.0, 2.0), (96000, 96000, 6.0));
        assert_eq!(plan(48000.0, 0.5), (24000, 24000, 1.5));
        assert_eq!(plan(48000.0, 0.1), (4800, 24000, 1.1));
        assert_eq!(plan(44100.0, 0.3), (13230, 26460, 66150.0 / 44100.0));
        assert_eq!(plan(48000.0, 0.0001), (64, 24000, 48064.0 / 48000.0));
        assert_eq!(capture_deadline(6.0), Duration::from_secs(14));
    }

    #[test]
    fn excitation_is_flat_seeded_noise_at_minus_20_db() {
        for n in [64, 65, 4410, 4800] {
            let s = excitation(n);
            assert_eq!(s.len(), n);
            let rms = (s.iter().map(|&x| x as f64 * x as f64).sum::<f64>() / n as f64).sqrt();
            assert!((rms - 0.1).abs() < 1e-6, "{n}: {rms}");
            let mut x: Vec<Complex64> = s.iter().map(|&v| Complex64::new(v as f64, 0.0)).collect();
            FftPlanner::new().plan_fft_forward(n).process(&mut x);
            let want = 0.1 * (n as f64).sqrt();
            assert!(
                x.iter().all(|c| (c.norm() - want).abs() < 1e-5 * want),
                "{n}: flat spectrum"
            );
            assert!((x[0].re - want).abs() < 1e-5 * want, "bin 0 is real");
            assert_eq!(excitation(n), s, "the same noise every time");
        }
        assert_ne!(excitation(4800)[..64], excitation(4801)[..64]);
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
        assert_eq!(status(), "Capturing, 1.1 s...");
        let exc = EXC.lock().clone();
        let (mut l, mut r) = (vec![0.0f32; 64], vec![0.0f32; 64]);
        let mut played = Vec::new();
        let mut blocks = 0;
        while STATE.load(Ordering::Acquire) != DONE {
            l.fill(0.1);
            r.fill(0.1);
            a.process(&mut l, &mut r);
            // Busy for the whole sequence; the strip stays silent.
            assert!(a.is_busy() && b.is_busy());
            assert_eq!(l, r);
            played.extend_from_slice(&l);
            fake.process(&mut l, &mut r);
            b.process(&mut l, &mut r);
            assert!(l.iter().chain(&r).all(|&x| x == 0.0), "silence while capturing");
            blocks += 1;
            assert!(blocks < 2000);
        }
        // One silent block, then 64 * 825 >= n + 2 pre = 52800 samples.
        assert_eq!(blocks, 826);
        assert!(played[..64].iter().all(|&x| x == 0.0));
        // k = 5 periods of warm-up, the recorded period, then silence.
        let (n, pre) = (4800, 24000);
        for (c, &x) in played[64..].iter().enumerate() {
            assert_eq!(x, if c < pre + n { exc[c % n] } else { 0.0 }, "sample {c}");
        }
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
        // One period of the system's steady output: the excitation, halved, 3 samples late.
        for (pos, &y) in rl.iter().enumerate() {
            assert_eq!(y, 0.5 * exc[(pos + n - 3) % n], "{pos}");
        }
        let ir = render(&exc, rl, rr, 48000.0, 0.0).unwrap_or_else(|e| panic!("{e}"));
        assert!((ir.l[3] - 0.5).abs() < 1e-6, "{}", ir.l[3]);
        assert!(ir.l.iter().enumerate().all(|(i, x)| i == 3 || x.abs() < 1e-7));
        assert_eq!(ir.l.len(), 64);
        assert!(ir.mono);

        let dir = temp_dir("two");
        tick(|| dir.clone(), Instant::now());
        assert_eq!(STATE.load(Ordering::Acquire), IDLE);
        assert_eq!(
            status(),
            "Saved Captured IR 001.wav (48 kHz, 32-bit float, mono, 0.00 s)"
        );
        let file = dir.join("Captured IR 001.wav");
        assert!(wav::is_capture(&file));
        assert_eq!(wav::read(&file).unwrap_or_else(|e| panic!("{e}")).gain, 1.0);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(EXC.lock().is_empty() && REC.lock().l.is_empty());

        // Saving at another rate, 24-bit, stereo (L and R differ).
        let mut l2 = vec![0.0f32; 4800];
        let mut r2 = vec![0.0f32; 4800];
        l2[0] = 0.5;
        r2[100] = 0.25;
        let ir = render(&delta(4800), l2, r2, 48000.0, RATES[4].1).unwrap_or_else(|e| panic!("{e}"));
        assert!(!ir.mono);
        assert_eq!(ir.l.len(), 202);
        let dir = temp_dir("stereo");
        assert_eq!(
            save(&dir, &ir, false),
            "Saved Captured IR 001.wav (96 kHz, 24-bit, stereo, 0.00 s)"
        );
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            render(&exc, vec![0.0; 4800], vec![0.0; 4800], 48000.0, 0.0)
                .err()
                .as_deref(),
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
        let (mut l, mut r) = (vec![0.5f32; 64], vec![0.5f32; 64]);
        // The silent first block, then no recorder announced itself.
        a.process(&mut l, &mut r);
        assert_eq!(STATE.load(Ordering::Acquire), CAPTURING);
        a.process(&mut l, &mut r);
        assert_eq!(STATE.load(Ordering::Acquire), ONLY_ONE);
        assert!(l.iter().chain(&r).all(|&x| x == 0.0));
        tick(no_dir, Instant::now());
        assert_eq!(STATE.load(Ordering::Acquire), IDLE);
        assert_eq!(status(), TXT_ONLY_ONE);
        reset();
    }

    /// A third IR Capture neither plays nor records, but is silent while the capture runs.
    #[test]
    fn a_third_device_stays_out_of_the_measurement() {
        let _g = SERIAL.lock();
        reset();
        let [a, b, c] = [0; 3].map(|_| dev(48000.0, 0.1));
        a.start_capture();
        let (mut l, mut r) = (vec![0.0f32; 64], vec![0.0f32; 64]);
        let mut third = (vec![0.7f32; 64], vec![0.7f32; 64]);
        while STATE.load(Ordering::Acquire) != DONE {
            a.process(&mut l, &mut r);
            b.process(&mut l, &mut r);
            // In its last block the recorder ends the session; c then runs after it.
            let running = STATE.load(Ordering::Acquire) == CAPTURING;
            third.0.fill(0.7);
            c.process(&mut third.0, &mut third.1);
            assert!(!running || third.0.iter().all(|&x| x == 0.0));
        }
        assert_eq!(RECORDER.load(Ordering::Acquire), b.id);
        let exc = EXC.lock().clone();
        assert_eq!(REC.lock().l, exc, "b recorded the excitation itself");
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
        assert_eq!(status(), "Capturing, 6.0 s...");
        tick(no_dir, t0 + Duration::from_millis(2999));
        assert!(is_capturing());
        tick(no_dir, t0 + Duration::from_secs(3));
        assert!(!is_capturing());
        assert_eq!(status(), TXT_NO_AUDIO);
        reset();
    }

    /// The source device deleted during a capture: the session returns to idle after
    /// 1.5 D + 5 s with the "interrupted" text.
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
        tick(no_dir, t0 + Duration::from_millis(13_999));
        assert!(is_capturing());
        assert_eq!(status(), "Capturing, 6.0 s...");
        tick(no_dir, t0 + Duration::from_millis(14_001));
        assert!(!is_capturing());
        assert_eq!(status(), TXT_INTERRUPTED);
        assert!(REC.lock().l.is_empty() && EXC.lock().is_empty());
        // A new capture can start afterwards.
        let b = dev(48000.0, 0.1);
        b.start_capture();
        assert!(is_capturing());
        reset();
    }

    /// The engine prepared again at another rate or block size while a capture is armed or
    /// running: the capture ends with the "interrupted" text and writes no file, since its
    /// samples would mix two rates under the old rate's label.
    #[test]
    fn rate_or_block_change_interrupts_the_capture() {
        let _g = SERIAL.lock();
        for (after, sr, block) in [
            (0, 96000.0, 64),
            (100, 96000.0, 64),
            (100, 48000.0, 128),
            (100, 44100.0, 64),
        ] {
            reset();
            let a = dev(48000.0, 0.5);
            let b = dev(48000.0, 0.5);
            a.start_capture();
            let (mut l, mut r) = (vec![0.0f32; 64], vec![0.0f32; 64]);
            for _ in 0..after {
                a.process(&mut l, &mut r);
                b.process(&mut l, &mut r);
            }
            assert!(is_capturing());
            // The same settings again leave it running (a device added meanwhile).
            dev(48000.0, 2.0);
            assert!(is_capturing());
            a.prepare(sr, block);
            b.prepare(sr, block);
            assert!(!is_capturing(), "after {after} blocks, {sr} Hz, {block}");
            // The device outputs pass through again, and nothing is recorded.
            l.fill(0.25);
            a.process(&mut l, &mut r);
            b.process(&mut l, &mut r);
            assert!(l.iter().all(|&x| x == 0.25));
            tick(no_dir, Instant::now());
            assert_eq!(STATE.load(Ordering::Acquire), IDLE);
            assert_eq!(status(), TXT_INTERRUPTED);
            assert!(REC.lock().l.is_empty() && EXC.lock().is_empty());
            // A new capture takes the new settings.
            a.start_capture();
            assert_eq!(f64::from_bits(CAP_RATE.load(Ordering::Relaxed)), valid_rate(sr));
            assert_eq!(CAP_BLOCK.load(Ordering::Relaxed), block);
            a.prepare(sr, block);
            assert!(is_capturing());
        }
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
        for i in 0..100_000 {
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

    fn assert_close(got: &[f32], want: &[f32], tol: f32) {
        assert_eq!(got.len(), want.len());
        for (i, (x, y)) in got.iter().zip(want).enumerate() {
            assert!((x - y).abs() <= tol, "{i}: {x} vs {y}");
        }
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

        // 1. A short stereo FIR, float, Save At "Project". n = floor(44100 * 0.1) = 4410 and
        // k = 5, so the sequence is 1 silent block and ceil(48510 / 100) more.
        let hl = [(2, 0.5), (5, -0.25), (9, 0.125)];
        let hr = [(0, 0.75), (3, 0.5)];
        let mut fir = Fir::new(&hl, &hr);
        a.start_capture();
        let ptr = REC.lock().l.as_ptr();
        let blocks = run(&a, &b, &mut |l, r| fir.process(l, r), 100, &mut |i| {
            if i == 0 {
                // A click while capturing is ignored, and so is a prepare at the same settings.
                b.params[0].set(1.0);
                b.start_capture();
                a.prepare(44100.0, 64);
            }
        });
        assert_eq!(blocks, 1 + 486);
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
        assert_close(&w.channels[0], &want[0], 1e-6);
        assert_close(&w.channels[1], &want[1], 1e-6);
        a.prepare(44100.0, 64);

        // 2. A delay of 7 samples at half level, 24-bit, Save At 48 kHz: mono, resampled to
        // ceil(64 * 48000 / 44100) = 70 frames, peak near 7 * 48000 / 44100 = 7.6.
        let mut delay = Fir::new(&[(7, 0.5)], &[(7, 0.5)]);
        a.params[1].set(2.0);
        a.params[2].set(0.0);
        a.start_capture();
        run(&a, &b, &mut |l, r| delay.process(l, r), 64, &mut |_| {});
        let d = dir.clone();
        tick(move || d, Instant::now());
        assert_eq!(status(), "Saved Captured IR 003.wav (48 kHz, 24-bit, mono, 0.00 s)");
        let w = wav::read(&dir.join("Captured IR 003.wav")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            (w.rate, w.channels.len(), w.channels[0].len(), w.gain),
            (48000, 1, 70, 1.0)
        );
        let peak = (0..70)
            .max_by(|&i, &j| w.channels[0][i].abs().total_cmp(&w.channels[0][j].abs()))
            .unwrap();
        assert!(peak == 7 || peak == 8, "peak at {peak}");
        let mut tap = vec![0.0f32; 64];
        tap[7] = 0.5;
        // Quantisation step 2^-23 plus the 8388607 vs 8388608 scale difference.
        assert_close(
            &w.channels[0],
            &resample(&tap, 44100.0, 48000.0),
            2.0 / 8388607.0 + 1e-6,
        );

        // 3. Gain 4 in 24-bit: turned down 12 dB to fit, and turned back up when read.
        let mut loud = Fir::new(&[(0, 4.0)], &[(0, 4.0)]);
        a.params[1].set(0.0);
        a.start_capture();
        run(&a, &b, &mut |l, r| loud.process(l, r), 64, &mut |_| {});
        let d = dir.clone();
        tick(move || d, Instant::now());
        assert_eq!(
            status(),
            "Saved Captured IR 004.wav (44.1 kHz, 24-bit, mono, 0.00 s). Turned down 12.0 dB to fit in 24-bit: \
             Bubbleton's IR Loader turns it back up, other programs won't"
        );
        let file = dir.join("Captured IR 004.wav");
        assert!(wav::is_capture(&file));
        let w = wav::read(&file).unwrap_or_else(|e| panic!("{e}"));
        assert!((w.gain - 4.0).abs() < 1e-5, "{}", w.gain);
        let mut want = vec![0.0f32; 64];
        want[0] = 4.0;
        assert_close(&w.channels[0], &want, 4.0 / 8388607.0 + 1e-5);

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

    /// Puts a finished recording of `n` samples (a tap at 3) into the session.
    fn finished(n: usize) {
        let mut rec = REC.lock();
        rec.l = vec![0.0; n];
        rec.r = vec![0.0; n];
        rec.l[3] = 0.25;
        rec.r[3] = 0.25;
        drop(rec);
        *EXC.lock() = delta(n);
        CAP_RATE.store(48000f64.to_bits(), Ordering::Relaxed);
        STATE.store(DONE, Ordering::Release);
    }

    #[test]
    fn click_while_done_keeps_the_finished_capture() {
        let _g = SERIAL.lock();
        reset();
        let a = dev(48000.0, 0.1);
        finished(4800);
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
        finished(4800);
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
        // The transform and the resampler would spread a NaN over the whole response.
        let exc = excitation(4800);
        let ir = render(&exc, l, r, 48000.0, RATES[4].1).unwrap_or_else(|e| panic!("{e}"));
        assert!(ir.l.iter().chain(&ir.r).all(|v| v.is_finite()));
        assert!(ir.mono, "the non-finite samples differ, their silence does not");
        let clean = render(
            &exc,
            [vec![0.5], vec![0.0; 4799]].concat(),
            [vec![0.5], vec![0.0; 4799]].concat(),
            48000.0,
            RATES[4].1,
        );
        assert_eq!(ir.l, clean.unwrap_or_else(|e| panic!("{e}")).l);
    }
}
