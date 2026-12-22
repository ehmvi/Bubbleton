//! Sine-windowed spectral dynamics with a quarter-window hop.
use super::{
    Band, Place, Settings,
    dynamics::{Times, gain, threshold},
    filter::amp,
    runtime::Frame,
};
use rustfft::{Fft, FftPlanner, num_complex::Complex64 as C};
use std::{f64::consts::PI, sync::Arc};

pub(super) fn size(s: &Settings, sr: f64) -> usize {
    if s.spectral_hq && s.bands.iter().any(|b| b.spectral && b.is_dynamic()) {
        ((sr / 48000. * 1024.) as usize).next_power_of_two().max(256)
    } else {
        0
    }
}

struct Bins {
    start: usize,
    weights: Vec<f64>,
    env: Vec<f64>,
    times: Times,
    avg: f64,
    live: f64,
}

impl Bins {
    fn new(b: &Band, sr: f64, n: usize) -> Self {
        let (lo, hi) = b.spectral_range(sr);
        let step = sr / n as f64;
        let start = ((lo / step) as usize).max(1);
        let end = ((hi / step).ceil() as usize).min(n / 2);
        let weight = b.weight();
        Self {
            start,
            weights: (start..=end).map(|i| weight(i as f64 * step)).collect(),
            env: vec![0.; end + 1 - start],
            times: Times::new(b, sr, n / 4),
            avg: -90.,
            live: 0.,
        }
    }

    fn measure(&mut self, b: &Band, io: &mut Stft, external: bool, k: f64) {
        let n = io.window.len() as f64;
        let level = |p: f64| 10. * (8. * p / (n * n)).max(1e-18).log10();
        let mut mean = 0.;
        for (i, p) in self.env.iter_mut().enumerate() {
            let j = i + self.start;
            let [l, r] = [io.bins[0][j], io.bins[1][j]];
            let y = if b.external && external {
                io.bins[2][j]
            } else {
                match b.place {
                    Place::Left => l,
                    Place::Right => r,
                    Place::Side => (l - r) * 0.5,
                    _ => (l + r) * 0.5,
                }
            };
            self.times.follow(p, y.norm_sqr());
            mean += level(*p);
        }
        let thr = threshold(&mut self.avg, b, mean / self.env.len() as f64, k, 9.);
        let h = ((1. - b.density / 100.) * 5.).round() as usize;
        self.live = 0.;
        for (i, w) in self.weights.iter().enumerate() {
            let total = self.env[i.saturating_sub(h)..(i + h + 1).min(self.env.len())]
                .iter()
                .sum();
            let g = gain(b.range * w, level(total), thr);
            if g.abs() > self.live.abs() {
                self.live = g;
            }
            let out = &mut io.gains[self.start + i];
            match b.place {
                Place::Stereo => {
                    out[0] += g;
                    out[1] += g;
                }
                Place::Left => out[0] += g,
                Place::Right => out[1] += g,
                Place::Mid => out[2] += g,
                Place::Side => out[3] += g,
            }
        }
    }
}

struct Stft {
    window: Vec<f64>,
    input: Vec<[f64; 3]>,
    output: Vec<Frame>,
    pos: usize,
    bins: [Vec<C>; 3],
    gains: Vec<[f64; 4]>,
    scratch: Vec<C>,
    forward: Arc<dyn Fft<f64>>,
    inverse: Arc<dyn Fft<f64>>,
}

impl Stft {
    fn new(n: usize) -> Self {
        let mut planner = FftPlanner::new();
        let forward = planner.plan_fft_forward(n);
        let inverse = planner.plan_fft_inverse(n);
        let len = forward.get_inplace_scratch_len().max(inverse.get_inplace_scratch_len());
        Self {
            forward,
            inverse,
            scratch: vec![C::default(); len],
            window: (0..n).map(|i| ((i as f64 + 0.5) * PI / n as f64).sin()).collect(),
            input: vec![[0.; 3]; n],
            output: vec![[0.; 2]; n],
            pos: 0,
            bins: std::array::from_fn(|_| vec![C::default(); n]),
            gains: vec![[0.; 4]; n / 2 + 1],
        }
    }

    fn analyze(&mut self, external: bool) {
        let n = self.window.len();
        self.gains.fill([0.; 4]);
        for (ch, buf) in self.bins.iter_mut().take(if external { 3 } else { 2 }).enumerate() {
            for (i, y) in buf.iter_mut().enumerate() {
                *y = C::from(self.window[i] * self.input[(self.pos + i) % n][ch]);
            }
            self.forward.process_with_scratch(buf, &mut self.scratch);
        }
    }

