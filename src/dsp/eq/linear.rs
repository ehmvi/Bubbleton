//! Zero-phase FIR matrix. The delay lines belong to the stream, so both sides
//! of an edit crossfade can use the same spectra, even midway through a block.
use super::{Mode, Place, Settings, runtime::Frame};
use rustfft::{
    Fft, FftPlanner,
    num_complex::{Complex32 as C, Complex64},
};
use std::{f64::consts::PI, mem, sync::Arc};

const HEAD: usize = 128;
const FADE: usize = 2048;
// Block size of each FFT stage, and the most partitions any FIR length
// gives it (eq-phase-modes.md §2.3).
const STAGES: [(usize, usize); 3] = [(64, 14), (512, 30), (4096, 14)];

impl Settings {
    /// FIR length, zero in both IIR modes.
    pub fn fir_len(&self) -> usize {
        if self.mode == Mode::LinearPhase {
            4096 << self.resolution.min(4)
        } else {
            0
        }
    }
}

fn impulses(s: &Settings, sr: f64) -> Vec<Vec<f32>> {
    let n = s.fir_len();
    let mut mag = vec![[1.; 4]; n / 2 + 1];
    let mut cross = false;
    for b in s.bands.iter().filter(|b| b.on) {
        let h = b.scaled(s.scale).prototype();
        cross |= matches!(b.place, Place::Mid | Place::Side);
        for (i, g) in mag.iter_mut().enumerate() {
            let v = h.magnitude((sr * i as f64 / n as f64).max(1.));
            match b.place {
                Place::Stereo => {
                    g[0] *= v;
                    g[1] *= v;
                }
                Place::Left => g[0] *= v,
                Place::Right => g[1] *= v,
                Place::Mid => g[2] *= v,
                Place::Side => g[3] *= v,
            }
        }
    }
    let inverse = FftPlanner::new().plan_fft_inverse(n);
    let mut buf = vec![Complex64::default(); n];
    let mut taps = Vec::new();
    // Main L, main R, R into L, L into R.
    for ch in 0..if cross { 4 } else { 2 } {
        for (i, x) in buf.iter_mut().enumerate() {
            let [l, r, m, d] = mag[i.min(n - i)];
            let v = 0.5 * [l * (m + d), r * (m + d), r * (m - d), l * (m - d)][ch];
            // Even a hundred stacked boosts must not poison an FFT with infinity.
            *x = Complex64::from(if v.is_finite() { v.clamp(-1e20, 1e20) } else { 0. });
        }
        inverse.process(&mut buf);
        taps.push(
            (0..n)
                .map(|i| {
                    let t = (i as f64 + 0.5) / n as f64;
                    let edge = t.min(1. - t);
                    let win = if edge < 0.1 {
                        0.5 - 0.5 * (PI * edge / 0.1).cos()
                    } else {
                        1.
                    };
                    (buf[(i + n / 2) % n].re * win / n as f64) as f32
                })
                .collect(),
        );
    }
    taps
}

/// Taps [start, end) of one uniformly partitioned stage, as eq-phase-modes.md §2.3 lays
/// them out: B = 64, 512, 4096, each stage starting at tap 2B.
fn layout(len: usize) -> impl Iterator<Item = (usize, usize)> {
    let mut start = HEAD;
    STAGES.into_iter().map_while(move |(b, _)| {
        (start < len).then(|| {
            let end = if 32 * b < len && 8 * b <= 16384 { 16 * b } else { len };
            (mem::replace(&mut start, end), end)
        })
    })
}

fn transform(plan: &dyn Fft<f32>, buf: &mut [C], scratch: &mut [C]) {
    #[cfg(test)]
    tests::FFT_POINTS.with(|n| n.set(n.get() + buf.len()));
    plan.process_with_scratch(buf, scratch);
}

/// The direct-form history of the first taps, stored twice for wrap-free reads.
struct Head {
    ring: [Vec<f32>; 2],
    pos: usize,
}

impl Head {
    fn new() -> Self {
        Self {
            ring: std::array::from_fn(|_| vec![0.; 2 * HEAD]),
            pos: 0,
        }
    }

