//! Adaptive Gate (spec `adaptive-gate` §§2–3). Only capture, bank exchange and in-place
//! processing run in the audio callback. FFT analysis and bank construction run off it.

use crate::dsp::gain::db_to_lin;
use rustfft::{FftPlanner, num_complex::Complex32};
use std::f32::consts::{PI, TAU};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Maximum number of learned hum frequencies in a profile.
pub const MAX_TONES: usize = 64;
/// Initial Noise Reduction in percent (0..=100).
pub const NR_DEFAULT: f32 = 40.0;

/// One steady sinusoid found by Learn Noise.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tone {
    /// Centre frequency in Hz.
    pub freq_hz: f32,
    /// Linear peak amplitude.
    pub amp: f32,
}

/// Persistent noise measurements. Adaptation only changes the live bank.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NoiseProfile {
    /// Median 14 ms peak after removing tones.
    pub floor: f32,
    /// Median 14 ms peak of the raw key, or zero without a key.
    pub key_floor: f32,
    /// Tones in descending order of frequency times amplitude.
    pub tones: Vec<Tone>,
}

impl NoiseProfile {
    /// A floor alone is enough to learn broadband noise.
    pub fn is_learned(&self) -> bool {
        self.floor > 0.0
    }
}

#[inline]
fn finite(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

#[derive(Debug, Default)]
struct Svf {
    ic1eq: f32,
    ic2eq: f32,
}

#[derive(Debug)]
pub(super) struct Notch {
    left: Svf,
    right: Svf,
    a1: f32,
    a2: f32,
    a3: f32,
    k: f32,
    c: f32,
    x0: f32,
    x: f32,
    e: f32,
    sums: [f32; 2],
    partial: usize,
}

impl Notch {
    fn new(tone: &Tone, sr: f32) -> Self {
        let f = tone.freq_hz;
        let g = (PI * f / sr).tan();
        let bw = (0.01 * f).max(8.0);
        let k = bw / f;
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        Self {
            left: Svf::default(),
            right: Svf::default(),
            a1,
            a2,
            a3: g * a2,
            k,
            c: 1.0 - (-16.0 * PI * bw / sr).exp(),
            x0: tone.amp,
            x: tone.amp,
            e: 0.0,
            sums: [0.0; 2],
            partial: 0,
        }
    }

    // The gate finishes a partial chunk at the callback boundary. Voice follows
    // its own 16-sample detector clock even across odd-sized callbacks.
    pub(super) fn process(&mut self, l: &mut [f32], r: &mut [f32], continuous: bool) {
        let mut start = 0;
        while start < l.len() {
            let end = (start + 16 - self.partial).min(l.len());
            let left = &mut l[start..end];
            let nr = r.len();
            let right = &mut r[start.min(nr)..end.min(nr)];
            start = end;
            let depth = (2.0 * self.x / self.e.sqrt().max(1e-9)).min(1.0);
            let gk = depth * self.k;
            let filter = |state: &mut Svf, buf: &mut [f32], mut sum: f32| {
                for sample in buf {
                    let input = finite(*sample);
                    let v3 = input - state.ic2eq;
                    let v1 = self.a1 * state.ic1eq + self.a2 * v3;
                    let v2 = state.ic2eq + self.a2 * state.ic1eq + self.a3 * v3;
                    state.ic1eq = 2.0 * v1 - state.ic1eq;
                    state.ic2eq = 2.0 * v2 - state.ic2eq;
                    *sample = finite(input - gk * v1);
                    sum += v1 * v1;
                }
                // Extreme finite input can overflow the integrators. Recover on the next chunk.
                if !sum.is_finite() || !state.ic1eq.is_finite() || !state.ic2eq.is_finite() {
                    *state = Svf::default();
                    return 0.0;
                }
                sum
            };
            self.sums[0] = filter(&mut self.left, left, self.sums[0]);
            self.sums[1] = filter(&mut self.right, right, self.sums[1]);
            self.partial += left.len();
            if !continuous || self.partial == 16 {
                // The louder channel controls the depth of both notches in the next chunk.
                let energy = self.sums[0].max(self.sums[1]) * 2.0 * self.k * self.k / self.partial as f32;
                self.e += (finite(energy) - self.e) * self.c;
                self.sums = [0.0; 2];
                self.partial = 0;
            }
        }
    }
}

pub(super) fn build_notches(tones: &[Tone], sr: f32) -> Vec<Notch> {
    tones
        .iter()
        .filter(|t| t.amp.is_finite() && t.amp > 0.0 && t.freq_hz > 0.0 && t.freq_hz < 0.45 * sr)
        .take(MAX_TONES)
        .map(|t| Notch::new(t, sr))
        .collect()
}

/// Stereo adaptive notches and floor estimates for one sample rate.
#[derive(Debug)]
pub struct ToneBank {
    notches: Vec<Notch>,
    floor0: f32,
    key_floor0: f32,
    floor: f32,
    key_floor: f32,
    ring_boost_t: f32,
}

impl ToneBank {
    /// Builds a fresh bank off the audio thread. An unlearned profile clears the bank.
    pub fn build(profile: &NoiseProfile, sr: f32) -> Option<Box<Self>> {
        if !profile.is_learned() || !profile.floor.is_finite() {
            return None;
        }
        let notches = build_notches(&profile.tones, sr);
        // Even tones above the filter cutoff contribute to the initial threshold.
        let ring_boost_t = profile
            .tones
            .iter()
            .map(|t| t.amp)
            .filter(|a| a.is_finite() && *a > 0.0)
            .sum();
        let key_floor = finite(profile.key_floor).max(0.0);
        Some(Box::new(Self {
            notches,
            floor0: profile.floor,
            key_floor0: key_floor,
            floor: profile.floor,
            key_floor,
            ring_boost_t,
        }))
    }

    fn filter(&mut self, l: &mut [f32], r: &mut [f32]) {
        for notch in &mut self.notches {
            notch.process(l, r, false);
        }
    }

    fn adapt(&mut self, has_key: bool, peak: f32, seconds: f32) {
        let w = (seconds / 0.3).min(1.0);
        for tone in &mut self.notches {
            tone.x += (tone.e.sqrt().clamp(tone.x0, 4.0 * tone.x0) - tone.x) * w;
        }
        let (floor, base) = if has_key {
            (&mut self.key_floor, self.key_floor0)
        } else {
            (&mut self.floor, self.floor0)
        };
        *floor += (peak.clamp(base, 2.0 * base) - *floor) * w;
    }
}

type Key<'a> = Option<(&'a [f32], &'a [f32])>;

fn external_key<'a>(l: &[f32], r: &[f32], key: Key<'a>) -> Key<'a> {
    fn same(a: &[f32], b: &[f32]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
    }
    key.filter(|(kl, kr)| !same(l, kl) || !same(r, kr))
}

