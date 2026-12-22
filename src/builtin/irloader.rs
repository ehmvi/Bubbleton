//! IR Loader device. Spec: `fx-ir` sections 2.1 to 2.8 and 3.1.
//! Uses `dsp::wav`, `dsp::resample` and `dsp::convolver`.
use crate::device::{Param, Processor};
use crate::dsp::convolver::Convolver;
use crate::dsp::{resample, wav};
use parking_lot::Mutex;
use std::any::Any;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const MIX: usize = 0;
const GAIN: usize = 1;
const NORMALIZE: usize = 2;

/// A decoded IR as read from the file, kept to rebuild the convolver on prepare.
struct Decoded {
    /// At most [`max_read`] frames: what 20 s at the engine rate can use.
    channels: Vec<Vec<f32>>,
    rate: f64,
    file_channels: usize,
    /// Frames of the whole file, for the status text.
    total_frames: usize,
}

/// Longest IR used, in seconds (spec 2.3 step 2).
const MAX_SECS: f64 = 20.0;

/// Frames of a file at `rate` worth reading: 20 s plus the resampler's window reach (at most
/// 32 / (0.97 * 8000 / 1 MHz) input samples).
fn max_read(rate: u32) -> usize {
    (rate as f64 * MAX_SECS).ceil() as usize + 4200
}

/// A convolver with the normalisation gain of its IR.
struct Prepared {
    conv: Convolver,
    norm: f32,
}

/// UI-side state, behind the state mutex.
struct Ui {
    path: String,
    error: String,
    ir: Option<Decoded>,
    /// The file ends with IR Capture's gain chunk.
    capture: bool,
    /// Engine rate of the last prepare, 0 before the first one.
    sr: f64,
}

pub struct IrLoader {
    params: [Param; 3],
    ui: Mutex<Ui>,
    /// The convolver the audio thread runs.
    cur: Mutex<Option<Box<Prepared>>>,
    /// A newly loaded convolver waiting to be swapped in by the audio thread. After the swap it
    /// holds the old one, which is freed by the next load or prepare (not on the audio thread).
    pending: Mutex<Option<Box<Prepared>>>,
    new_ir: AtomicBool,
}

impl Default for IrLoader {
    fn default() -> Self {
        Self::new()
    }
}

impl IrLoader {
    pub fn new() -> IrLoader {
        IrLoader {
            params: [
                Param::new("Mix", "%", 0.0, 100.0, 100.0),
                Param::new("Gain", "dB", -24.0, 24.0, 0.0),
                Param::new("Normalize", "on", 0.0, 1.0, 1.0),
            ],
            ui: Mutex::new(Ui {
                path: String::new(),
                error: String::new(),
                ir: None,
                sr: 0.0,
                capture: false,
            }),
            cur: Mutex::new(None),
            pending: Mutex::new(None),
            new_ir: AtomicBool::new(false),
        }
    }

    /// UI thread. Stores the path, then decodes, prepares and builds the convolver
    /// synchronously. On failure the error is kept for [`IrLoader::status_text`].
    pub fn load_ir(&self, path: &Path) {
        let mut ui = self.ui.lock();
        ui.path = path.to_string_lossy().into_owned();
        ui.capture = wav::is_capture(path);
        match wav::read_max(path, max_read) {
            Err(e) => {
                // The audio keeps the previous convolver until the next prepare (spec 2.7).
                ui.ir = None;
                ui.error = e;
            }
            Ok(w) => {
                ui.error.clear();
                let dec = Decoded {
                    channels: w.channels,
                    rate: w.rate as f64,
                    file_channels: w.file_channels,
                    total_frames: w.total_frames,
                };
                // Before the first prepare the engine rate is unknown; prepare builds it then.
                let built = (ui.sr > 0.0).then(|| build(&dec, ui.sr));
                ui.ir = Some(dec);
                if let Some(p) = built {
                    self.post(Box::new(p));
                }
            }
        }
    }

    /// UI thread: the file chosen with "Load IR...". A capture has its level measured, so
    /// Normalize goes off for it, and back on when a file that is not a capture follows one.
    /// Restoring a session loads through [`IrLoader::load_ir`] and keeps the saved switch.
    pub fn load_picked(&self, path: &Path) {
        let was = self.ui.lock().capture;
        self.load_ir(path);
        let is = self.ui.lock().capture;
        self.picked(was, is);
    }