    /// The previous HEAD - 1 inputs of a channel, oldest first.
    fn history(&self, ch: usize) -> &[f32] {
        &self.ring[ch][self.pos + 1..self.pos + HEAD]
    }

    fn push(&mut self, x: [f32; 2]) {
        for (ring, v) in self.ring.iter_mut().zip(x) {
            ring[self.pos] = v;
            ring[self.pos + HEAD] = v;
        }
        self.pos = (self.pos + 1) % HEAD;
    }
}

/// Overlap-save history for a single partition size. All resolutions keep
/// the largest history so increasing resolution also preserves the tail.
///
/// A stage starts at tap 2B, so an input block is complete one block before
/// the first output that needs it. Its transform and every kernel's products
/// for the next output block are spread over that block (eq-phase-modes.md
/// §2.3), so no single sample does a whole block's work.
struct Stage {
    b: usize,
    input: [Vec<f32>; 2],
    pos: usize,
    spectra: Vec<[Vec<C>; 2]>,
    cursor: usize,
    /// Channels of the newest block transformed so far.
    transformed: usize,
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    scratch: Vec<C>,
}

impl Stage {
    fn new((b, parts): (usize, usize)) -> Self {
        let mut planner = FftPlanner::new();
        let forward = planner.plan_fft_forward(2 * b);
        let inverse = planner.plan_fft_inverse(2 * b);
        let scratch = vec![C::default(); forward.get_inplace_scratch_len().max(inverse.get_inplace_scratch_len())];
        Self {
            b,
            forward,
            inverse,
            scratch,
            input: std::array::from_fn(|_| vec![0.; 2 * b]),
            pos: 0,
            cursor: 0,
            transformed: 2,
            // One more than the partitions: a kernel that arrives midway
            // through a block also needs the block before the newest.
            spectra: vec![std::array::from_fn(|_| vec![C::default(); 2 * b]); parts + 1],
        }
    }

    /// Spectrum of the input block `age` blocks older than the newest.
    fn spectrum(&self, age: usize, ch: usize) -> &[C] {
        &self.spectra[(self.cursor + age) % self.spectra.len()][ch]
    }

    /// Runs the steps that are due by this sample, in order: the newest
    /// block's transforms, then the current and the fading kernel.
    fn work(&mut self, mut kernels: [Option<&mut Partitions>; 2]) {
        for p in kernels.iter_mut().flatten() {
            p.ready(self);
        }
        let total = 2 + kernels.iter().flatten().map(|p| p.steps()).sum::<usize>();
        let due = ((self.pos + 1) * total).div_ceil(self.b);
        let mut done = self.transformed + kernels.iter().flatten().map(|p| p.step).sum::<usize>();
        while done < due {
            if self.transformed < 2 {
                let slot = &mut self.spectra[self.cursor][self.transformed];
                transform(&*self.forward, slot, &mut self.scratch);
                self.transformed += 1;
            } else if let Some(p) = kernels.iter_mut().flatten().find(|p| p.step < p.steps()) {
                p.advance(self);
            } else {
                break;
            }
            done += 1;
        }
    }

    fn push(&mut self, x: [f32; 2], kernels: [Option<&mut Partitions>; 2]) {
        for (buf, v) in self.input.iter_mut().zip(x) {
            buf[self.b + self.pos] = v;
        }
        self.pos += 1;
        if self.pos < self.b {
            return;
        }
        self.pos = 0;
        self.cursor = (self.cursor + self.spectra.len() - 1) % self.spectra.len();
        for (buf, freq) in self.input.iter_mut().zip(&mut self.spectra[self.cursor]) {
            for (y, x) in freq.iter_mut().zip(&*buf) {
                *y = C::from(*x);
            }
            buf.copy_within(self.b.., 0);
        }
        self.transformed = 0;
        for p in kernels.into_iter().flatten() {
            mem::swap(&mut p.out, &mut p.next);
            p.step = 0;
        }
    }
}