#[inline]
fn key_peak((l, r): (&[f32], &[f32]), i: usize) -> f32 {
    let at = |buf: &[f32]| finite(buf.get(i).copied().unwrap_or_default()).abs();
    at(l).max(at(r))
}

/// Linear meter values from one call to [`GateState::process`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessMeters {
    /// Block peak of the detector input, before the gain stage.
    pub peak: f32,
    /// Gate gain at the end of the block.
    pub gain: f32,
    /// Opening threshold used for this block.
    pub threshold: f32,
}

/// Audio-thread state of the linked peak-hold gate (spec §2.5).
#[derive(Debug)]
pub struct GateState {
    hold: u64,
    peak: f32,
    slow: f32,
    gain: f32,
    open: bool,
    closed_t: f32,
    sr: f64,
    bank: Option<Box<ToneBank>>,
}

impl GateState {
    /// Creates a closed gate without a noise profile.
    pub fn new(sr: f64) -> Self {
        Self {
            hold: 0,
            peak: 0.0,
            slow: 0.0,
            gain: 0.0,
            open: false,
            closed_t: 0.0,
            sr: sr.max(1.0),
            bank: None,
        }
    }

    /// Resets the envelopes and rebuilds the bank off the audio thread.
    pub fn prepare(&mut self, sr: f64, profile: &NoiseProfile) {
        *self = Self::new(sr);
        self.bank = ToneBank::build(profile, self.sr as f32);
    }

    /// Swaps banks without resetting the gate. Return the retired bank to the UI for disposal.
    #[must_use]
    pub fn install_bank(&mut self, bank: Option<Box<ToneBank>>) -> Option<Box<ToneBank>> {
        std::mem::replace(&mut self.bank, bank)
    }

