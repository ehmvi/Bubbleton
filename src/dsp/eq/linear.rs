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
// A stage of size B begins at tap B, so the preceding input block is
// complete by the time the first sample of its output is due.
const STAGES: [(usize, usize); 3] = [(HEAD, 1024), (1024, 4096), (4096, 65536)];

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

/// Overlap-save history for a single partition size. All resolutions keep
/// the largest history so increasing resolution also preserves the tail.
struct Stage {
    b: usize,
    input: [Vec<f32>; 2],
    pos: usize,
    spectra: Vec<[Vec<C>; 2]>,
    cursor: usize,
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    scratch: Vec<C>,
    sum: Vec<C>,
}

impl Stage {
    fn new((b, end): (usize, usize)) -> Self {
        let mut planner = FftPlanner::new();
        let forward = planner.plan_fft_forward(2 * b);
        let inverse = planner.plan_fft_inverse(2 * b);
        let scratch = vec![C::default(); forward.get_inplace_scratch_len().max(inverse.get_inplace_scratch_len())];
        Self {
            b,
            forward,
            inverse,
            scratch,
            sum: vec![C::default(); 2 * b],
            input: std::array::from_fn(|_| vec![0.; 2 * b]),
            pos: 0,
            cursor: 0,
            spectra: vec![std::array::from_fn(|_| vec![C::default(); 2 * b]); end / b - 1],
        }
    }

    fn push(&mut self, x: [f32; 2]) {
        for (buf, v) in self.input.iter_mut().zip(x) {
            buf[self.b + self.pos] = v;
        }
        self.pos += 1;
        if self.pos == self.b {
            self.pos = 0;
            self.cursor = (self.cursor + self.spectra.len() - 1) % self.spectra.len();
            for (buf, freq) in self.input.iter_mut().zip(&mut self.spectra[self.cursor]) {
                for (y, x) in freq.iter_mut().zip(&*buf) {
                    *y = C::from(*x);
                }
                self.forward.process_with_scratch(freq, &mut self.scratch);
                buf.copy_within(self.b.., 0);
            }
        }
    }
}

struct Partitions {
    // One vector per path, consecutive frequency responses of B-tap partitions.
    coeff: Vec<Vec<C>>,
    out: Vec<[f32; 2]>,
    ready: bool,
}

impl Partitions {
    fn new(stage: &mut Stage, taps: &[Vec<f32>], end: usize) -> Self {
        let b = stage.b;
        let coeff = taps
            .iter()
            .map(|h| {
                let h = &h[b..end.min(h.len())];
                let mut freq = vec![C::default(); 2 * h.len()];
                for (part, buf) in h.chunks_exact(b).zip(freq.chunks_exact_mut(2 * b)) {
                    for (v, x) in buf.iter_mut().zip(part) {
                        *v = C::from(*x / (2 * b) as f32);
                    }
                    stage.forward.process_with_scratch(buf, &mut stage.scratch);
                }
                freq
            })
            .collect();
        Self {
            coeff,
            out: vec![[0.; 2]; b],
            ready: false,
        }
    }

    fn add(&mut self, stage: &mut Stage, y: &mut [f32; 2]) {
        if stage.pos == 0 || !self.ready {
            self.ready = true;
            for dst in 0..2 {
                stage.sum.fill(C::default());
                for path in (dst..self.coeff.len()).step_by(2) {
                    let src = if path < 2 { dst } else { 1 - dst };
                    for (i, h) in self.coeff[path].chunks_exact(2 * stage.b).enumerate() {
                        let x = &stage.spectra[(stage.cursor + i) % stage.spectra.len()][src];
                        for ((acc, a), b) in stage.sum.iter_mut().zip(x).zip(h) {
                            *acc += a * b;
                        }
                    }
                }
                stage.inverse.process_with_scratch(&mut stage.sum, &mut stage.scratch);
                for (v, z) in self.out.iter_mut().zip(&stage.sum[stage.b..]) {
                    v[dst] = z.re;
                }
            }
        }
        for (v, z) in y.iter_mut().zip(self.out[stage.pos]) {
            *v += z;
        }
    }
}

#[derive(Default)]
struct Kernel {
    head: Vec<Vec<f32>>,
    parts: Vec<Partitions>,
}

impl Kernel {
    fn run(&mut self, stages: &mut [Stage], x: [f32; 2]) -> [f32; 2] {
        let mut y = [0.; 2];
        let first = &stages[0];
        for (i, taps) in self.head.iter().enumerate() {
            let src = if i < 2 { i } else { 3 - i };
            let history = &first.input[src][first.pos + 1..first.pos + HEAD];
            y[i % 2] += history.iter().zip(taps).map(|(x, h)| x * h).sum::<f32>() + x[src] * taps[HEAD - 1];
        }
        for (p, s) in self.parts.iter_mut().zip(stages) {
            p.add(s, &mut y);
        }
        y
    }
}

pub(super) struct Linear {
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
            .zip(STAGES)
            .filter(|(stage, _)| stage.b < s.fir_len())
            .map(|(stage, (_, end))| Partitions::new(stage, &taps, end))
            .collect();
        let head = taps.iter().map(|h| h[..HEAD].iter().rev().copied().collect()).collect();
        Self {
            stages,
            current: Kernel { head, parts },
            previous: Kernel::default(),
            fade: FADE,
        }
    }

    pub fn inherit(&mut self, old: &mut Self) {
        mem::swap(&mut self.stages, &mut old.stages);
        mem::swap(&mut self.previous, &mut old.current);
        self.fade = 0;
    }

    pub fn fading(&self) -> bool {
        self.fade < FADE
    }

    pub fn process(&mut self, x: Frame) -> Frame {
        let x = x.map(|v| v as f32);
        let mut y = self.current.run(&mut self.stages, x);
        if self.fading() {
            let old = self.previous.run(&mut self.stages, x);
            let t = self.fade as f32 / FADE as f32;
            for (v, a) in y.iter_mut().zip(old) {
                *v = a + (*v - a) * t;
            }
            self.fade += 1;
        }
        for stage in &mut self.stages {
            stage.push(x);
        }
        y.map(f64::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::eq::{Band, Engine, Filter, Prepared, Shape};
    use std::f64::consts::TAU;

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
}
