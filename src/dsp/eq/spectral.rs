use super::{
    Band, Filter, Shape,
    dynamics::{Envelope, Times},
    filter::{Biquad, amp},
    runtime::State,
};
use std::f64::consts::{LN_2, TAU};

impl Band {
    /// Frequency limits shared by the sub-band and FFT processors.
    pub fn spectral_range(&self, sr: f64) -> (f64, f64) {
        let top = (sr * 0.45).clamp(23., 20000.);
        let f = self.f.hz;
        let (lo, hi) = match self.f.shape {
            Shape::LowCut | Shape::HighShelf => (f / 1.5, top),
            Shape::HighCut | Shape::LowShelf => (20., 1.5 * f),
            Shape::TiltShelf | Shape::FlatTilt => (20., top),
            _ => {
                let bw = 2. * (0.5 / self.f.q).asinh() / LN_2;
                (f * (-bw).exp2(), f * bw.exp2())
            }
        };
        let lo = lo.clamp(20., top / 1.1);
        (lo, hi.max(lo * 1.1).min(top))
    }

    pub(super) fn weight(&self) -> impl Fn(f64) -> f64 + use<> {
        let tilt = matches!(self.f.shape, Shape::TiltShelf | Shape::FlatTilt);
        let h = Filter { gain: 12., ..self.f }.prototype();
        move |hz| {
            if tilt {
                1.
            } else {
                (20. * h.magnitude(hz).log10() / 12.).clamp(0., 1.)
            }
        }
    }
}

struct Tuning {
    alpha: f64,
    cos: f64,
}
impl Tuning {
    fn peak(&self, gain: f64) -> Biquad {
        let a = amp(gain * 0.5);
        let x = self.alpha / a;
        let y = self.alpha * a;
        let k = 1. / (1. + x);
        let mid = -2. * self.cos * k;
        Biquad {
            a: [mid, (1. - x) * k],
            b: [(1. + y) * k, mid, (1. - y) * k],
        }
    }
}

pub(super) struct Cell {
    tuning: Tuning,
    weight: f64,
    detector: Biquad,
    key: [State; 2],
    env: Envelope,
    db: f64,
    peak: Biquad,
    state: [State; 2],
}

impl Cell {
    pub fn build(b: &Band, sr: f64) -> Vec<Self> {
        let (lo, hi) = b.spectral_range(sr);
        let oct = (hi / lo).log2();
        let n = (oct * (1. + 0.05 * b.density)).ceil().clamp(2., 32.) as usize;
        let step = 1.5 * oct / n as f64;
        let q = (step * 0.5).exp2() / (step.exp2() - 1.);
        let center = |i: usize| lo * (hi / lo).powf((i as f64 + 0.5) / n as f64);
        let w = |i| TAU * center(i) / sr;
        let weight = b.weight();
        let mut sum = 0.;
        let mut cells = Vec::with_capacity(n);
        for i in 0..n {
            let (sin, cos) = w(i).sin_cos();
            let alpha = sin / (2. * q);
            let tuning = Tuning { alpha, cos };
            let peak = tuning.peak(-12.);
            for j in 0..n {
                sum += 20. * peak.magnitude(w(j)).log10();
            }
            let k = 1. / (1. + alpha);
            let detector = Biquad {
                a: [-2. * cos * k, (1. - alpha) * k],
                b: [alpha * k, 0., -alpha * k],
            };
            cells.push(Self {
                tuning,
                weight: weight(center(i)),
                detector,
                key: Default::default(),
                env: Envelope::default(),
                db: 0.,
                peak: Default::default(),
                state: Default::default(),
            });
        }
        let norm = (sum / (-12. * n as f64)).max(1.);
        for c in &mut cells {
            c.weight /= norm;
        }
        cells
    }

    pub fn feed(&mut self, t: Times, x: f64) {
        let y = self.key[0].run(self.detector, x);
        let y = self.key[1].run(self.detector, y);
        self.env.feed(t, y);
    }

    pub fn update(&mut self, b: &Band, sr: f64) -> f64 {
        let db = self.env.read(b, sr, self.weight);
        if db == 0. {
            self.db = 0.;
            self.state = Default::default();
        } else if (db - self.db).abs() > 0.02 {
            self.db = db;
            self.peak = self.tuning.peak(db);
        }
        db
    }

    pub fn run(&mut self, slot: usize, x: f64) -> f64 {
        if self.db == 0. {
            x
        } else {
            self.state[slot].run(self.peak, x)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::eq::{Engine, Prepared, Settings};

    fn plan(hq: bool, bypass: bool, sr: f64) -> Prepared {
        let b = Band {
            f: Filter {
                hz: 1500.,
                q: 2.,
                ..Filter::default()
            },
            spectral: true,
            dynamic: true,
            range: -12.,
            threshold: -36.,
            auto: false,
            ..Band::default()
        };
        Prepared::new(
            Settings {
                bands: vec![b],
                spectral_hq: hq,
                bypass,
                ..Settings::default()
            },
            sr,
        )
    }

    #[test]
    fn in_band_reduction() {
        for hq in [false, true] {
            let mut e = Engine::new(plan(hq, false, 48000.));
            let tone = |i: usize, hz: f64| (TAU * i as f64 * hz / 48000.).sin();
            let mut l: Vec<_> = (0..16384)
                .map(|i| (0.4 * (tone(i, 1500.) + tone(i, 9000.))) as f32)
                .collect();
            let mut r = l.clone();
            e.process(&mut l, &mut r);
            let amplitude = |hz| {
                l[8192..]
                    .iter()
                    .enumerate()
                    .map(|(i, y)| *y as f64 * tone(i, hz))
                    .sum::<f64>()
                    / 4096.
            };
            assert!(amplitude(1500.).abs() < 0.25, "hq {hq}: {}", amplitude(1500.));
            assert!((amplitude(9000.) - 0.4).abs() < 0.02);
            assert!(e.live_gain(0) < -2.);
        }
    }

    #[test]
    fn spectral_latency_and_bypass() {
        assert_eq!(plan(false, false, 48000.).latency_samples(), 0);
        for (sr, n) in [(44100., 1024), (48000., 1024), (96000., 2048)] {
            for bypass in [false, true] {
                let p = plan(true, bypass, sr);
                assert_eq!(p.latency_samples(), n);
                let mut e = Engine::new(p);
                let mut l = vec![0.; n * 2];
                l[0] = 0.001;
                let mut r = l.clone();
                e.process(&mut l, &mut r);
                assert!((l[n] - 0.001).abs() < 1e-8);
                l[n] = 0.;
                assert!(l.iter().all(|x| x.abs() < 1e-8));
            }
        }
    }

    /// A band of `oct` octaves splits into ⌈oct·(1 + 5·density/100)⌉ cells (eq-dynamics-analyzer.md §2.4).
    #[test]
    fn cell_count_follows_density() {
        let mut b = Band {
            dynamic: true,
            spectral: true,
            range: -6.,
            f: Filter {
                hz: 1000.,
                q: 1.,
                ..Filter::default()
            },
            ..Band::default()
        };
        // A Q of 1 spans 2·2·asinh(1/2)/ln 2 = 2.777 octaves.
        for (density, cells) in [(0., 3), (50., 10), (100., 17)] {
            b.density = density;
            assert_eq!(Cell::build(&b, 48000.).len(), cells, "{density}");
        }
    }
}
