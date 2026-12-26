//! Strobe Tuner (spec `strobe-tuner` sections 2–3). Only capture runs on the audio thread.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

/// Capacity of the mono capture ring, in frames.
pub const RING_LEN: usize = 32768;
/// Lowest accepted fundamental, in Hz.
pub const MIN_HZ: f32 = 44.0;
/// Highest accepted fundamental, in Hz.
pub const MAX_HZ: f32 = 1420.0;
/// First dip below this normalised difference starts the YIN minimum search.
pub const YIN_THRESHOLD: f32 = 0.15;
/// Minimum RMS after DC removal.
pub const SILENCE_RMS: f32 = 0.0015;
/// Half-width of the stationary region about the target note.
pub const IN_TUNE_CENTS: f32 = 0.45;
/// Hold the last accepted reading for this many milliseconds.
pub const HOLD_MS: u128 = 290;
/// Limit motion after a delayed repaint.
pub const MAX_DT_SECS: f32 = 0.075;
/// Period, bar width (both in points) and active opacity, top to bottom.
pub const STROBE_ROWS: [(f32, f32, f32); 3] = [(25.0, 13.0, 1.00), (17.0, 7.99, 0.88), (12.0, 6.6, 0.76)];
/// Opacity of all three rows when no note is held.
pub const IDLE_ALPHA: f32 = 0.18;
/// Pitch classes in MIDI order.
pub const NOTE_NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

/// Single audio writer, independent UI readers. The counter publishes complete blocks.
/// A writer overtaking a reader can change samples mid-copy, harmless for one analysis.
pub struct MonoRing {
    samples: Box<[AtomicU32]>,
    frames: AtomicU64,
}

impl Default for MonoRing {
    fn default() -> Self {
        Self::new()
    }
}

impl MonoRing {
    /// Allocate the ring before starting audio.
    pub fn new() -> Self {
        Self {
            samples: (0..RING_LEN).map(|_| AtomicU32::new(0)).collect(),
            frames: AtomicU64::new(0),
        }
    }

    /// Capture the stereo average without touching either input. The left channel
    /// clocks the stream even if the right channel is shorter (section 2.1).
    pub fn push_stereo(&self, l: &[f32], r: &[f32]) {
        let start = self.frames.load(Ordering::Relaxed);
        for (i, (&left, &right)) in l.iter().zip(r).enumerate() {
            let index = (start as usize).wrapping_add(i) & (RING_LEN - 1);
            self.samples[index].store(((left + right) * 0.5).to_bits(), Ordering::Relaxed);
        }
        self.frames.store(start.wrapping_add(l.len() as u64), Ordering::Release);
    }

    /// Number of frames published since creation or reset.
    pub fn total_frames(&self) -> u64 {
        self.frames.load(Ordering::Acquire)
    }

    /// Copy the most recent window in time order. Leave `dst` untouched if unavailable.
    pub fn copy_latest(&self, dst: &mut [f32]) -> bool {
        let end = self.total_frames();
        if dst.len() > RING_LEN || end < dst.len() as u64 {
            return false;
        }
        self.copy_ending_at(end, dst);
        true
    }

    // Use the same published end position for both hop scheduling and the copy.
    fn copy_ending_at(&self, end: u64, dst: &mut [f32]) {
        let start = (end - dst.len() as u64) as usize;
        for (i, sample) in dst.iter_mut().enumerate() {
            let index = start.wrapping_add(i) & (RING_LEN - 1);
            *sample = f32::from_bits(self.samples[index].load(Ordering::Relaxed));
        }
    }

    /// Reset capture between streams, with the audio writer stopped.
    pub fn clear(&self) {
        for sample in &self.samples {
            sample.store(0, Ordering::Relaxed);
        }
        self.frames.store(0, Ordering::Release);
    }
}