    /// Filters and gates the main input in place. A missing right channel is mono.
    /// The optional raw sidechain only drives the detector. Realtime safe.
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32], key: Key<'_>, nr: f32) -> ProcessMeters {
        // Compare before de-humming so a copy of the input follows the filtered signal.
        let key = external_key(l, r, key);
        let sr = self.sr as f32;
        let seconds = l.len() as f32 / sr;
        let nr = finite(nr).clamp(0.0, 100.0);
        let mut threshold = db_to_lin(0.6 * nr - 80.0);
        let n_right = r.len().min(l.len());
        let (r, tail) = r.split_at_mut(n_right);
        for x in tail {
            *x = finite(*x);
        }
        if let Some(bank) = &mut self.bank {
            bank.filter(l, r);
            let floor = if key.is_some() { bank.key_floor } else { bank.floor };
            if nr > 0.0 && floor > 0.0 {
                threshold = finite(2.0 * bank.ring_boost_t + floor * db_to_lin(0.6 * (nr - NR_DEFAULT) + 6.0));
            }
            bank.ring_boost_t *= (-(l.len() as f32) / (0.06 * sr)).exp();
        }

        let hold = (0.014 * self.sr) as u64;
        let decay = |ms: f32| (-1000.0 / (ms * sr)).exp();
        let c5 = decay(5.0);
        let c80 = decay(80.0);
        let attack = 1.0 - decay(0.5);
        let c120 = decay(120.0);
        let c4 = decay(4.0);
        let close = 0.63 * threshold;
        let mut block_peak = 0.0f32;
        for (i, left) in l.iter_mut().enumerate() {
            let xl = finite(*left);
            let xr = finite(r.get(i).copied().unwrap_or_default());
            let a = key.map_or_else(|| xl.abs().max(xr.abs()), |k| key_peak(k, i));
            block_peak = block_peak.max(a);
            if a >= self.peak {
                self.peak = a;
                self.hold = hold;
            } else if self.hold > 0 {
                self.hold -= 1;
            } else {
                self.peak = (self.peak * c5).max(a);
            }
            self.slow = (self.slow * c80).max(self.peak);
            self.open = self.peak >= if self.open { close } else { threshold };
            if self.open {
                self.gain += (1.0 - self.gain) * attack;
            } else {
                let q = ((self.slow / self.peak.max(1e-9) - 1.4) / 2.6).clamp(0.0, 1.0);
                self.gain *= c120 + q * (c4 - c120);
                if self.gain < 1e-4 {
                    self.gain = 0.0;
                }
            }
            *left = xl * self.gain;
            if let Some(right) = r.get_mut(i) {
                *right = xr * self.gain;
            }
        }

        if self.open {
            self.closed_t = 0.0;
        } else {
            self.closed_t += seconds;
            if self.closed_t > 0.5
                && let Some(bank) = &mut self.bank
            {
                bank.adapt(key.is_some(), self.peak, seconds);
            }
        }
        ProcessMeters {
            peak: block_peak,
            gain: self.gain,
            threshold,
        }
    }
}

/// Three seconds of unfiltered audio and detector levels for Learn Noise.
#[derive(Debug)]
pub struct LearnCapture {
    /// Mono mix of the main input.
    pub mono: Vec<f32>,
    /// Stereo peak of the raw key per sample, or zero without a key.
    pub key: Vec<f32>,
    /// Number of samples to collect.
    pub target: usize,
    /// Whether the last captured block had a distinct key.
    pub has_key: bool,
}

impl LearnCapture {
    /// Allocates both buffers before recording starts.
    pub fn new(sr: f64) -> Self {
        let target = (3.0 * sr) as usize;
        let mut mono = Vec::new();
        let mut key = Vec::new();
        let target = if mono.try_reserve_exact(target).is_ok() && key.try_reserve_exact(target).is_ok() {
            target
        } else {
            0
        };
        Self {
            mono,
            key,
            target,
            has_key: false,
        }
    }

    /// Records a block before [`GateState::process`], without growing either allocation.
    pub fn push_block(&mut self, l: &[f32], r: &[f32], key: Key<'_>) {
        let room = self
            .target
            .min(self.mono.capacity())
            .saturating_sub(self.mono.len())
            .min(self.key.capacity().saturating_sub(self.key.len()));
        if room == 0 {
            return;
        }
        let key = external_key(l, r, key);
        self.has_key = key.is_some();
        for (i, &left) in l.iter().take(room).enumerate() {
            let right = r.get(i).copied().unwrap_or(left);
            self.mono.push(finite(0.5 * (finite(left) + finite(right))));
            self.key.push(key.map_or(0.0, |k| key_peak(k, i)));
        }
    }

    /// True when the UI can take the capture for analysis.
    pub fn is_complete(&self) -> bool {
        self.mono.len() >= self.target
    }