struct Partitions {
    // One vector per path, consecutive frequency responses of B-tap partitions.
    coeff: Vec<Vec<C>>,
    parts: usize,
    sum: [Vec<C>; 2],
    /// Output of the block in progress, and of the next one being built.
    out: Vec<[f32; 2]>,
    next: Vec<[f32; 2]>,
    /// Steps done towards `next`: one per partition, then one inverse transform per channel.
    step: usize,
    ready: bool,
}

impl Partitions {
    fn new(stage: &mut Stage, taps: &[Vec<f32>], (start, end): (usize, usize)) -> Self {
        let b = stage.b;
        let parts = (end - start).div_ceil(b);
        let coeff = taps
            .iter()
            .map(|h| {
                let mut freq = vec![C::default(); 2 * b * parts];
                for (i, buf) in freq.chunks_exact_mut(2 * b).enumerate() {
                    let from = start + i * b;
                    for (v, x) in buf.iter_mut().zip(&h[from..(from + b).min(end)]) {
                        *v = C::from(*x / (2 * b) as f32);
                    }
                    transform(&*stage.forward, buf, &mut stage.scratch);
                }
                freq
            })
            .collect();
        Self {
            coeff,
            parts,
            sum: std::array::from_fn(|_| vec![C::default(); 2 * b]),
            out: vec![[0.; 2]; b],
            next: vec![[0.; 2]; b],
            step: 0,
            ready: false,
        }
    }

    fn steps(&self) -> usize {
        self.parts + 2
    }

    /// Accumulates partition `part` against the block `age` blocks older than
    /// partition 0 uses for the next output block.
    fn accumulate(&mut self, stage: &Stage, part: usize, age: usize) {
        let b2 = 2 * stage.b;
        for (dst, sum) in self.sum.iter_mut().enumerate() {
            for path in (dst..self.coeff.len()).step_by(2) {
                let src = if path < 2 { dst } else { 1 - dst };
                let h = &self.coeff[path][part * b2..(part + 1) * b2];
                for ((acc, a), b) in sum.iter_mut().zip(stage.spectrum(part + age, src)).zip(h) {
                    *acc += a * b;
                }
            }
        }
    }

    fn finish(&mut self, stage: &mut Stage, dst: usize, into_next: bool) {
        let sum = &mut self.sum[dst];
        transform(&*stage.inverse, sum, &mut stage.scratch);
        let out = if into_next { &mut self.next } else { &mut self.out };
        for (v, z) in out.iter_mut().zip(&sum[stage.b..]) {
            v[dst] = z.re;
        }
        sum.fill(C::default());
    }

    fn advance(&mut self, stage: &mut Stage) {
        if self.step < self.parts {
            self.accumulate(stage, self.step, 0);
        } else {
            self.finish(stage, self.step - self.parts, true);
        }
        self.step += 1;
    }

    /// A kernel installed midway through a block has no output for it yet.
    /// Build it at once, from the blocks the stage has already transformed.
    fn ready(&mut self, stage: &mut Stage) {
        if self.ready {
            return;
        }
        self.ready = true;
        for part in 0..self.parts {
            self.accumulate(stage, part, 1);
        }
        for dst in 0..2 {
            self.finish(stage, dst, false);
        }
        self.step = 0;
    }
}

#[derive(Default)]
struct Kernel {
    head: Vec<Vec<f32>>,
    parts: Vec<Partitions>,
}

impl Kernel {
    fn output(&self, head: &Head, stages: &[Stage], x: [f32; 2]) -> [f32; 2] {
        let mut y = [0.; 2];
        for (i, taps) in self.head.iter().enumerate() {
            let src = if i < 2 { i } else { 3 - i };
            let history = head.history(src);
            y[i % 2] += history.iter().zip(taps).map(|(x, h)| x * h).sum::<f32>() + x[src] * taps[HEAD - 1];
        }
        for (p, s) in self.parts.iter().zip(stages) {
            for (v, z) in y.iter_mut().zip(p.out[s.pos]) {
                *v += z;
            }
        }
        y
    }
}

pub(super) struct Linear {
    head: Head,
    stages: Vec<Stage>,
    current: Kernel,
    previous: Kernel,
    fade: usize,
}