    /// The state of a new IR Loader for a file the user chose some other way (dropped on the
    /// window): what "Load IR..." leaves on a fresh IR Loader, without reading the file twice.
    pub fn picked_state(path: &Path) -> Vec<u8> {
        let d = IrLoader::new();
        d.ui.lock().path = path.to_string_lossy().into_owned();
        d.picked(false, wav::is_capture(path));
        d.state()
    }

    /// Normalize after a user's pick, from whether the file before (`was`) and the new one
    /// (`is`) are captures. Shared by both ways of picking so they cannot differ.
    fn picked(&self, was: bool, is: bool) {
        if is {
            self.params[NORMALIZE].set(0.0);
        } else if was {
            self.params[NORMALIZE].set(1.0);
        }
    }

    /// Hands a built IR to the audio thread. The flag is set while the slot is still locked:
    /// set after unlocking, a swap in between would leave the flag up and the next block would
    /// swap the previous IR back in.
    fn post(&self, p: Box<Prepared>) {
        let mut slot = self.pending.lock();
        *slot = Some(p);
        self.new_ir.store(true, Ordering::Release);
    }

    /// Stored IR path, "" when none.
    pub fn ir_path(&self) -> String {
        self.ui.lock().path.clone()
    }

    /// "No IR loaded", "{file}  ({seconds:.2} s, {mono|stereo})" or "Couldn't load {file}: {error}".
    pub fn status_text(&self) -> String {
        let ui = self.ui.lock();
        if ui.path.is_empty() {
            return "No IR loaded".to_string();
        }
        let p = Path::new(&ui.path);
        let file = p
            .file_name()
            .map_or_else(|| ui.path.clone(), |f| f.to_string_lossy().into_owned());
        if !ui.error.is_empty() {
            return format!("Couldn't load {file}: {}", ui.error);
        }
        match &ui.ir {
            Some(d) => {
                let secs = d.total_frames as f64 / d.rate;
                let kind = if d.file_channels >= 2 { "stereo" } else { "mono" };
                format!("{file}  ({secs:.2} s, {kind})")
            }
            // Not reachable through load_ir; kept simple.
            None => "No IR loaded".to_string(),
        }
    }
}

/// Spec 2.3: resample, 20 s cut, tail trim, channel mapping, normalisation gain, convolver.
fn build(d: &Decoded, fe: f64) -> Prepared {
    let (chs, norm) = prepare_ir(&d.channels, d.rate, fe);
    let conv = match chs.as_slice() {
        [l, r, ..] => Convolver::new(l, r),
        [m] => Convolver::new(m, m),
        [] => Convolver::new(&[], &[]),
    };
    Prepared { conv, norm }
}

/// Returns the prepared channels (1 or 2) and the normalisation gain.
fn prepare_ir(channels: &[Vec<f32>], fs: f64, fe: f64) -> (Vec<Vec<f32>>, f32) {
    let max_len = (fe * MAX_SECS).floor() as usize;
    let mut chs: Vec<Vec<f32>> = channels
        .iter()
        .take(2)
        .map(|c| resample::resample_max(c, fs, fe, max_len))
        .collect();
    // Resampling an IR near f32::MAX can overflow: such a sample reads as 0, as a non-finite
    // sample in the file does.
    for v in chs.iter_mut().flatten() {
        if !v.is_finite() {
            *v = 0.0;
        }
    }
    let len = trimmed_len(&chs);
    for c in &mut chs {
        c.truncate(len);
    }
    let norm = norm_gain(&chs);
    (chs, norm)
}

/// Length after the -100 dB tail trim (spec 2.3 step 3).
fn trimmed_len(chs: &[Vec<f32>]) -> usize {
    let n = chs.iter().map(|c| c.len()).max().unwrap_or(0);
    // Square in f64: an f32 square overflows above 1.8e19.
    let e = |i: usize| -> f64 {
        chs.iter()
            .map(|c| c.get(i).map_or(0.0, |&v| f64::from(v).powi(2)))
            .sum()
    };
    let total: f64 = (0..n).map(e).sum();
    if total == 0.0 {
        return n;
    }
    let thr = total * 1e-10;
    let mut tail = 0.0;
    for k in (0..n).rev() {
        tail += e(k);
        if tail > thr {
            return k + 1;
        }
    }
    n
}