/// Remove DC in place and estimate the fundamental in Hz, if the window passes
/// both the RMS gate and YIN's periodicity threshold (sections 2.4–2.5).
pub fn detect_pitch(buf: &mut [f32], sr: f32) -> Option<f32> {
    if buf.is_empty() || !sr.is_finite() || sr <= 0.0 {
        return None;
    }
    let n = buf.len() as f32;
    let mean = buf.iter().sum::<f32>() / n;
    let mut energy = 0.0;
    for x in buf.iter_mut() {
        *x -= mean;
        energy += *x * *x;
    }
    if !energy.is_finite() || (energy / n).sqrt() < SILENCE_RMS {
        return None;
    }

    let w = buf.len() / 2;
    let tau_min = ((sr / MAX_HZ) as usize).max(2);
    let tau_max = ((sr / MIN_HZ) as usize).saturating_add(2).min(w.saturating_sub(2));
    if tau_min > tau_max {
        return None;
    }
    // The raw and normalised differences of one lag. The running sum needs every lag from 1 up,
    // but none past the first trough, so compute them on the way there.
    let mut run = 0.0;
    let mut lag = |tau: usize| {
        let mut sum = 0.0;
        for (&x, &y) in buf[..w].iter().zip(&buf[tau..tau + w]) {
            let diff = x - y;
            sum += diff * diff;
        }
        run += sum;
        (sum, if run > 0.0 { sum * tau as f32 / run } else { 1.0 })
    };

    // No global-minimum fallback. Refine the first trough using the raw differences.
    let dips = |(_, norm): (f32, f32)| norm < YIN_THRESHOLD;
    let (mut t, mut before, mut here) = (1, 0.0, lag(1));
    while t < tau_min || !dips(here) {
        if t == tau_max {
            return None;
        }
        t += 1;
        (before, here) = (here.0, lag(t));
    }
    let mut after = lag(t + 1);
    while t < tau_max && here.1 > after.1 {
        t += 1;
        (before, here, after) = (here.0, after, lag(t + 1));
    }
    let (a, b, c) = (before, here.0, after.0);
    let den = a - 2.0 * b + c;
    let shift = if den.abs() > 1e-9 { 0.5 * (a - c) / den } else { 0.0 };
    let f = sr / (t as f32 + shift);
    (f.is_finite() && (MIN_HZ..=MAX_HZ).contains(&f)).then_some(f)
}

/// Range and default of the A4 reference control, in Hz.
pub const A4_MIN: f32 = 380.0;
pub const A4_MAX: f32 = 480.0;
pub const A4_DEFAULT: f32 = 440.0;

/// Nearest MIDI note and signed deviation in cents, referenced to `a4` Hz.
pub fn hz_to_note_cents(f: f32, a4: f32) -> (i32, f32) {
    let m = 12.0 * (f / a4).log2() + 69.0;
    let note = m.round() as i32;
    (note, (m - note as f32) * 100.0)
}

/// Scientific pitch name with sharps, e.g. MIDI 60 is C4.
pub fn note_name(midi: i32) -> String {
    let name = NOTE_NAMES[midi.rem_euclid(12) as usize];
    let octave = midi.div_euclid(12) - 1;
    format!("{name}{octave}")
}

/// Signed tenths of a cent, suppressing the sign on rounded zero.
pub fn format_cents(cents: f32) -> String {
    let v = (cents * 10.0).round() / 10.0 + 0.0;
    let sign = if v > 0.0 { "+" } else { "" };
    format!("{sign}{v:.1} c")
}

/// Frequency readout in tenths of a hertz.
pub fn format_hz(hz: f32) -> String {
    format!("{hz:.1} Hz")
}

/// One painted frame. The note, cents and frequency are meaningful only when `has_note`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Snapshot {
    /// A confirmed reading is still within its hold time.
    pub has_note: bool,
    /// Confirmed MIDI note.
    pub note: i32,
    /// Smoothed offset from the note, positive when sharp.
    pub cents: f32,
    /// Frequency derived from the smoothed offset.
    pub hz: f32,
    /// Shared horizontal offset in fractions of a bar period.
    pub phase: f32,
    /// A held note in the stationary region.
    pub in_tune: bool,
}

/// UI-thread analysis, note confirmation and display motion (sections 2.3, 2.6–2.7).
pub struct TunerTracker {
    has_note: bool,
    cur_note: i32,
    shown_cents: f32,
    shown_hz: f32,
    phase: f32,
    cand_note: i32,
    cand_count: u32,
    history: Vec<f32>,
    last_update: Instant,
    last_frame: Instant,
    last_analyzed: u64,
    buf: Vec<f32>,
    /// Reference of the current frame, in Hz.
    a4: f32,
}