    /// Time left to record at the current sample rate.
    pub fn remaining_secs(&self, sr: f64) -> f64 {
        self.target.saturating_sub(self.mono.len()) as f64 / sr.max(1.0)
    }
}

/// Capture progress that the UI reads without the capture's lock, so a UI frame never
/// makes the audio thread skip a block of the capture.
#[derive(Default)]
pub struct LearnProgress {
    captured: AtomicUsize,
    target: AtomicUsize,
}

impl LearnProgress {
    /// UI thread, before the capture is armed.
    pub fn start(&self, capture: &LearnCapture) {
        self.captured.store(capture.mono.len(), Ordering::Relaxed);
        self.target.store(capture.target, Ordering::Release);
    }

    /// Audio thread, after each recorded block.
    pub fn update(&self, capture: &LearnCapture) {
        self.captured.store(capture.mono.len(), Ordering::Release);
    }

    /// True when the UI can take the capture for analysis.
    pub fn is_complete(&self) -> bool {
        self.captured.load(Ordering::Acquire) >= self.target.load(Ordering::Acquire)
    }

    /// Time left to record at the current sample rate.
    pub fn remaining_secs(&self, sr: f64) -> f64 {
        let left = self
            .target
            .load(Ordering::Acquire)
            .saturating_sub(self.captured.load(Ordering::Acquire));
        left as f64 / sr.max(1.0)
    }
}

/// New persistent measurements and the suggested Noise Reduction percentage.
#[derive(Debug)]
pub struct LearnResult {
    /// Learned tones and floors.
    pub profile: NoiseProfile,
    /// Automatic setting based on the detector's 80th percentile relative to its median.
    pub auto_nr: f32,
}

/// Median and 80th percentile of consecutive 14 ms absolute peaks, including the final partial window.
pub fn level_stats(buf: &[f32], sr: f64) -> (f32, f32) {
    if buf.is_empty() {
        return (0.0, 0.0);
    }
    let width = ((0.014 * sr) as usize).max(1);
    let mut peaks: Vec<f32> = buf
        .chunks(width)
        .map(|chunk| chunk.iter().fold(0.0f32, |peak, &x| peak.max(finite(x).abs())))
        .collect();
    peaks.sort_unstable_by(f32::total_cmp);
    let m = peaks.len();
    (peaks[m / 2].max(1e-5), peaks[(0.8 * m as f64) as usize].max(1e-5))
}

// Arrange powers by bin so each time median is a selection over one contiguous slice.
fn median_spectrum(mono: &[f32], n: usize) -> Vec<f32> {
    let hop = n / 4;
    let frames = 1 + (mono.len() - n) / hop;
    let window: Vec<_> = (0..n)
        .map(|i| {
            let phase = TAU * i as f32 / n as f32;
            0.35875 - 0.48829 * phase.cos() + 0.14128 * (2.0 * phase).cos() - 0.01168 * (3.0 * phase).cos()
        })
        .collect();
    let fft = FftPlanner::<f32>::new().plan_fft_forward(n);
    let mut buf = vec![Complex32::default(); n];
    let mut scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
    let mut powers = vec![0.0; frames * (n / 2)];
    for (frame, input) in mono.windows(n).step_by(hop).enumerate() {
        for ((bin, &x), &w) in buf.iter_mut().zip(input).zip(&window) {
            *bin = Complex32::new(finite(x) * w, 0.0);
        }
        fft.process_with_scratch(&mut buf, &mut scratch);
        for (band, bin) in powers.chunks_exact_mut(frames).zip(&buf) {
            band[frame] = finite(bin.norm_sqr());
        }
    }
    powers
        .chunks_exact_mut(frames)
        .map(|band| *band.select_nth_unstable_by(frames / 2, f32::total_cmp).1)
        .collect()
}

