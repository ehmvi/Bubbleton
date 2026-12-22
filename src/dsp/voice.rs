//! Voice Cleaner. The detector sees the undelayed signal after the learned
//! notches. Only the audio going to the linked EQ and expander waits.

use super::gate::{Notch, Tone, build_notches, find_tones};
use std::f64::consts::{FRAC_1_SQRT_2, TAU};

const CENTRES: [f64; 30] = [
    20., 25., 31.5, 40., 50., 63., 80., 100., 125., 160., 200., 250., 315., 400., 500., 630., 800., 1000., 1250.,
    1600., 2000., 2500., 3150., 4000., 5000., 6300., 8000., 10000., 12500., 16000.,
];
/// Maximum number of powers in a saved room profile.
pub(crate) const MAX_BANDS: usize = CENTRES.len();
const STEP: usize = 16;
const GAINS: usize = 85;
type Row = [f64; MAX_BANDS];

fn centres(sr: f64) -> &'static [f64] {
    &CENTRES[..CENTRES.partition_point(|&f| f < 0.42 * sr)]
}

/// The measured room. Runtime adaptation never modifies these values.
#[derive(Default, Debug, PartialEq)]
pub(crate) struct Profile {
    pub tones: Vec<Tone>,
    pub bands: Vec<f32>,
}

/// Shared by the audio delay line and the host's compensation calculation.
pub(crate) fn latency(sr: f64, ms: f32) -> usize {
    (sr * f64::from(ms.clamp(0., 20.)) / 1000.).ceil() as usize
}

// Use double precision for the low bands where the poles are close to DC.
#[derive(Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

#[derive(Default)]
struct State {
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn new(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    #[inline]
    fn run(&self, x: f64, s: &mut State) -> f64 {
        let y = self.b0 * x + s.z1;
        s.z1 = self.b1 * x - self.a1 * y + s.z2;
        s.z2 = self.b2 * x - self.a2 * y;
        y
    }

    fn power(&self, omega: f64) -> f64 {
        let (sin, cos) = omega.sin_cos();
        // Multiply numerator and denominator by exp(i omega).
        let norm = |x: f64, y: f64, z: f64| ((x + z) * cos + y).powi(2) + ((x - z) * sin).powi(2);
        norm(self.b0, self.b1, self.b2) / norm(1., self.a1, self.a2)
    }
}

#[derive(Clone, Copy)]
enum Shape {
    Low,
    Mid,
    High,
}

struct Design {
    shape: Shape,
    sin: f64,
    cos: f64,
}

impl Design {
    fn new(shape: Shape, freq: f64, sr: f64) -> Self {
        let (sin, cos) = (TAU * freq / sr).sin_cos();
        Self { shape, sin, cos }
    }

    fn band(i: usize, n: usize, sr: f64) -> Self {
        if i == 0 {
            Self::new(Shape::Low, 22.4, sr)
        } else if i + 1 == n {
            Self::new(Shape::High, CENTRES[i] / 1.12, sr)
        } else {
            Self::new(Shape::Mid, CENTRES[i], sr)
        }
    }

    fn detector(&self) -> Biquad {
        let c = self.cos;
        let (alpha, b0, b1, b2) = match self.shape {
            Shape::Mid => {
                let a = self.sin / 8.64;
                (a, a, 0., -a)
            }
            Shape::Low => (self.sin * FRAC_1_SQRT_2, (1. - c) / 2., 1. - c, (1. - c) / 2.),
            Shape::High => (self.sin * FRAC_1_SQRT_2, (1. + c) / 2., -1. - c, (1. + c) / 2.),
        };
        Biquad::new(b0, b1, b2, 1. + alpha, -2. * c, 1. - alpha)
    }