impl Default for TunerTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl TunerTracker {
    /// Start with no reading and stationary bars.
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            has_note: false,
            cur_note: -1,
            shown_cents: 0.0,
            shown_hz: 0.0,
            phase: 0.0,
            cand_note: -1,
            cand_count: 0,
            history: Vec::with_capacity(3),
            last_update: now,
            last_frame: now,
            last_analyzed: 0,
            buf: Vec::new(),
            a4: A4_DEFAULT,
        }
    }

    /// Analyse at most one window per repaint, after at least 20 ms of new audio.
    /// Hold and motion use wall time even when capture has stopped. Note, cents and Hz are
    /// relative to `a4`, so the strobe speed follows the reference as well.
    pub fn update(&mut self, ring: &MonoRing, sr: f64, a4: f32, now: Instant) -> Snapshot {
        self.a4 = a4;
        // Expire before matching a fresh pitch, including on frames without analysis.
        if self.has_note && now.saturating_duration_since(self.last_update).as_millis() > HOLD_MS {
            self.has_note = false;
            self.cand_count = 0;
            self.cand_note = -1;
            self.phase = 0.0;
            self.history.clear();
        }

        let sr = sr as f32;
        let total = ring.total_frames();
        if total < self.last_analyzed {
            self.last_analyzed = 0;
        }
        // Capping before rounding is equivalent for a power-of-two ring and avoids overflow.
        let n = ((sr * 0.085) as usize).min(RING_LEN).next_power_of_two();
        let hop = (sr * 0.02) as u64;
        if sr.is_finite() && sr > 0.0 && total >= n as u64 && total.saturating_sub(self.last_analyzed) >= hop {
            self.last_analyzed = total;
            self.buf.resize(n, 0.0);
            ring.copy_ending_at(total, &mut self.buf);
            if let Some(f) = detect_pitch(&mut self.buf, sr) {
                let (note, cents) = hz_to_note_cents(f, self.a4);
                self.track(note, cents, now);
            }
        }

        let dt = now
            .saturating_duration_since(self.last_frame)
            .as_secs_f32()
            .min(MAX_DT_SECS);
        self.last_frame = now;
        if self.has_note && self.shown_cents.is_finite() {
            let e = (self.shown_cents.abs() - IN_TUNE_CENTS).max(0.0);
            let v = 1.0_f32.copysign(self.shown_cents) * 3.7 * e / (e + 11.0);
            self.phase = (self.phase + v * dt).rem_euclid(1.0);
        }
        Snapshot {
            has_note: self.has_note,
            note: self.cur_note,
            cents: self.shown_cents,
            hz: self.shown_hz,
            phase: self.phase,
            in_tune: self.has_note && self.shown_cents.abs() <= IN_TUNE_CENTS,
        }
    }

    fn track(&mut self, note: i32, cents: f32, now: Instant) {
        if !self.has_note || note != self.cur_note {
            if note != self.cand_note {
                self.cand_note = note;
                self.cand_count = 0;
            }
            self.cand_count += 1;
            if self.cand_count < 2 {
                return;
            }
            self.has_note = true;
            self.cur_note = note;
            self.history.clear();
            self.shown_cents = cents;
        }
        self.cand_note = -1;
        self.cand_count = 0;
        if self.history.len() == 3 {
            self.history.remove(0);
        }
        self.history.push(cents);
        // Keep history chronological. For two readings the upper median wins.
        let mut sorted = [0.0; 3];
        let len = self.history.len();
        sorted[..len].copy_from_slice(&self.history);
        sorted[..len].sort_unstable_by(f32::total_cmp);
        let diff = sorted[len / 2] - self.shown_cents;
        self.shown_cents += diff * if diff.abs() > 6.0 { 0.56 } else { 0.29 };
        self.shown_hz = self.a4 * 2f32.powf((note as f32 - 69.0 + self.shown_cents / 100.0) / 12.0);
        self.last_update = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;
    use std::time::Duration;

    const SR: f32 = 48_000.0;

    fn sine(hz: f32, len: usize) -> Vec<f32> {
        (0..len).map(|i| (TAU * hz * i as f32 / SR).sin()).collect()
    }

    fn assert_pitch(buf: &mut [f32], hz: f32) {
        let f = detect_pitch(buf, SR).expect("pitch");
        let error = 1200.0 * (f / hz).log2();
        assert!(error.abs() < 0.5, "{hz} Hz detected as {f} Hz ({error} cents)");
    }

    #[test]
    fn ring_wraps_and_uses_left_frame_count() {
        let ring = MonoRing::new();
        let mut out = [9.0; 4];
        assert!(!ring.copy_latest(&mut out));
        assert_eq!(out, [9.0; 4]);
        let pad = vec![2.0; RING_LEN - 1];
        ring.push_stereo(&pad, &pad);
        ring.push_stereo(&[1.0, 3.0, 5.0], &[-1.0, 1.0, 2.0]);
        assert!(ring.copy_latest(&mut out));
        assert_eq!(out, [2.0, 0.0, 2.0, 3.5]);
        assert!(!ring.copy_latest(&mut vec![0.0; RING_LEN + 1]));
        ring.clear();
        assert_eq!(ring.total_frames(), 0);
        ring.push_stereo(&[2.0; 4], &[4.0; 2]);
        assert_eq!(ring.total_frames(), 4);
        assert!(ring.copy_latest(&mut out));
        assert_eq!(out, [3.0, 3.0, 0.0, 0.0]);
    }

    #[test]
    fn yin_resolves_guitar_notes_and_high_tones() {
        for hz in [82.41, 77.3, 440.0, 659.25, 1200.0] {
            assert_pitch(&mut sine(hz, 4096), hz);
        }
    }

    /// YIN over every lag, as the definition reads.
    fn full_search(buf: &[f32], sr: f32) -> Option<f32> {
        let mean = buf.iter().sum::<f32>() / buf.len() as f32;
        let buf: Vec<f32> = buf.iter().map(|x| x - mean).collect();
        let w = buf.len() / 2;
        let tau_min = (sr / MAX_HZ) as usize;
        let tau_max = ((sr / MIN_HZ) as usize + 2).min(w - 2);
        let (mut d, mut norm, mut run) = (vec![0.0], vec![1.0], 0.0);
        for tau in 1..=tau_max + 1 {
            let sum = (0..w).fold(0.0, |s, i| s + (buf[i] - buf[i + tau]) * (buf[i] - buf[i + tau]));
            run += sum;
            d.push(sum);
            norm.push(if run > 0.0 { sum * tau as f32 / run } else { 1.0 });
        }
        let mut t = (tau_min..=tau_max).find(|&t| norm[t] < YIN_THRESHOLD)?;
        while t < tau_max && norm[t] > norm[t + 1] {
            t += 1;
        }
        let den = d[t - 1] - 2.0 * d[t] + d[t + 1];
        let shift = if den.abs() > 1e-9 {
            0.5 * (d[t - 1] - d[t + 1]) / den
        } else {
            0.0
        };
        Some(sr / (t as f32 + shift)).filter(|f| (MIN_HZ..=MAX_HZ).contains(f))
    }

    #[test]
    fn stopping_at_the_first_trough_changes_no_bit() {
        let mut seed = 1u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed as f32 / u32::MAX as f32 - 0.5
        };
        let (mut found, mut missed) = (0, 0);
        for step in 0..60 {
            let hz = 42.0 * 1.0625f32.powi(step);
            for dirt in [0.0, 0.05, 0.5, 4.0] {
                // A string with overtones, down to noise that hides it.
                let wave: Vec<f32> = (0..4096)
                    .map(|i| {
                        let x = TAU * hz * i as f32 / SR;
                        x.sin() + 0.6 * (2.0 * x).sin() + 0.3 * (3.01 * x).sin() + dirt * noise()
                    })
                    .collect();
                let want = full_search(&wave, SR);
                assert_eq!(
                    detect_pitch(&mut wave.clone(), SR).map(f32::to_bits),
                    want.map(f32::to_bits),
                    "{hz} Hz, noise {dirt}"
                );
                if want.is_some() { found += 1 } else { missed += 1 }
            }
        }
        assert!(found > 50 && missed > 50, "{found} found, {missed} missed");
    }

    #[test]
    fn dc_is_removed_before_gating_and_detection() {
        let mut wave = sine(440.0, 4096);
        for x in &mut wave {
            *x = 0.5 + *x * 0.002;
        }
        assert_eq!(detect_pitch(&mut wave, SR), None);
        let mut wave = sine(77.3, 4096);
        for x in &mut wave {
            *x = 0.7 + *x * 0.2;
        }
        assert_pitch(&mut wave, 77.3);
        assert!((wave.iter().sum::<f32>() / 4096.0).abs() < 1e-5);
    }

    #[test]
    fn invalid_windows_and_out_of_range_estimates_are_rejected() {
        assert_eq!(detect_pitch(&mut [], SR), None);
        assert_eq!(detect_pitch(&mut [0.0, 1.0], SR), None);
        assert_eq!(detect_pitch(&mut [f32::NAN; 16], SR), None);
        assert_eq!(detect_pitch(&mut [0.0; 4096], SR), None);
        for hz in [43.0, 1450.0] {
            assert_eq!(detect_pitch(&mut sine(hz, 4096), SR), None);
        }
        // A single impulse clears the RMS gate but has no periodic minimum.
        let mut impulse = [0.0; 4096];
        impulse[0] = 1.0;
        assert_eq!(detect_pitch(&mut impulse, SR), None);
    }

    #[test]
    fn first_note_requires_a_full_window_then_a_full_hop() {
        let mut tracker = TunerTracker::new();
        let ring = MonoRing::new();
        let now = Instant::now();
        let wave = sine(440.0, 4096 + 960);
        for (start, end) in [(0, 4095), (4095, 4096), (4096, 5055)] {
            let block = &wave[start..end];
            ring.push_stereo(block, block);
            assert!(!tracker.update(&ring, SR.into(), A4_DEFAULT, now).has_note);
            assert_eq!(tracker.cand_count, u32::from(end >= 4096));
        }
        ring.push_stereo(&wave[5055..], &wave[5055..]);
        let reading = tracker.update(&ring, SR.into(), A4_DEFAULT, now);
        assert!(reading.has_note && reading.in_tune);
        assert_eq!(reading.note, 69);
        assert!((reading.hz - 440.0).abs() < 0.01);
    }

    #[test]
    fn current_note_cancels_a_candidate_but_silence_preserves_it() {
        let mut tracker = TunerTracker::new();
        let now = Instant::now();
        tracker.track(69, 0.0, now);
        tracker.track(69, 0.0, now);
        tracker.track(70, 5.0, now);
        tracker.track(69, 0.0, now);
        tracker.track(70, 5.0, now);
        assert_eq!(tracker.cur_note, 69);
        let ring = MonoRing::new();
        ring.push_stereo(&[0.0; 4096], &[0.0; 4096]);
        tracker.update(&ring, SR.into(), A4_DEFAULT, now);
        tracker.track(70, -3.0, now);
        assert_eq!(tracker.cur_note, 70);
        assert_eq!(tracker.shown_cents, -3.0);
        assert_eq!(tracker.history, [-3.0]);
    }

    #[test]
    fn median_rejects_outliers_and_smoothing_switches_above_six_cents() {
        let mut tracker = TunerTracker::new();
        let now = Instant::now();
        for cents in [0.0, 0.0, 0.0, 40.0] {
            tracker.track(69, cents, now);
        }
        assert_eq!(tracker.shown_cents, 0.0);
        tracker.track(69, 6.0, now);
        assert_eq!(tracker.shown_cents, 6.0 * 0.29);
        tracker.track(69, 12.0, now);
        let expected = 1.74 + (12.0 - 1.74) * 0.56;
        assert!((tracker.shown_cents - expected).abs() < 1e-5);
        assert!((tracker.shown_hz - 440.0 * 2f32.powf(expected / 1200.0)).abs() < 0.001);

        tracker.track(70, 0.0, now);
        tracker.track(70, 0.0, now);
        tracker.track(70, 10.0, now);
        assert_eq!(tracker.shown_cents, 5.6); // Upper median for two samples.
    }

    #[test]
    fn hold_expires_without_audio_and_before_accepting_a_fresh_pitch() {
        let ring = MonoRing::new();
        let mut tracker = TunerTracker::new();
        let now = Instant::now();
        tracker.track(69, 8.0, now);
        tracker.track(69, 8.0, now);
        tracker.track(70, 0.0, now + Duration::from_millis(250));
        let held = tracker.update(&ring, SR.into(), A4_DEFAULT, now + Duration::from_millis(290));
        assert!(held.has_note && held.phase > 0.0);
        let expired = tracker.update(&ring, SR.into(), A4_DEFAULT, now + Duration::from_millis(291));
        assert!(!expired.has_note && !expired.in_tune);
        assert_eq!(expired.phase, 0.0);
        assert_eq!((tracker.cand_note, tracker.cand_count), (-1, 0));
        assert!(tracker.history.is_empty());

        let start = now + Duration::from_secs(1);
        tracker.track(69, 8.0, start);
        tracker.track(69, 8.0, start);
        let wave = sine(440.0, 4096);
        ring.push_stereo(&wave, &wave);
        assert!(
            !tracker
                .update(&ring, SR.into(), A4_DEFAULT, start + Duration::from_millis(291))
                .has_note
        );
        assert_eq!((tracker.cand_note, tracker.cand_count), (69, 1));
    }

    #[test]
    fn strobe_freezes_in_tune_and_wraps_with_capped_dt() {
        let ring = MonoRing::new();
        let mut tracker = TunerTracker::new();
        let now = tracker.last_frame;
        tracker.track(69, 0.0, now);
        tracker.track(69, 0.0, now);
        let mut advance = |cents| {
            tracker.shown_cents = cents;
            tracker.phase = 0.0;
            tracker.last_frame = now;
            tracker.update(&ring, SR.into(), A4_DEFAULT, now + Duration::from_millis(100))
        };
        for cents in [-0.45, 0.0, 0.45] {
            let reading = advance(cents);
            assert!(reading.in_tune);
            assert_eq!(reading.phase, 0.0);
        }
        let step = 3.7 * 9.55 / 20.55 * 0.075;
        assert!((advance(10.0).phase - step).abs() < 1e-6);
        assert!((advance(-10.0).phase - (1.0 - step)).abs() < 1e-6);
        assert_eq!(advance(f32::NAN).phase, 0.0);
    }

    #[test]
    fn readouts_use_sharps_and_hide_negative_zero() {
        assert_eq!(hz_to_note_cents(440.0, 440.0), (69, 0.0));
        assert_eq!(note_name(60), "C4");
        assert_eq!(note_name(39), "D#2");
        assert_eq!(note_name(-1), "B-2");
        assert_eq!(format_cents(-0.01), "0.0 c");
        assert_eq!(format_cents(3.24), "+3.2 c");
        assert_eq!(format_cents(-10.4), "-10.4 c");
        assert_eq!(format_hz(77.31), "77.3 Hz");
    }

    #[test]
    fn readings_follow_the_a4_reference() {
        assert_eq!(hz_to_note_cents(432.0, 432.0), (69, 0.0));
        let (note, c) = hz_to_note_cents(432.0, 440.0);
        assert!(note == 69 && (c + 31.767).abs() < 0.01, "{c}");
        let (note, c) = hz_to_note_cents(440.0, 445.0);
        assert!(note == 69 && (c + 19.562).abs() < 0.01, "{c}");
        // E2 against A4 = 432 Hz is 432 * 2^(-29/12) = 80.91 Hz.
        let (note, c) = hz_to_note_cents(80.91, 432.0);
        assert!(note == 40 && c.abs() < 0.05, "{c}");

        for (hz, a4) in [
            (432.0, 432.0),
            (440.0, 440.0),
            (445.0, 445.0),
            (440.0, 432.0),
            (445.0, 440.0),
        ] {
            let ring = MonoRing::new();
            let mut tracker = TunerTracker::new();
            let now = Instant::now();
            let wave = sine(hz, 4096 + 960);
            ring.push_stereo(&wave[..4096], &wave[..4096]);
            tracker.update(&ring, SR.into(), a4, now);
            ring.push_stereo(&wave[4096..], &wave[4096..]);
            let reading = tracker.update(&ring, SR.into(), a4, now);
            assert!(reading.has_note && reading.note == 69, "{hz} at {a4}");
            let expected = 1200.0 * (hz / a4).log2();
            assert!(
                (reading.cents - expected).abs() < 0.5,
                "{hz} at {a4}: {}",
                reading.cents
            );
            assert!((reading.hz - hz).abs() < 0.2, "{hz} at {a4}: {}", reading.hz);
            assert_eq!(reading.in_tune, hz == a4);
        }
    }
}