impl Linear {
    pub fn new(s: &Settings, sr: f64) -> Self {
        let taps = impulses(s, sr);
        let mut stages: Vec<_> = STAGES.map(Stage::new).into();
        let parts = stages
            .iter_mut()
            .zip(layout(s.fir_len()))
            .map(|(stage, span)| {
                // A fresh stream has no history: its first output block is silence.
                let mut p = Partitions::new(stage, &taps, span);
                p.ready = true;
                p
            })
            .collect();
        let head = taps.iter().map(|h| h[..HEAD].iter().rev().copied().collect()).collect();
        Self {
            head: Head::new(),
            stages,
            current: Kernel { head, parts },
            previous: Kernel::default(),
            fade: FADE,
        }
    }

    pub fn inherit(&mut self, old: &mut Self) {
        mem::swap(&mut self.head, &mut old.head);
        mem::swap(&mut self.stages, &mut old.stages);
        mem::swap(&mut self.previous, &mut old.current);
        for p in &mut self.current.parts {
            p.ready = false;
        }
        self.fade = 0;
    }

    pub fn fading(&self) -> bool {
        self.fade < FADE
    }

    pub fn process(&mut self, x: Frame) -> Frame {
        let x = x.map(|v| v as f32);
        let fading = self.fading();
        let mut current = self.current.parts.iter_mut();
        let mut previous = self.previous.parts.iter_mut().filter(|_| fading);
        for stage in &mut self.stages {
            stage.work([current.next(), previous.next()]);
        }
        let mut y = self.current.output(&self.head, &self.stages, x);
        if fading {
            let old = self.previous.output(&self.head, &self.stages, x);
            let t = self.fade as f32 / FADE as f32;
            for (v, a) in y.iter_mut().zip(old) {
                *v = a + (*v - a) * t;
            }
            self.fade += 1;
        }
        self.head.push(x);
        let mut current = self.current.parts.iter_mut();
        let mut previous = self.previous.parts.iter_mut().filter(|_| fading);
        for stage in &mut self.stages {
            stage.push(x, [current.next(), previous.next()]);
        }
        y.map(f64::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::eq::{Band, Engine, Filter, Prepared, Shape};
    use std::cell::Cell;
    use std::f64::consts::TAU;

    thread_local! {
        /// FFT points transformed on this thread, for the work bound below.
        pub(super) static FFT_POINTS: Cell<usize> = const { Cell::new(0) };
    }

    fn settings() -> Settings {
        Settings {
            mode: Mode::LinearPhase,
            resolution: 0,
            bands: vec![Band {
                f: Filter {
                    gain: 9.,
                    hz: 1500.,
                    ..Filter::default()
                },
                ..Band::default()
            }],
            ..Settings::default()
        }
    }

    fn impulse(s: Settings) -> Vec<f32> {
        let mut y = vec![0.; 4096];
        y[0] = 1.;
        let mut e = Engine::new(Prepared::new(s, 48000.));
        e.process(&mut y, &mut [0.; 4096]);
        y
    }

    #[test]
    fn symmetry_delay_and_magnitude() {
        let mut s = settings();
        let y = impulse(s.clone());
        assert_eq!(y.iter().position(|v| *v > 1.), Some(2048));
        for k in 1..2048 {
            assert!((y[2048 - k] - y[2048 + k]).abs() < 1e-6);
        }
        s.mode = Mode::ZeroLatency;
        let z = impulse(s);
        for hz in [100., 750., 1500., 3000., 18000.] {
            let mag = |ir: &[f32]| {
                ir.iter()
                    .enumerate()
                    .map(|(i, x)| Complex64::from_polar(*x as f64, TAU * i as f64 * hz / 48000.))
                    .sum::<Complex64>()
                    .norm()
            };
            assert!((mag(&y) - mag(&z)).abs() < 0.005);
        }
    }

    #[test]
    fn cross_matrix_and_history() {
        let mut s = settings();
        s.bands[0].place = Place::Mid;
        let mut y = [0.; 4096];
        let mut r = y;
        y[0] = 1.;
        let mut e = Engine::new(Prepared::new(s.clone(), 48000.));
        e.process(&mut y, &mut r);
        assert!(r[2048] > 0.01);
        for i in 0..4096 {
            assert!((y[i] - r[i] - if i == 2048 { 1. } else { 0. }).abs() < 1e-6);
        }

        // Start a fade partway through every partition. At Medium the fade
        // ends before any newly supplied input could reach the centre tap.
        s.resolution = 1;
        s.bands.clear();
        let mut e = Engine::new(Prepared::new(s.clone(), 48000.));
        e.process(&mut [1.; 8911], &mut [1.; 8911]);
        s.bands.push(Band {
            f: Filter {
                shape: Shape::LowShelf,
                gain: 6.020599913279624,
                ..Filter::default()
            },
            ..Band::default()
        });
        let mut edit = Prepared::new(s, 48000.);
        e.install(&mut edit);
        let mut l = [1.; 5000];
        e.process(&mut l, &mut [1.; 5000]);
        for (i, x) in l.iter().enumerate() {
            let expected = 1. + i.min(FADE) as f32 / FADE as f32;
            assert!((x - expected).abs() < 1e-4, "sample {i}, {x} expected {expected}");
        }
    }

    #[test]
    fn latency_includes_hq_and_bypass() {
        let mut s = settings();
        s.bands[0].dynamic = true;
        s.bands[0].range = -3.;
        s.bands[0].spectral = true;
        s.spectral_hq = true;
        s.bypass = true;
        for resolution in 0..5 {
            s.resolution = resolution;
            let plan = Prepared::new(s.clone(), 48000.);
            let n = (2048 << resolution) + 1024;
            assert_eq!(plan.latency_samples(), n);
            let mut l = vec![0.; n + 1];
            l[0] = 1.;
            let mut r = l.clone();
            Engine::new(plan).process(&mut l, &mut r);
            assert_eq!(l[n], 1.);
            assert!(l[..n].iter().all(|v| *v == 0.));
        }
    }

    fn noise(n: usize, seed: u64) -> Vec<f32> {
        let mut state = seed;
        (0..n)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (state >> 40) as f32 / (1u64 << 23) as f32 - 1.
            })
            .collect()
    }