    fn eq(&self, db: f64) -> Biquad {
        let a = 10f64.powf(db / 40.);
        let c = self.cos;
        if matches!(self.shape, Shape::Mid) {
            let alpha = self.sin / 6.;
            return Biquad::new(
                1. + alpha * a,
                -2. * c,
                1. - alpha * a,
                1. + alpha / a,
                -2. * c,
                1. - alpha / a,
            );
        }
        let sign = if matches!(self.shape, Shape::Low) { -1. } else { 1. };
        let p = a + 1.;
        let q = a - 1.;
        let beta = 2. * a.sqrt() * self.sin * FRAC_1_SQRT_2;
        let b = p + sign * q * c;
        let d = p - sign * q * c;
        Biquad::new(
            a * (b + beta),
            -2. * a * (sign * q + p * c),
            a * (b - beta),
            d + beta,
            2. * (sign * q - p * c),
            d - beta,
        )
    }
}

fn coefficient(dt: f64, seconds: f64) -> f64 {
    1. - (-dt / seconds).exp()
}

struct Detector {
    filter: Biquad,
    state: State,
    rise: f64,
    fall: f64,
    sum: f64,
    fast: f64,
}

impl Detector {
    fn new(design: &Design, f: f64, dt: f64) -> Self {
        Self {
            filter: design.detector(),
            state: State::default(),
            rise: coefficient(dt, (0.7 / f).max(0.0007)),
            fall: coefficient(dt, (5. / f).max(0.012)),
            sum: 0.,
            fast: 0.,
        }
    }

    fn sample(&mut self, mono: f64) {
        let y = self.filter.run(mono, &mut self.state);
        self.sum += y * y;
    }

    fn finish(&mut self) -> f64 {
        let p = std::mem::take(&mut self.sum) / STEP as f64;
        self.fast += (p - self.fast) * if p > self.fast { self.rise } else { self.fall };
        p
    }
}

/// Consume a completed mono capture on the UI thread, reusing its storage.
pub(crate) fn learn(mut mono: Vec<f32>, sr: f64) -> Profile {
    let tones = find_tones(&mono, sr);
    for mut notch in build_notches(&tones, sr as f32) {
        notch.process(&mut mono, &mut [], false);
    }
    let freqs = centres(sr);
    let mut powers = Vec::with_capacity(mono.len() / STEP);
    let mut bands = Vec::with_capacity(freqs.len());
    for (i, &f) in freqs.iter().enumerate() {
        let mut detector = Detector::new(&Design::band(i, freqs.len(), sr), f, STEP as f64 / sr);
        powers.clear();
        for (block, samples) in mono.as_chunks::<STEP>().0.iter().enumerate() {
            for &x in samples {
                detector.sample(f64::from(x));
            }
            detector.finish();
            if block * STEP >= mono.len() / 6 {
                powers.push(detector.fast as f32);
            }
        }
        let k = powers.len() * 90 / 100;
        let power = if powers.is_empty() {
            0.
        } else {
            *powers.select_nth_unstable_by(k, f32::total_cmp).1
        };
        bands.push(power.max(1e-14));
    }
    Profile { tones, bands }
}

struct Band {
    detector: Detector,
    weight: f64,
    slow: f64,
    learned: f64,
    noise: f64,
    quiet: f64,
    minima: [f64; 2],
    gain_db: f64,
    command_db: f64,
    design: Design,
    eq: Biquad,
    states: [State; 2],
}

impl Band {
    fn update(&mut self, timing: &Timing, wrap: bool, sens: f64, reduction: f64) -> f64 {
        let p = self.detector.finish();
        let fast = self.detector.fast;
        self.slow += (p - self.slow) * timing.average;
        if self.learned > 0. {
            if self.noise * sens > fast {
                self.quiet += timing.dt;
                if self.quiet > 0.4 {
                    let estimate = (2.2 * self.slow).clamp(self.learned, 4. * self.learned);
                    self.noise += (estimate - self.noise) * (0.5 * timing.dt).min(1.);
                }
            } else {
                self.quiet = 0.;
            }
        } else {
            let [cur, prev] = &mut self.minima;
            *cur = cur.min(self.slow);
            if wrap {
                self.noise = 2.2 * cur.min(*prev);
                *prev = *cur;
                *cur = f64::MAX;
            }
        }
        let remaining = 1. - self.noise * sens / fast.max(1e-20);
        let target = if remaining > 0. {
            (10. * remaining.log10()).max(-reduction)
        } else {
            -reduction
        };
        self.gain_db += (target - self.gain_db)
            * if target > self.gain_db {
                timing.open
            } else {
                timing.close
            };
        p * 10f64.powf(self.gain_db / 10.) * self.weight
    }
}

struct Timing {
    dt: f64,
    average: f64,
    open: f64,
    close: f64,
    level: f64,
    slow_attack: f64,
}

impl Timing {
    fn new(sr: f64) -> Self {
        let dt = STEP as f64 / sr;
        Self {
            dt,
            average: coefficient(dt, 0.1),
            open: coefficient(dt, 0.0007),
            close: coefficient(dt, 0.12),
            level: coefficient(dt, 0.015),
            slow_attack: coefficient(dt, 0.15),
        }
    }
}

struct Expander {
    level: f64,
    open: f64,
    hold: f64,
    env: f64,
    gain: f64,
    target: f64,
}

impl Expander {
    fn update(&mut self, power: f64, t: &Timing, p: &Controls) {
        self.level += (power - self.level) * t.level;
        let db = 10. * self.level.max(1e-12).log10();
        self.open = if db >= p.threshold { self.open + t.dt } else { 0. };
        let target = (db - p.threshold).clamp(-p.range, 0.);
        let speed = if target > self.env {
            if self.open >= 0.002 {
                self.hold = 0.08;
                p.attack
            } else {
                t.slow_attack
            }
        } else if self.hold > 0. {
            self.hold -= t.dt;
            0.
        } else {
            p.release
        };
        self.env += (target - self.env) * speed;
        self.target = 10f64.powf(self.env / 20.);
    }
}

struct Controls {
    reduction: f64,
    sens: f64,
    threshold: f64,
    range: f64,
    attack: f64,
    release: f64,
}

impl Controls {
    fn new(dt: f64, params: [f32; 7]) -> Self {
        let [reduction, sensitivity, threshold, range, attack, release, _] = params.map(f64::from);
        Self {
            reduction,
            sens: 10f64.powf(sensitivity / 10.),
            threshold,
            range,
            attack: coefficient(dt, (attack / 1000.).max(1e-4)),
            release: coefficient(dt, (release / 1000.).max(0.001)),
        }
    }
}

// Each filter affects neighbouring centres. Invert the response at -12 dB
// once, then use the measured cascade error to refine the commands each step.
struct Correction {
    responses: Vec<Row>,
    inverse: Vec<Row>,
}

impl Correction {
    fn new(bands: &[Band], sr: f64) -> Self {
        let n = bands.len();
        let mut responses = Vec::with_capacity(n * GAINS);
        let mut matrix = vec![[0.; MAX_BANDS]; n];
        let mut inverse = matrix.clone();
        for (j, band) in bands.iter().enumerate() {
            inverse[j][j] = 1.;
            for k in 0..GAINS {
                let eq = band.design.eq(k as f64 - 60.);
                let mut row = [0.; MAX_BANDS];
                for i in 0..n {
                    row[i] = 10. * eq.power(TAU * CENTRES[i] / sr).log10();
                    if k == 48 {
                        matrix[i][j] = row[i] / -12.;
                    }
                }
                responses.push(row);
            }
        }
        for i in 0..n {
            let pivot = matrix[i][i];
            for j in 0..n {
                matrix[i][j] /= pivot;
                inverse[i][j] /= pivot;
            }
            for k in 0..n {
                if k == i {
                    continue;
                }
                let factor = matrix[k][i];
                for j in 0..n {
                    matrix[k][j] -= factor * matrix[i][j];
                    inverse[k][j] -= factor * inverse[i][j];
                }
            }
        }
        Self { responses, inverse }
    }