pub(super) fn find_tones(mono: &[f32], sr: f64) -> Vec<Tone> {
    let Some(n) = ((0.25 * sr) as usize).checked_next_power_of_two() else {
        return Vec::new();
    };
    let n = n.max(16);
    if n > mono.len() || !sr.is_finite() || sr <= 0.0 {
        return Vec::new();
    }
    let spectrum = median_spectrum(mono, n);
    let step = sr as f32 / n as f32;
    let scale = n as f32 * 0.35875 / 2.0;
    let min_power = 1e-11 * scale * scale;
    let mut tones = Vec::new();
    let mut neighborhood = [0.0; 80];
    for b in ((40.0 / step) as usize).max(5)..spectrum.len() - 5 {
        let power = spectrum[b];
        if power < min_power || spectrum[b - 4..=b + 4].iter().any(|&p| p > power) {
            continue;
        }
        let nearby = &spectrum[b.saturating_sub(40)..(b + 40).min(spectrum.len())];
        let values = &mut neighborhood[..nearby.len()];
        values.copy_from_slice(nearby);
        let q25 = *values.select_nth_unstable_by(nearby.len() / 4, f32::total_cmp).1;
        if power < 12.0 * q25 {
            continue;
        }
        let [a, beta, c] = [spectrum[b - 1], power, spectrum[b + 1]].map(|p| p.max(1e-30).ln());
        let delta = 0.5 * (a - c) / (a - 2.0 * beta + c).min(-1e-9);
        let log_power = beta - 0.25 * (a - c) * delta;
        let amp = log_power.exp().sqrt() / scale;
        if amp.is_finite() {
            tones.push(Tone {
                freq_hz: (b as f32 + delta) * step,
                amp,
            });
        }
    }
    tones.sort_by(|a, b| (b.freq_hz * b.amp).total_cmp(&(a.freq_hz * a.amp)));
    tones.truncate(MAX_TONES);
    tones
}

/// Runs the Learn Noise analysis (spec §2.6) on the UI thread.
pub fn analyze_capture(cap: &LearnCapture, sr: f64) -> LearnResult {
    let key_stats = if cap.has_key {
        level_stats(&cap.key, sr)
    } else {
        (0.0, 0.0)
    };
    let mut profile = NoiseProfile {
        floor: 1.0,
        key_floor: key_stats.0,
        tones: find_tones(&cap.mono, sr),
    };
    let mut filtered = cap.mono.clone();
    if let Some(mut bank) = ToneBank::build(&profile, sr as f32) {
        // With identical channels the shared energy equals the mono energy.
        bank.filter(&mut filtered, &mut []);
    }
    let residual = level_stats(&filtered[filtered.len() / 6..], sr);
    profile.floor = residual.0;
    let (lo, hi) = if cap.has_key { key_stats } else { residual };
    let auto_nr = if lo > 0.0 {
        let margin = (20.0 * (hi / lo).log10() + 3.0).clamp(6.0, 12.0);
        (NR_DEFAULT + (margin - 6.0) / 0.6).clamp(0.0, 100.0)
    } else {
        NR_DEFAULT
    };
    LearnResult { profile, auto_nr }
}

/// Writes the little-endian parameter and optional learned profile (spec §3.2).
pub fn encode_state(nr: f32, profile: &NoiseProfile) -> Vec<u8> {
    let mut bytes = nr.to_le_bytes().to_vec();
    if profile.is_learned() {
        bytes.extend(profile.floor.to_le_bytes());
        bytes.extend(profile.key_floor.to_le_bytes());
        for tone in profile.tones.iter().take(MAX_TONES) {
            bytes.extend(tone.freq_hz.to_le_bytes());
            bytes.extend(tone.amp.to_le_bytes());
        }
    }
    bytes
}