    fn synthesize(&mut self) {
        let n = self.window.len();
        for (i, g) in self.gains.iter().enumerate() {
            let [gl, gr, gm, gs] = g.map(amp);
            let l = self.bins[0][i] * gl;
            let r = self.bins[1][i] * gr;
            let m = (l + r) * (0.5 * gm);
            let side = (l - r) * (0.5 * gs);
            for (ch, v) in [m + side, m - side].into_iter().enumerate() {
                self.bins[ch][i] = v;
                if i > 0 && i < n / 2 {
                    self.bins[ch][n - i] = v.conj();
                }
            }
        }
        // Four overlapping squared sine windows sum to two.
        for (ch, buf) in self.bins[..2].iter_mut().enumerate() {
            self.inverse.process_with_scratch(buf, &mut self.scratch);
            for (i, y) in buf.iter().enumerate() {
                self.output[(self.pos + i) % n][ch] += y.re * self.window[i] * (0.5 / n as f64);
            }
        }
    }
}

pub(super) struct Hq {
    io: Stft,
    detectors: Vec<Option<Bins>>,
    k: f64,
    external: bool,
}

impl Hq {
    pub fn new(s: &Settings, sr: f64, n: usize) -> Self {
        Self {
            io: Stft::new(n),
            k: 0.5 * (n / 4) as f64 / sr,
            external: s.bands.iter().any(|b| b.is_dynamic() && b.spectral && b.external),
            detectors: s
                .bands
                .iter()
                .map(|b| (b.is_dynamic() && b.spectral).then(|| Bins::new(b, sr, n)))
                .collect(),
        }
    }

    pub fn inherit(&mut self, old: &mut Self) {
        std::mem::swap(&mut self.io, &mut old.io);
        for (cur, prev) in self.detectors.iter_mut().zip(&mut old.detectors) {
            if let (Some(a), Some(b)) = (cur, prev)
                && a.start == b.start
                && a.env.len() == b.env.len()
            {
                std::mem::swap(&mut a.env, &mut b.env);
                a.avg = b.avg;
                a.live = b.live;
            }
        }
    }

    pub fn live(&self, i: usize) -> Option<f32> {
        self.detectors.get(i)?.as_ref().map(|d| d.live as f32)
    }

    pub fn process(&mut self, s: &Settings, x: Frame, sc: Option<f64>) -> Frame {
        let io = &mut self.io;
        let n = io.input.len();
        io.input[io.pos] = [x[0], x[1], sc.unwrap_or_default()];
        let y = std::mem::take(&mut io.output[io.pos]);
        io.pos = (io.pos + 1) % n;
        if io.pos.is_multiple_of(n / 4) {
            let external = self.external && sc.is_some();
            io.analyze(external);
            for (b, d) in s.bands.iter().zip(&mut self.detectors) {
                if let Some(detector) = d {
                    detector.measure(b, io, external, self.k);
                }
            }
            io.synthesize();
        }
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::eq::{Filter, Shape};

    /// HQ auto threshold sits 9 dB over the running bin average (eq-dynamics-analyzer.md §2.5).
    #[test]
    fn auto_threshold_is_nine_db_over_the_average() {
        let b = Band {
            dynamic: true,
            spectral: true,
            auto: true,
            range: -30.,
            density: 100.,
            f: Filter {
                shape: Shape::TiltShelf,
                gain: 6.,
                ..Filter::default()
            },
            ..Band::default()
        };
        let (sr, n) = (48000., 1024);
        let mut bins = Bins::new(&b, sr, n);
        let mut io = Stft::new(n);
        let a = 3.;
        io.bins[0].fill(C::from(a));
        io.bins[1].fill(C::from(a));
        // Every bin at a steady level L whose average still lags 20 dB behind.
        let level = 10. * (8. * a * a / (n * n) as f64).log10();
        bins.env.fill(a * a);
        bins.avg = level - 20.;
        let k = 0.5 * (n / 4) as f64 / sr;
        bins.measure(&b, &mut io, false, k);
        assert!((bins.avg - (level - 20. + 20. * k)).abs() < 1e-9);
        assert!((bins.live - -0.5 * (20. * (1. - k) - 9.)).abs() < 1e-9, "{}", bins.live);
    }
}