    fn update(&self, bands: &mut [Band]) {
        let mut error = [0.; MAX_BANDS];
        let error = &mut error[..bands.len()];
        for (e, b) in error.iter_mut().zip(bands.iter()) {
            *e = b.gain_db;
        }
        for (table, b) in self.responses.as_chunks::<GAINS>().0.iter().zip(bands.iter()) {
            let u = (b.command_db + 60.).clamp(0., 83.999);
            let k = u as usize;
            let fraction = u - k as f64;
            for (i, e) in error.iter_mut().enumerate() {
                let lo = table[k][i];
                *e -= lo + fraction * (table[k + 1][i] - lo);
            }
        }
        for (row, b) in self.inverse.iter().zip(bands) {
            let delta = row.iter().zip(error.iter()).map(|(m, e)| m * e).sum::<f64>();
            b.command_db = (b.command_db + delta).clamp(-60., 24.);
            b.eq = b.design.eq(b.command_db);
        }
    }
}

/// All storage and response tables are prepared off the audio thread.
pub(crate) struct Cleaner {
    sr: f64,
    notches: Vec<Notch>,
    bands: Vec<Band>,
    correction: Correction,
    delay: Vec<[f32; 2]>,
    write: usize,
    count: usize,
    window: f64,
    timing: Timing,
    expander: Expander,
    removing: f32,
}

impl Cleaner {
    /// Build a fresh cascade, falling back to tracking when the profile is too short.
    pub fn new(sr: f64, profile: &Profile) -> Self {
        let freqs = centres(sr);
        let learned = profile.bands.len() >= freqs.len();
        let timing = Timing::new(sr);
        let hp = Design::new(Shape::High, 150., sr).detector();
        let lp = Design::new(Shape::Low, 2000., sr).detector();
        let mut bands = Vec::with_capacity(freqs.len());
        for (i, &f) in freqs.iter().enumerate() {
            let omega = TAU * f / sr;
            let design = Design::band(i, freqs.len(), sr);
            let noise = if learned { f64::from(profile.bands[i]) } else { 0. };
            bands.push(Band {
                detector: Detector::new(&design, f, timing.dt),
                weight: hp.power(omega) * lp.power(omega) / 1.6,
                slow: 0.,
                learned: noise,
                noise,
                quiet: 0.,
                minima: [f64::MAX; 2],
                gain_db: 0.,
                command_db: 0.,
                eq: design.eq(0.),
                design,
                states: Default::default(),
            });
        }
        Self {
            sr,
            notches: build_notches(&profile.tones, sr as f32),
            correction: Correction::new(&bands, sr),
            bands,
            delay: vec![[0.; 2]; latency(sr, 20.) + 1],
            write: 0,
            count: 0,
            window: 0.,
            timing,
            expander: Expander {
                level: 0.,
                open: 0.,
                hold: 0.,
                env: 0.,
                gain: 1.,
                target: 1.,
            },
            removing: 0.,
        }
    }