/// Reads both state layouts. A missing or non-finite parameter rejects the state.
/// Invalid profile fields are discarded independently, ignoring partial trailing words.
pub fn decode_state(bytes: &[u8]) -> Option<(f32, NoiseProfile)> {
    let mut words = bytes.as_chunks::<4>().0.iter().copied().map(f32::from_le_bytes);
    let nr = words.next()?;
    if !nr.is_finite() {
        return None;
    }
    if bytes.len() >= 8 && bytes.len().is_multiple_of(8) {
        words.next(); // 0.3.8 stored a second parameter before the profile.
    }
    let valid_level = |x: f32| x > 0.0 && x < 1000.0;
    let mut profile = NoiseProfile::default();
    if let (Some(floor), Some(key_floor)) = (words.next(), words.next())
        && valid_level(floor)
    {
        profile.floor = floor;
        if valid_level(key_floor) {
            profile.key_floor = key_floor;
        }
        while profile.tones.len() < MAX_TONES {
            let (Some(freq_hz), Some(amp)) = (words.next(), words.next()) else {
                break;
            };
            if (20.0..100_000.0).contains(&freq_hz) && valid_level(amp) {
                profile.tones.push(Tone { freq_hz, amp });
            }
        }
    }
    Some((nr.clamp(0.0, 100.0), profile))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;

    fn profile() -> NoiseProfile {
        NoiseProfile {
            floor: 0.001,
            key_floor: 0.0,
            tones: vec![
                Tone {
                    freq_hz: 60.0,
                    amp: 0.002,
                },
                Tone {
                    freq_hz: 120.0,
                    amp: 0.001,
                },
            ],
        }
    }

    fn bytes(words: &[f32]) -> Vec<u8> {
        words.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    #[test]
    fn state_matches_spec_and_migrates_two_parameters() {
        let empty = NoiseProfile::default();
        assert_eq!(encode_state(40.0, &empty), [0, 0, 32, 66]);
        assert_eq!(decode_state(&40f32.to_le_bytes()), Some((40.0, empty.clone())));
        assert_eq!(decode_state(&bytes(&[55.0, 88.0])), Some((55.0, empty)));
        let mut p = profile();
        let data = encode_state(40.0, &p);
        assert_eq!(data, bytes(&[40.0, 0.001, 0.0, 60.0, 0.002, 120.0, 0.001]));
        assert_eq!(decode_state(&data), Some((40.0, p.clone())));
        p.key_floor = 0.005;
        let mut legacy = encode_state(29.5, &p);
        legacy.splice(4..4, f32::NAN.to_le_bytes());
        assert_eq!(decode_state(&legacy), Some((29.5, p.clone())));
        p.tones.clear();
        assert_eq!(decode_state(&encode_state(9.0, &p)), Some((9.0, p)));
    }

    #[test]
    fn state_rejects_bad_parameters_and_skips_invalid_profile_fields() {
        for len in 0..4 {
            assert_eq!(decode_state(&[0; 4][..len]), None);
        }
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(decode_state(&bad.to_le_bytes()), None);
        }
        for floor in [f32::NAN, -1.0, 0.0, 1000.0, f32::INFINITY] {
            assert_eq!(
                decode_state(&bytes(&[-3.0, floor, 1.0])),
                Some((0.0, NoiseProfile::default()))
            );
        }
        let mut data = bytes(&[101.0, 0.25, f32::INFINITY]);
        for pair in [
            [19.9, 1.0],
            [100_000.0, 1.0],
            [f32::NAN, 1.0],
            [40.0, 0.0],
            [40.0, 1000.0],
            [40.0, f32::NAN],
        ] {
            data.extend(bytes(&pair));
        }
        data.extend(bytes(&[20.0, 0.5, 80.0, 0.8]));
        data.pop();
        let (nr, p) = decode_state(&data).unwrap();
        assert_eq!((nr, p.floor, p.key_floor), (100.0, 0.25, 0.0));
        assert_eq!(
            p.tones,
            [Tone {
                freq_hz: 20.0,
                amp: 0.5
            }]
        );
        let mut data = bytes(&[50.0, 1.0, 0.0]);
        for i in 0..70 {
            data.extend(bytes(&[100.0 + i as f32, 0.02]));
        }
        let (_, p) = decode_state(&data).unwrap();
        assert_eq!(p.tones.len(), MAX_TONES);
        assert_eq!(p.tones.last().unwrap().freq_hz, 163.0);
    }

    #[test]
    fn capture_is_bounded_and_compares_keys_by_bits_before_mixing() {
        let mut cap = LearnCapture::new(2.0);
        let pointers = (cap.mono.as_ptr(), cap.key.as_ptr());
        let l = [0.0, -0.5];
        let r = [1.0, 0.0];
        cap.push_block(&l, &r, Some((&l, &r)));
        assert!(!cap.has_key);
        assert_eq!(cap.remaining_secs(2.0), 2.0);
        cap.push_block(&l, &r, Some((&[-0.0, -0.5], &r)));
        assert!(cap.has_key);
        cap.push_block(&[0.3; 5], &[], Some((&[0.7], &[-0.8])));
        assert!(cap.is_complete());
        assert_eq!(cap.remaining_secs(2.0), 0.0);
        cap.push_block(&l, &r, None);
        assert_eq!(cap.mono, [0.5, -0.25, 0.5, -0.25, 0.3, 0.3]);
        assert_eq!(cap.key, [0.0, 0.0, 1.0, 0.5, 0.8, 0.0]);
        assert_eq!((cap.mono.as_ptr(), cap.key.as_ptr()), pointers);
    }

    #[test]
    fn levels_include_partial_windows_and_auto_nr_uses_key() {
        assert_eq!(level_stats(&[], SR), (0.0, 0.0));
        assert_eq!(level_stats(&[0.0; 3], SR), (1e-5, 1e-5));
        let mut peaks = [0.0; 57];
        peaks[3] = -1.0;
        peaks[16] = -2.0;
        peaks[29] = 3.0;
        peaks[55] = 4.0;
        peaks[56] = -5.0;
        assert_eq!(level_stats(&peaks, 1000.0), (3.0, 5.0));
        let mut cap = LearnCapture::new(1000.0);
        let mut key = vec![0.01; cap.target];
        key[2000..].fill(0.03);
        cap.push_block(&vec![0.0; cap.target], &[], Some((&key, &[])));
        let result = analyze_capture(&cap, 1000.0);
        assert!(result.profile.tones.is_empty());
        assert_eq!(result.profile.floor, 1e-5);
        assert_eq!(result.profile.key_floor, 0.01);
        assert_eq!(result.auto_nr, 50.0);
    }

    #[test]
    fn learns_harmonics_above_white_noise_and_measures_residual() {
        let mut cap = LearnCapture::new(SR);
        assert_eq!(cap.target, 144_000);
        let mut seed = 42u32;
        let input: Vec<_> = (0..cap.target)
            .map(|i| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let white = seed as i32 as f32 / i32::MAX as f32;
                let phase = TAU * 60.0 * i as f32 / SR as f32;
                0.01 * phase.sin() + 0.007 * (2.0 * phase).sin() + 0.003 * (3.0 * phase).sin() + 0.00005 * white
            })
            .collect();
        for block in input.chunks(257) {
            cap.push_block(block, block, None);
        }
        let result = analyze_capture(&cap, SR);
        let p = result.profile;
        for (f, amp) in [(60.0, 0.01), (120.0, 0.007), (180.0, 0.003)] {
            assert!(
                p.tones
                    .iter()
                    .any(|t| (t.freq_hz - f).abs() < 1.0 && (t.amp - amp).abs() < 0.0003),
                "{p:?}"
            );
        }
        assert_eq!(p.tones.len(), 3);
        assert!((p.tones[0].freq_hz - 120.0).abs() < 1.0);
        assert!((1e-5..0.0003).contains(&p.floor), "{p:?}");
        assert_eq!(p.key_floor, 0.0);
        assert!((40.0..=50.0).contains(&result.auto_nr));
    }

    fn hum(amp: f32) -> Vec<f32> {
        (0..48_000)
            .map(|i| amp * (TAU * 60.0 * i as f32 / SR as f32).sin())
            .collect()
    }

    #[test]
    fn zero_nr_removes_hum_but_preserves_a_loud_note_in_both_channels() {
        let mut p = profile();
        p.tones.truncate(1);
        let mut gate = GateState::new(SR);
        gate.prepare(SR, &p);
        let mut l = hum(0.002);
        let raw = l.clone();
        let mut meter = ProcessMeters::default();
        for (block, copy) in l.chunks_mut(256).zip(raw.chunks(256)) {
            meter = gate.process(block, &mut [], Some((copy, &[])), 0.0);
        }
        assert_eq!(meter.threshold, 0.0);
        assert!(meter.gain > 0.999);
        assert!(meter.peak < 1e-5, "{meter:?}");
        assert!(l[24_000..].iter().all(|x| x.abs() < 1e-5));
        let mut l = hum(0.002);
        let mut r = hum(0.04);
        gate.process(&mut l, &mut r, None, 0.0);
        for (channel, amp) in [(&l, 0.002), (&r, 0.04)] {
            let energy = channel[24_000..].iter().map(|x| x * x).sum::<f32>();
            let retained = (energy / 12_000.0).sqrt() / amp;
            assert!((0.85..0.95).contains(&retained), "{retained}");
        }
    }

    #[test]
    fn opening_hold_hysteresis_and_release() {
        let mut gate = GateState::new(SR);
        let m = gate.process(&mut [0.07; 256], &mut [], None, 100.0);
        assert!((m.threshold - 0.1).abs() < 1e-6);
        assert_eq!(m.gain, 0.0);
        let m = gate.process(&mut [0.2], &mut [], None, 100.0);
        assert!((m.gain - (1.0 - (-1.0f32 / 24.0).exp())).abs() < 1e-6);
        gate.process(&mut [0.0; 672], &mut [], None, 100.0);
        assert_eq!(gate.peak, 0.2);
        gate.process(&mut [0.0], &mut [], None, 100.0);
        assert!((gate.peak - 0.2 * (-1.0f32 / 240.0).exp()).abs() < 1e-6);
        gate.process(&mut [0.0631; 2000], &mut [], None, 100.0);
        assert!(gate.open);
        gate.process(&mut [0.0629; 2000], &mut [], None, 100.0);
        assert!(!gate.open);
        let m = gate.process(&mut [0.0; 4096], &mut [], None, 100.0);
        assert_eq!(m.gain, 0.0);
        let m = gate.process(&mut [0.0; 512], &mut [], None, 0.0);
        assert!(gate.open && m.gain > 0.999);
        gate.prepare(SR, &NoiseProfile::default());
        let m = gate.process(&mut [0.0], &mut [], None, 16.0);
        assert_eq!(m.threshold, 0.0);
        assert_eq!(gate.peak, 0.0);
        assert!(m.gain < 0.05);
    }

    #[test]
    fn external_key_triggers_without_leaking_and_uses_its_own_floor() {
        let mut gate = GateState::new(SR);
        let mut p = NoiseProfile {
            floor: 0.01,
            ..Default::default()
        };
        gate.prepare(SR, &p);
        let mut l = [0.0001; 512];
        let mut r = [0.0; 512];
        let key = [0.8; 512];
        let m = gate.process(&mut l, &mut r, Some((&[], &key)), NR_DEFAULT);
        assert_eq!(m.peak, 0.8);
        assert_eq!(m.threshold, db_to_lin(-56.0));
        assert!(m.gain > 0.999 && l[511] > 0.000099);
        assert!(l.iter().all(|&x| x <= 0.0001));
        assert_eq!(r, [0.0; 512]);
        p.key_floor = 0.02;
        let old = gate.install_bank(ToneBank::build(&p, SR as f32)).unwrap();
        assert_eq!(old.key_floor, 0.0);
        let m = gate.process(&mut l, &mut r, Some((&[], &key)), NR_DEFAULT);
        assert_eq!(m.threshold, p.key_floor * db_to_lin(6.0));
        let m = gate.process(&mut l, &mut r, None, NR_DEFAULT);
        assert_eq!(m.threshold, p.floor * db_to_lin(6.0));
    }

    #[test]
    fn ring_in_includes_skipped_tones_and_decays_over_sixty_ms() {
        let mut p = profile();
        p.tones[1].freq_hz = 21_600.0;
        let mut gate = GateState::new(SR);
        gate.prepare(SR, &p);
        assert_eq!(gate.bank.as_ref().unwrap().notches.len(), 1);
        let floor = p.floor * db_to_lin(6.0);
        for t in 0..3 {
            let m = gate.process(&mut [0.0; 2880], &mut [], None, NR_DEFAULT);
            assert!((m.threshold - floor - 0.006 * (-(t as f32)).exp()).abs() < 1e-8);
        }
    }

    #[test]
    fn closed_gate_adapts_only_after_half_a_second_within_learned_limits() {
        let mut p = profile();
        p.key_floor = 0.005;
        let mut gate = GateState::new(SR);
        gate.prepare(SR, &p);
        let mut l = hum(0.03);
        let key = vec![0.02; 24_000];
        for (i, half) in l.chunks_mut(24_000).enumerate() {
            gate.process(half, &mut [], Some((&key, &[])), 100.0);
            let bank = gate.bank.as_ref().unwrap();
            assert_eq!(bank.floor, p.floor);
            assert_eq!(bank.key_floor, if i == 0 { p.key_floor } else { 2.0 * p.key_floor });
            let tone = &bank.notches[0];
            assert_eq!(tone.x, if i == 0 { tone.x0 } else { 4.0 * tone.x0 });
        }
        gate.process(&mut [0.0; 24_000], &mut [], Some((&[0.0], &[])), 100.0);
        let bank = gate.bank.as_ref().unwrap();
        assert_eq!(bank.key_floor, p.key_floor);
        assert!((bank.notches[0].x - bank.notches[0].x0).abs() < 1e-8);
    }

    #[test]
    fn non_finite_audio_cannot_poison_subsequent_blocks() {
        let mut gate = GateState::new(SR);
        for p in [NoiseProfile::default(), profile()] {
            gate.prepare(SR, &p);
            let mut l = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0];
            let mut r = [0.0, f32::INFINITY];
            let m = gate.process(&mut l, &mut r, Some((&[f32::NAN], &[f32::INFINITY])), 100.0);
            assert_eq!(m.peak, 0.0);
            assert!(l.iter().chain(&r).all(|x| x.is_finite()));
            let m = gate.process(&mut [0.5; 512], &mut [], None, 0.0);
            assert!(m.peak > 0.4 && m.gain > 0.999);
        }
    }
}