    /// Exact linear convolution in f64, through one large FFT.
    fn convolve(x: &[f32], h: &[f32]) -> Vec<f64> {
        let n = (x.len() + h.len()).next_power_of_two();
        let mut planner = FftPlanner::new();
        let mut spectrum = |v: &[f32]| {
            let mut buf: Vec<Complex64> = v.iter().map(|&s| Complex64::from(f64::from(s))).collect();
            buf.resize(n, Complex64::default());
            planner.plan_fft_forward(n).process(&mut buf);
            buf
        };
        let (a, b) = (spectrum(x), spectrum(h));
        let mut y: Vec<_> = a.iter().zip(&b).map(|(a, b)| a * b).collect();
        planner.plan_fft_inverse(n).process(&mut y);
        y.iter().take(x.len()).map(|z| z.re / n as f64).collect()
    }

    /// What `taps` (main L, main R, R into L, L into R) make of the stereo input.
    fn reference(taps: &[Vec<f32>], x: &[Vec<f32>; 2]) -> [Vec<f64>; 2] {
        std::array::from_fn(|dst| {
            let mut y = convolve(&x[dst], &taps[dst]);
            if let Some(h) = taps.get(dst + 2) {
                for (v, c) in y.iter_mut().zip(convolve(&x[1 - dst], h)) {
                    *v += c;
                }
            }
            y
        })
    }

    fn matrix(resolution: usize) -> [Settings; 2] {
        let mut s = settings();
        s.resolution = resolution;
        s.bands.push(Band {
            place: Place::Mid,
            f: Filter {
                shape: Shape::HighShelf,
                gain: -6.,
                hz: 300.,
                ..Filter::default()
            },
            ..Band::default()
        });
        let mut edit = s.clone();
        edit.bands[0].f.gain = -4.;
        edit.bands[1].place = Place::Side;
        [s, edit]
    }