    fn update(&mut self, p: &Controls) {
        self.window += self.timing.dt;
        let wrap = self.window > 0.75;
        if wrap {
            self.window = 0.;
        }
        let mut speech = 0.;
        let mut sum = 0.;
        for b in &mut self.bands {
            speech += b.update(&self.timing, wrap, p.sens, p.reduction);
            sum += b.gain_db;
        }
        self.correction.update(&mut self.bands);
        self.expander.update(speech, &self.timing, p);
        self.removing = (sum / self.bands.len().max(1) as f64 + self.expander.env) as f32;
    }

    /// Returns the last completed detector step's mean cut plus expansion in dB.
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32], params: [f32; 7]) -> f32 {
        let p = Controls::new(self.timing.dt, params);
        let delay = latency(self.sr, params[6]);
        for notch in &mut self.notches {
            notch.process(l, r, true);
        }
        let finite = |x: f32| if x.is_finite() { x } else { 0. };
        let len = self.delay.len();
        for (i, left) in l.iter_mut().enumerate() {
            let xl = finite(*left);
            let xr = finite(r.get(i).copied().unwrap_or(xl));
            let mono = (f64::from(xl) + f64::from(xr)) * 0.5;
            self.delay[self.write] = [xl, xr];
            let [mut a, mut b] = self.delay[(self.write + len - delay) % len].map(f64::from);
            self.write = (self.write + 1) % len;
            for band in &mut self.bands {
                band.detector.sample(mono);
                a = band.eq.run(a, &mut band.states[0]);
                b = band.eq.run(b, &mut band.states[1]);
            }
            let exp = &mut self.expander;
            exp.gain += (exp.target - exp.gain) * 0.02;
            *left = finite((a * exp.gain) as f32);
            if let Some(right) = r.get_mut(i) {
                *right = finite((b * exp.gain) as f32);
            }
            self.count += 1;
            if self.count == STEP {
                self.count = 0;
                self.update(&p);
            }
        }
        self.removing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48000.;
    const DEFAULTS: [f32; 7] = [20., 3., -50., 12., 2., 150., 8.];

    fn noise(n: usize) -> Vec<f32> {
        let mut seed = 42u32;
        (0..n)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                0.001 * seed as i32 as f32 / i32::MAX as f32
            })
            .collect()
    }

    fn sine(i: usize, f: f64) -> f32 {
        (TAU * f * i as f64 / SR).sin() as f32
    }

    fn power(x: &[f32]) -> f64 {
        x.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / x.len() as f64
    }

    #[test]
    fn detector_and_eq_responses() {
        for (sr, n) in [(16000., 26), (22050., 27), (32000., 29), (44100., 30), (96000., 30)] {
            assert_eq!(centres(sr).len(), n);
        }
        let dsp = Cleaner::new(SR, &Profile::default());
        for (i, fc) in [(0, 22.4), (17, 1000.), (29, 16000. / 1.12)] {
            let b = &dsp.bands[i];
            let angle = TAU * fc / SR;
            let peak = if i == 17 { 1. } else { 0.5 };
            assert!((b.detector.filter.power(angle) - peak).abs() < 1e-8);
            let db = 10. * b.design.eq(-12.).power(angle).log10();
            assert!((db + 12. * peak).abs() < 1e-8);
        }
        let mid = &dsp.bands[17];
        assert!((mid.weight - 0.588).abs() < 0.002);
        let omega = TAU * 2000. / SR;
        assert!((mid.detector.filter.power(omega) - 0.0229).abs() < 0.0005);
        assert!(dsp.bands[0].design.eq(-12.).power(omega) > 0.999);
        assert!(dsp.bands[29].design.eq(-12.).power(omega) > 0.999);
    }

    #[test]
    fn detector_and_band_gain_time_constants() {
        let t = Timing::new(SR);
        let mut d = Detector::new(&Design::band(17, 30, SR), 1000., t.dt);
        d.sum = STEP as f64;
        d.finish();
        let initial = 1. - (-t.dt / 0.0007).exp();
        assert!((d.fast - initial).abs() < 1e-12);
        for _ in 0..36 {
            d.finish();
        }
        assert!((d.fast - initial * (-1f64).exp()).abs() < 1e-12);

        let mut dsp = Cleaner::new(
            SR,
            &Profile {
                tones: vec![],
                bands: vec![1e-6; 30],
            },
        );
        let band = &mut dsp.bands[17];
        for _ in 0..360 {
            band.update(&t, false, 2., 20.);
        }
        let closed = -20. * (1. - (-1f64).exp());
        assert!((band.gain_db - closed).abs() < 1e-10);
        band.detector.sum = STEP as f64;
        band.update(&t, false, 2., 20.);
        let target = 10. * (1. - 2e-6 / initial).log10();
        assert!((band.gain_db - (closed + (target - closed) * initial)).abs() < 1e-10);
    }

    #[test]
    fn learn_hum_and_room_then_preserve_a_word() {
        let mut room = noise(144000);
        for (i, v) in room.iter_mut().enumerate() {
            *v += 0.01 * sine(i, 60.);
        }
        let profile = learn(room, SR);
        assert!(
            profile
                .tones
                .iter()
                .any(|t| (t.freq_hz - 60.).abs() < 0.1 && (t.amp - 0.01).abs() < 0.0002)
        );
        assert_eq!(profile.bands.len(), 30);
        assert!(
            profile.bands.iter().all(|&p| (1e-14..1e-6).contains(&p)),
            "{:?}",
            profile.bands
        );
        assert!((3e-9..4e-8).contains(&profile.bands[17]));
        assert!(profile.bands[5] < 1e-8, "remove the hum before measuring the room");
        let mut dsp = Cleaner::new(SR, &profile);
        let mut signal = noise(72000);
        let before = power(&signal[48000..]);
        let mut params = DEFAULTS;
        params[3] = 0.; // Measure the band cuts independently of broadband expansion.
        let meter = dsp.process(&mut signal, &mut [], params);
        let cut = 10. * (power(&signal[48000..]) / before).log10();
        assert!((cut + 20.).abs() < 2., "{cut} dB");
        assert!((meter + 20.).abs() < 0.5, "{meter} dB");
        let mut word: Vec<_> = (0..12000).map(|i| 0.1 * sine(i, 1000.)).collect();
        let before = power(&word);
        dsp.process(&mut word, &mut [], params);
        let change = 10. * (power(&word[2400..]) / before).log10();
        assert!(change.abs() < 0.5, "{change} dB");
    }

    #[test]
    fn expander_confirmation_attack_hold_and_release() {
        let t = Timing::new(16000.); // One millisecond per update.
        let p = Controls::new(t.dt, DEFAULTS);
        let mut e = Expander {
            level: 0.,
            open: 0.,
            hold: 0.,
            env: 0.,
            gain: 1.,
            target: 1.,
        };
        for _ in 0..150 {
            e.update(0., &t, &p);
        }
        assert!((e.env + 12. * (1. - (-1f64).exp())).abs() < 1e-9);
        let start = e.env;
        e.update(1., &t, &p);
        assert_eq!(e.hold, 0.);
        assert!((e.env - start * (-1f64 / 150.).exp()).abs() < 1e-9);
        let start = e.env;
        for _ in 0..2 {
            e.update(1., &t, &p);
        }
        assert!((e.env - start * (-1f64).exp()).abs() < 1e-9);
        assert_eq!(e.hold, 0.08);
        let held = e.env;
        e.level = 0.;
        for _ in 0..80 {
            e.update(0., &t, &p);
        }
        assert_eq!(e.env, held);
        for _ in 0..150 {
            e.update(0., &t, &p);
        }
        assert!((e.env + 12. - (held + 12.) * (-1f64).exp()).abs() < 1e-9);
    }

    #[test]
    fn partial_profile_uses_two_window_minimum_and_learned_floor_adapts_only_in_quiet() {
        let mut dsp = Cleaner::new(
            SR,
            &Profile {
                tones: vec![],
                bands: vec![0.1; 29],
            },
        );
        let mut x = noise(37000);
        dsp.process(&mut x[..35000], &mut [], DEFAULTS);
        assert!(dsp.bands.iter().all(|b| b.noise == 0.));
        dsp.process(&mut x[35000..], &mut [], DEFAULTS);
        let band = &mut dsp.bands[17];
        assert!(band.noise > 0.);
        assert_eq!(band.noise, 2.2 * band.minima[1]);
        let previous = band.noise;
        band.slow = 1.;
        band.update(&dsp.timing, true, 2., 20.);
        assert_eq!(band.noise, previous);
        band.noise = 0.01;
        band.learned = 0.01;
        band.detector.fast = 0.;
        for _ in 0..399 {
            band.slow = 1.;
            band.update(&Timing::new(16000.), false, 2., 20.);
        }
        assert_eq!(band.noise, 0.01);
        for _ in 0..2000 {
            band.slow = 1.;
            band.update(&Timing::new(16000.), false, 2., 20.);
        }
        assert!((band.noise - (0.04 - 0.03 * (-1f64).exp())).abs() < 0.00002);
    }

    #[test]
    fn blocks_mono_stereo_link_and_invalid_audio() {
        let profile = Profile {
            tones: vec![Tone {
                freq_hz: 60.,
                amp: 0.001,
            }],
            bands: vec![1e-7; 30],
        };
        let mut a = Cleaner::new(SR, &profile);
        let mut b = Cleaner::new(SR, &profile);
        let mut mono: Vec<_> = (0..10001).map(|i| 0.01 * sine(i, 60.) + 0.02 * sine(i, 800.)).collect();
        let mut left = mono.clone();
        let mut right = mono.clone();
        let level = a.process(&mut mono, &mut [], DEFAULTS);
        let mut other = 0.;
        for (l, r) in left.chunks_mut(73).zip(right.chunks_mut(73)) {
            other = b.process(l, r, DEFAULTS);
        }
        assert_eq!(level, other);
        assert_eq!(mono, left);
        assert_eq!(mono, right);

        // A quieter right channel keeps its relative level through the linked cascade.
        let mut l = noise(8000);
        let mut r: Vec<_> = l.iter().map(|x| 0.25 * x).collect();
        let mut linked = Cleaner::new(SR, &profile);
        linked.process(&mut l, &mut r, DEFAULTS);
        assert!(l.iter().zip(r).all(|(&x, y)| x * 0.25 == y));

        let mut a = Cleaner::new(SR, &Profile::default());
        let mut b = Cleaner::new(SR, &Profile::default());
        let mut l: Vec<_> = (0..12000).map(|i| 0.1 * sine(i, 1000.)).collect();
        let mut r: Vec<_> = l.iter().map(|v| -v).collect();
        let mut silence = vec![0.; l.len()];
        assert_eq!(
            a.process(&mut l, &mut r, DEFAULTS),
            b.process(&mut silence, &mut [], DEFAULTS)
        );
        assert!(l.iter().zip(&r).all(|(&x, &y)| x == -y));
        assert!(silence.iter().all(|&x| x == 0.));
        let mut x = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::from_bits(1)].repeat(500);
        let mut y = x.clone();
        assert!(b.process(&mut x, &mut y, DEFAULTS).is_finite());
        assert!(x.iter().chain(&y).all(|v| v.is_finite()));
        assert_eq!(learn(vec![0.; 15], SR).bands, [1e-14; 30]);
    }
}