/// `1 / sqrt(E / C)`, the gain that gives the IR unit energy averaged over its channels, or 1 when
/// that energy is below 1e-12 (silence, or an IR too quiet to be worth boosting by over 120 dB).
///
/// The energy is summed in f64: in f32 a single sample above 1.8e19 overflows it and the gain
/// became 0 (or NaN). In f64 the sum of every finite f32 squared, over any IR length that fits in
/// memory, stays finite, and the gain lies in `[1/sqrt(E/C), 1e6]`, positive and finite as an
/// f32 too.
fn norm_gain(chs: &[Vec<f32>]) -> f32 {
    let c = chs.len().max(1) as f64;
    let e: f64 = chs.iter().flat_map(|ch| ch.iter()).map(|&v| f64::from(v).powi(2)).sum();
    let per = e / c;
    if per > 1e-12 { (1.0 / per.sqrt()) as f32 } else { 1.0 }
}

impl Processor for IrLoader {
    fn prepare(&self, sr: f64, _max_block: usize) {
        let mut ui = self.ui.lock();
        ui.sr = sr;
        let built = ui.ir.as_ref().map(|d| Box::new(build(d, sr)));
        *self.cur.lock() = built;
        let mut slot = self.pending.lock();
        *slot = None;
        self.new_ir.store(false, Ordering::Release);
    }

    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        let mut cur = self.cur.lock();
        if self.new_ir.load(Ordering::Acquire)
            && let Some(mut pending) = self.pending.try_lock()
        {
            std::mem::swap(&mut *cur, &mut *pending);
            self.new_ir.store(false, Ordering::Release);
        }
        let Some(p) = cur.as_mut() else { return };
        let m = self.params[MIX].get() / 100.0;
        let gain_db = self.params[GAIN].get();
        let mut g = crate::dsp::gain::db_to_lin(gain_db);
        if self.params[NORMALIZE].get() >= 0.5 {
            g *= p.norm;
        }
        let n = l.len().min(r.len());
        p.conv.process(&mut l[..n], &mut r[..n], 1.0 - m, m * g);
    }

    fn params(&self) -> &[Param] {
        &self.params
    }

    fn state(&self) -> Vec<u8> {
        let mut v = super::params_state(&self.params);
        v.extend_from_slice(self.ui.lock().path.as_bytes());
        v
    }

    fn set_state(&self, bytes: &[u8]) {
        let rest = super::set_params_state(&self.params, bytes);
        // An empty or non-UTF-8 path leaves the current IR as it is.
        if let Ok(path) = std::str::from_utf8(rest)
            && !path.is_empty()
        {
            self.load_ir(Path::new(path));
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{hex_decode, hex_encode};

    fn tmp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("bubbleton-irloader-test-{}-{name}.wav", std::process::id()))
    }

    fn impulse_response(dev: &IrLoader, n: usize) -> (Vec<f32>, Vec<f32>) {
        let mut l = vec![0.0; n];
        let mut r = vec![0.0; n];
        l[0] = 1.0;
        r[0] = 1.0;
        dev.process(&mut l, &mut r);
        (l, r)
    }

    #[test]
    fn default_state() {
        let d = IrLoader::new();
        assert_eq!(hex_encode(&d.state()), "0000c842000000000000803f");
        assert_eq!(d.status_text(), "No IR loaded");
        assert_eq!(d.ir_path(), "");
        let names: Vec<_> = d.params().iter().map(|p| (p.name, p.unit)).collect();
        assert_eq!(names, vec![("Mix", "%"), ("Gain", "dB"), ("Normalize", "on")]);
    }

    #[test]
    fn state_round_trip_with_path() {
        let p = tmp("state");
        wav::write(&p, 48000, &[&[0.5, 0.25]], wav::Format::Float32).unwrap();
        let a = IrLoader::new();
        a.params[MIX].set(40.0);
        a.params[GAIN].set(-6.5);
        a.params[NORMALIZE].set(0.0);
        a.load_ir(&p);
        let bytes = a.state();
        let b = IrLoader::new();
        b.set_state(&bytes);
        assert_eq!(b.state(), bytes);
        assert_eq!(b.ir_path(), p.to_string_lossy());
        let file = p.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(b.status_text(), format!("{file}  (0.00 s, mono)"));
        // Values are clamped on load.
        let c = IrLoader::new();
        c.set_state(&hex_decode("0000c843000000000000803f"));
        assert_eq!(c.params[MIX].get(), 100.0);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn tiny_rate_and_long_files_stay_bounded() {
        // Review-2 finding 3. A 4 KB mono 16-bit file declaring 1 Hz: refused at once.
        let p = tmp("onehz");
        let mut b = wav::encode(48000, &[&[0.25f32; 2000]], wav::Format::Pcm24).unwrap();
        b[24..28].copy_from_slice(&1u32.to_le_bytes());
        std::fs::write(&p, &b).unwrap();
        let d = IrLoader::new();
        d.prepare(48000.0, 256);
        let t = std::time::Instant::now();
        d.load_ir(&p);
        assert!(t.elapsed().as_secs() < 2);
        let file = p.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(
            d.status_text(),
            format!("Couldn't load {file}: unsupported sample rate (1 Hz)")
        );
        // 60 s stereo at 8 kHz (accepted rate, x6 to 48 kHz): only 20 s are decoded and kept,
        // the status still names the file's whole length.
        let n = 8000 * 60;
        let x: Vec<f32> = (0..n).map(|i| if i % 4000 == 0 { 0.5 } else { 0.0 }).collect();
        wav::write(&p, 8000, &[&x, &x], wav::Format::Float32).unwrap();
        d.load_ir(&p);
        assert_eq!(d.status_text(), format!("{file}  (60.00 s, stereo)"));
        let ui = d.ui.lock();
        let kept = ui.ir.as_ref().unwrap().channels.iter().map(|c| c.len()).max().unwrap();
        assert_eq!(kept, max_read(8000));
        drop(ui);
        let (chs, _) = prepare_ir(std::slice::from_ref(&x), 8000.0, 48000.0);
        assert!(chs[0].len() <= 48000 * 20);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn missing_file_keeps_running() {
        let d = IrLoader::new();
        d.prepare(48000.0, 256);
        d.load_ir(Path::new("/nonexistent/bubbleton/nofile.wav"));
        assert!(
            d.status_text().starts_with("Couldn't load nofile.wav: No such file"),
            "{}",
            d.status_text()
        );
        assert_eq!(d.ir_path(), "/nonexistent/bubbleton/nofile.wav");
        let mut l = vec![0.3; 64];
        let mut r = vec![-0.2; 64];
        d.process(&mut l, &mut r);
        assert!(l.iter().all(|v| *v == 0.3) && r.iter().all(|v| *v == -0.2));
        d.prepare(44100.0, 256);
        d.process(&mut l, &mut r);
        assert_eq!(
            hex_encode(&d.state()[12..]),
            hex_encode(b"/nonexistent/bubbleton/nofile.wav")
        );
    }

    #[test]
    fn mix_zero_is_dry_and_normalize_gain() {
        let p = tmp("norm");
        // Stereo IR, E2 = 0.25 + 0.25, C = 2: g_norm = 1 / sqrt(0.25) = 2.
        wav::write(&p, 48000, &[&[0.3, 0.4], &[0.0, 0.5]], wav::Format::Float32).unwrap();
        let d = IrLoader::new();
        d.prepare(48000.0, 512);
        d.load_ir(&p);
        let file = p.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(d.status_text(), format!("{file}  (0.00 s, stereo)"));
        let (l, r) = impulse_response(&d, 4);
        assert!(
            (l[0] - 0.6).abs() < 1e-6 && (l[1] - 0.8).abs() < 1e-6 && l[2] == 0.0,
            "{l:?}"
        );
        assert!(r[0].abs() < 1e-6 && (r[1] - 1.0).abs() < 1e-6, "{r:?}");

        d.params[NORMALIZE].set(0.0);
        d.params[GAIN].set(6.0);
        let (l, _) = impulse_response(&d, 4);
        let g = 10f32.powf(0.3);
        assert!((l[2] - 0.0).abs() < 1e-6 && (l[0] - 0.3 * g).abs() < 1e-5, "{l:?}");

        d.params[MIX].set(0.0);
        let x: Vec<f32> = (0..300).map(|i| (i as f32 * 0.1).sin()).collect();
        let mut l = x.clone();
        let mut r = x.clone();
        d.process(&mut l, &mut r);
        assert_eq!(l, x);
        assert_eq!(r, x);

        d.params[MIX].set(50.0);
        d.params[GAIN].set(0.0);
        // Flush the 2-tap history left by the sine above.
        d.process(&mut [0.0; 4], &mut [0.0; 4]);
        let (l, _) = impulse_response(&d, 4);
        assert!(
            (l[0] - (0.5 + 0.5 * 0.3)).abs() < 1e-6 && (l[1] - 0.5 * 0.4).abs() < 1e-6,
            "{l:?}"
        );
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn norm_gain_formula() {
        assert_eq!(norm_gain(&[vec![0.6, 0.8]]), 1.0);
        assert_eq!(norm_gain(&[vec![0.3, 0.4]]), 2.0);
        assert_eq!(norm_gain(&[vec![0.3, 0.4], vec![0.0, 0.5]]), 2.0);
        assert_eq!(norm_gain(&[vec![0.0; 10]]), 1.0);
        assert_eq!(norm_gain(&[vec![1e-7]]), 1.0);
    }

    #[test]
    fn preparation_cuts_and_trims() {
        // A 25 s file is cut to 20 s; with all energy in the first samples the tail goes.
        let mut long = vec![0.0f32; 25 * 1000];
        long[0] = 1.0;
        long[5] = 0.5;
        long[100] = 1e-6; // -120 dB of energy: below the threshold, trimmed.
        let (chs, _) = prepare_ir(&[long.clone()], 1000.0, 1000.0);
        assert_eq!(chs[0].len(), 6);
        long[24_000] = 1.0; // Beyond 20 s: cut first.
        long[19_999] = 0.5;
        let (chs, _) = prepare_ir(&[long], 1000.0, 1000.0);
        assert_eq!(chs[0].len(), 20_000);
        // Silent IR: nothing cut.
        let (chs, g) = prepare_ir(&[vec![0.0; 50], vec![0.0; 50]], 48000.0, 48000.0);
        assert_eq!((chs[0].len(), chs[1].len(), g), (50, 50, 1.0));
    }

    /// Two IRs posted before a block: the later one plays, and stays.
    #[test]
    fn posted_ir_is_swapped_once() {
        let d = IrLoader::new();
        d.params[NORMALIZE].set(0.0);
        d.prepare(48000.0, 64);
        let ir = |g: f32| {
            let dec = Decoded {
                channels: vec![vec![g]],
                rate: 48000.0,
                file_channels: 1,
                total_frames: 1,
            };
            Box::new(build(&dec, 48000.0))
        };
        d.post(ir(0.5));
        assert_eq!(impulse_response(&d, 1).0, vec![0.5]);
        d.post(ir(0.25));
        d.post(ir(0.125));
        for _ in 0..3 {
            assert_eq!(impulse_response(&d, 1).0, vec![0.125]);
        }
        assert!(!d.new_ir.load(Ordering::Acquire));
    }

    #[test]
    fn new_ir_swaps_in_and_prepare_rebuilds() {
        let p1 = tmp("swap1");
        let p2 = tmp("swap2");
        wav::write(&p1, 48000, &[&[0.5]], wav::Format::Float32).unwrap();
        wav::write(&p2, 24000, &[&[0.25; 8]], wav::Format::Float32).unwrap();
        let d = IrLoader::new();
        d.params[NORMALIZE].set(0.0);
        d.load_ir(&p1);
        d.prepare(48000.0, 64);
        assert_eq!(impulse_response(&d, 2).0, vec![0.5, 0.0]);
        // Failed load: the old convolver keeps running until the next prepare.
        d.load_ir(Path::new("/nonexistent/x.wav"));
        assert_eq!(impulse_response(&d, 2).0, vec![0.5, 0.0]);
        d.prepare(48000.0, 64);
        assert_eq!(impulse_response(&d, 2).0, vec![1.0, 0.0]);
        // A different file rate is resampled to the engine rate.
        d.load_ir(&p2);
        let (l, _) = impulse_response(&d, 64);
        assert!(l.len() == 64 && l[0] != 1.0);
        let file = p2.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(d.status_text(), format!("{file}  (0.00 s, mono)"));
        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
    }

    #[test]
    fn normalize_survives_a_loud_finite_ir() {
        assert!((norm_gain(&[vec![2e19f32]]) * 2e19 - 1.0).abs() < 1e-6);
        let p = tmp("loud");
        wav::write(&p, 48000, &[&[2e19f32]], wav::Format::Float32).unwrap();
        let d = IrLoader::new();
        d.prepare(48000.0, 256);
        d.load_ir(&p);
        let (l, r) = impulse_response(&d, 4);
        let _ = std::fs::remove_file(&p);
        assert!((l[0] - 1.0).abs() < 1e-5 && (r[0] - 1.0).abs() < 1e-5, "{l:?}");
    }

    /// A capture's gain chunk restores its level; "Load IR..." switches Normalize off for a
    /// capture and back on for the next normal file; restoring a state keeps the saved switch.
    #[test]
    fn captures_apply_their_gain_and_switch_normalize() {
        let cap = tmp("capture");
        let plain = tmp("plain");
        let mid = tmp("mid-chunk");
        wav::write_capture(&cap, 48000, &[&[3.0, 0.0]], wav::Format::Pcm24, 4.0).unwrap();
        wav::write(&plain, 48000, &[&[0.5, 0.0]], wav::Format::Float32).unwrap();
        // The chunk is not the last one: its gain applies, but it does not count as a capture.
        let mut b = wav::encode_capture(48000, &[&[0.5, 0.0]], wav::Format::Float32, 2.0).unwrap();
        b.extend_from_slice(b"LIST\x04\0\0\0abcd");
        std::fs::write(&mid, b).unwrap();

        let d = IrLoader::new();
        d.prepare(48000.0, 256);
        d.params[NORMALIZE].set(1.0);
        d.load_picked(&cap);
        assert_eq!(d.params[NORMALIZE].get(), 0.0);
        let (l, _) = impulse_response(&d, 4);
        assert!((l[0] - 3.0).abs() < 1e-5, "{l:?}");
        d.load_picked(&plain);
        assert_eq!(d.params[NORMALIZE].get(), 1.0);
        // Neither a capture before nor now: the switch stays where the user put it.
        d.params[NORMALIZE].set(0.0);
        d.load_picked(&mid);
        assert_eq!(d.params[NORMALIZE].get(), 0.0);
        let (l, _) = impulse_response(&d, 4);
        // Stored at 0.25 and turned back up by 2.
        assert!((l[0] - 0.5).abs() < 1e-6, "{l:?}");
        d.params[NORMALIZE].set(1.0);
        d.load_picked(&plain);
        assert_eq!(d.params[NORMALIZE].get(), 1.0);

        // A saved capture with Normalize on stays on when the session is restored.
        let saved = {
            let e = IrLoader::new();
            e.load_ir(&cap);
            e.params[NORMALIZE].set(1.0);
            e.state()
        };
        let f = IrLoader::new();
        f.set_state(&saved);
        assert_eq!(f.params[NORMALIZE].get(), 1.0);
        // A missing file is no capture: after a capture it switches Normalize back on.
        f.params[NORMALIZE].set(0.0);
        f.load_picked(Path::new("/nonexistent/x.wav"));
        assert_eq!(f.params[NORMALIZE].get(), 1.0);
        for p in [cap, plain, mid] {
            let _ = std::fs::remove_file(p);
        }
    }

    /// A file dropped on the window gives the state "Load IR..." gives on a fresh IR Loader.
    #[test]
    fn picked_state_matches_load_ir_button() {
        let cap = tmp("picked-capture");
        let plain = tmp("picked-plain");
        wav::write_capture(&cap, 48000, &[&[3.0, 0.0, 0.0, 0.0]], wav::Format::Pcm24, 4.0).unwrap();
        wav::write(&plain, 48000, &[&[0.5, 0.0]], wav::Format::Float32).unwrap();
        for (p, normalize) in [(&cap, 0.0), (&plain, 1.0), (&tmp("picked-missing"), 1.0)] {
            let d = IrLoader::new();
            d.load_picked(p);
            let picked = IrLoader::picked_state(p);
            assert_eq!(picked, d.state(), "{}", p.display());
            assert_eq!(picked[8..12], f32::to_le_bytes(normalize), "{}", p.display());
        }
        for p in [cap, plain] {
            let _ = std::fs::remove_file(p);
        }
    }

    #[test]
    fn norm_gain_is_finite_for_every_finite_ir() {
        for ch in [
            vec![f32::MAX],
            vec![f32::MAX; 1000],
            vec![-f32::MAX, f32::MAX],
            vec![f32::MIN_POSITIVE],
            vec![1e-45],
            vec![],
        ] {
            let g = norm_gain(&[ch.clone(), ch.clone()]);
            assert!(g.is_finite() && g > 0.0, "{g} for {:?}", &ch[..ch.len().min(2)]);
        }
        let g = norm_gain(&[vec![f32::MAX]]);
        assert!((f64::from(g) * f64::from(f32::MAX) - 1.0).abs() < 1e-6, "{g}");
        // The tail trim squares in f64 too: a loud first sample keeps the quiet tail it outweighs.
        assert_eq!(trimmed_len(&[vec![1e30, 0.0, 1e20, 0.0]]), 1);
        assert_eq!(trimmed_len(&[vec![1e30, 0.0, 1e26, 0.0]]), 3);
    }
}