    #[test]
    fn spread_convolver_matches_direct_convolution() {
        for resolution in 0..5 {
            let [a, b] = matrix(resolution);
            let len = a.fir_len();
            // Install the edit midway through a block of every stage.
            let edit = len + 3 * 4096 + 1000;
            let n = edit + len + 2 * 4096;
            let x = [noise(n, 1), noise(n, 2)];
            let (ta, tb) = (impulses(&a, 48000.), impulses(&b, 48000.));
            let (ya, yb) = (reference(&ta, &x), reference(&tb, &x));
            let mut linear = Linear::new(&a, 48000.);
            let mut worst = 0f64;
            for i in 0..n {
                if i == edit {
                    let mut next = Linear::new(&b, 48000.);
                    next.inherit(&mut linear);
                    linear = next;
                }
                let y = linear.process([f64::from(x[0][i]), f64::from(x[1][i])]);
                let t = (i.saturating_sub(edit) as f64 / FADE as f64).min(1.);
                for ch in 0..2 {
                    let expected = if i < edit {
                        ya[ch][i]
                    } else {
                        ya[ch][i] + (yb[ch][i] - ya[ch][i]) * t
                    };
                    worst = worst.max((y[ch] - expected).abs());
                }
            }
            assert!(worst < 2e-5, "resolution {resolution}: {worst}");
        }
    }

    #[test]
    fn no_callback_does_a_whole_partition() {
        // Maximum resolution, four paths, 64-sample callbacks at any alignment.
        let [a, b] = matrix(4);
        let mut linear = Linear::new(&a, 48000.);
        let mut points = Vec::new();
        let mut edit = None;
        for i in 0..4 * 65536 {
            if i == 3 * 65536 + 777 {
                let mut next = Linear::new(&b, 48000.);
                next.inherit(&mut linear);
                linear = next;
                edit = Some(i);
            }
            FFT_POINTS.set(0);
            linear.process([0.5; 2]);
            points.push(FFT_POINTS.get());
        }
        let window = |range: std::ops::Range<usize>| {
            points[range]
                .windows(64)
                .map(|w| w.iter().sum::<usize>())
                .max()
                .unwrap_or(0)
        };
        let edit = edit.unwrap();
        // Per callback at most: stage 1 a whole block (four 128-point
        // transforms), stage 2 three steps of 1024 points, stage 3 one step
        // of 8192. The old convolver transformed 4 * (8192 + 2048 + 256) =
        // 41984 points in the one sample that ended each 4096-sample block.
        assert!(window(0..edit) <= 4 * 128 + 3 * 1024 + 8192, "{}", window(0..edit));
        // A fading kernel doubles the steps; the edit itself builds the new
        // kernel's current blocks in the callback that installs it.
        let fading = window(edit + 64..edit + FADE);
        assert!(fading <= 6 * 128 + 5 * 1024 + 8192, "{fading}");
    }

    /// The kernel's Tukey window tapers the outer 10 % at each end (eq-phase-modes.md §2.2.3).
    #[test]
    fn kernel_tapers_its_outer_tenth() {
        let mut s = settings();
        s.bands[0].f = Filter {
            gain: 12.,
            hz: 60.,
            q: 20.,
            ..Filter::default()
        };
        let n = s.fir_len();
        let taps = impulses(&s, 48000.);
        let h = s.bands[0].scaled(s.scale).prototype();
        let mut raw: Vec<_> = (0..n)
            .map(|i| Complex64::from(h.magnitude((48000. * i.min(n - i) as f64 / n as f64).max(1.))))
            .collect();
        FftPlanner::new().plan_fft_inverse(n).process(&mut raw);
        let peak = raw.iter().map(|x| x.re.abs()).fold(0., f64::max);
        let mut checked = 0;
        for i in (0..n / 2).step_by(7) {
            let raw = raw[(i + n / 2) % n].re / n as f64;
            if raw.abs() < 1e-4 * peak / n as f64 {
                continue;
            }
            let t = (i as f64 + 0.5) / n as f64;
            let expected = if t < 0.1 { 0.5 - 0.5 * (PI * t / 0.1).cos() } else { 1. };
            assert!((f64::from(taps[0][i]) / raw - expected).abs() < 1e-4, "{i}");
            checked += usize::from(t > 0.05 && t < 0.1);
        }
        assert!(checked > 20, "{checked}");
    }
}
