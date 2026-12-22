use super::{
    Band, Filter, Place, Shape,
    filter::Sections,
    runtime::{CHUNK, Frame, State},
};

impl Band {
    /// Time constant in milliseconds for the stored attack position.
    pub fn attack_ms(&self) -> f64 {
        0.5 * 200f64.powf(self.attack / 100.)
    }
    /// Time constant in milliseconds for the stored release position.
    pub fn release_ms(&self) -> f64 {
        10. * 100f64.powf(self.release / 100.)
    }
}

pub(super) fn pick(place: Place, [l, r]: Frame) -> f64 {
    match place {
        Place::Left => l,
        Place::Right => r,
        Place::Side => (l - r) * 0.5,
        _ => (l + r) * 0.5,
    }
}

#[derive(Clone, Copy)]
pub(super) struct Times {
    attack: f64,
    release: f64,
}
impl Times {
    pub fn new(b: &Band, sr: f64, step: usize) -> Self {
        let coeff = |ms: f64| (-(step as f64) * 1000. / (sr * ms)).exp();
        Self {
            attack: coeff(b.attack_ms()),
            release: coeff(b.release_ms()),
        }
    }
    pub fn follow(self, env: &mut f64, p: f64) {
        let c = if *env < p { self.attack } else { self.release };
        *env = p + (*env - p) * c;
    }
}

pub(super) fn threshold(avg: &mut f64, b: &Band, level: f64, k: f64, offset: f64) -> f64 {
    *avg += (level.max(-90.) - *avg) * k.min(1.);
    if b.auto { *avg + offset } else { b.threshold }
}

pub(super) fn gain(range: f64, level: f64, thr: f64) -> f64 {
    range.signum() * range.abs().min(0.5 * (level - thr).max(0.))
}

pub(super) struct Envelope {
    power: f64,
    avg: f64,
}
impl Default for Envelope {
    fn default() -> Self {
        Self { power: 0., avg: -90. }
    }
}
impl Envelope {
    pub fn feed(&mut self, t: Times, y: f64) {
        t.follow(&mut self.power, 2. * y * y);
    }
    pub fn read(&mut self, b: &Band, sr: f64, weight: f64) -> f64 {
        let level = 10. * self.power.max(1e-20).log10();
        let thr = threshold(
            &mut self.avg,
            b,
            level,
            0.5 * CHUNK as f64 / sr,
            if b.spectral { 9. } else { 3. },
        );
        gain(b.range * weight, level, thr)
    }
}

/// Listen and level detection use the same 12 dB/octave filter.
pub(super) struct Control {
    pub key: Sections,
    pub times: Times,
}

impl Control {
    pub fn new(b: &Band, sr: f64) -> Self {
        use Shape::*;
        let design = |shape, hz, q| {
            Filter {
                shape,
                hz,
                q,
                ..Filter::default()
            }
            .design(sr)
        };
        let hz = b.f.hz;
        let key = if b.sc_free {
            let mut k = design(LowCut, b.sc_lo, 1.);
            k.extend(design(HighCut, b.sc_hi, 1.));
            k
        } else {
            match b.f.shape {
                LowCut | HighShelf => design(LowCut, hz, 1.),
                LowShelf | HighCut => design(HighCut, hz, 1.),
                TiltShelf | FlatTilt => Sections::new(),
                _ => design(BandPass, hz, b.f.q),
            }
        };
        Self {
            key,
            times: Times::new(b, sr, 1),
        }
    }
}

#[derive(Default)]
pub(super) struct Key([State; 2]);

impl Key {
    pub fn run(&mut self, c: &Control, mut x: f64) -> f64 {
        for (s, &coef) in self.0.iter_mut().zip(&c.key) {
            x = s.run(coef, x);
        }
        x
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::eq::{Engine, Prepared, Settings};

    #[test]
    fn detector_timing_and_knee() {
        let b = Band {
            attack: 0.,
            release: 0.,
            ..Band::default()
        };
        let t = Times::new(&b, 48000., 1);
        let mut p = 0.;
        for _ in 0..24 {
            t.follow(&mut p, 1.);
        }
        assert!((p - 1. + (-1f64).exp()).abs() < 1e-10);
        let peak = p;
        for _ in 0..480 {
            t.follow(&mut p, 0.);
        }
        assert!((p - peak * (-1f64).exp()).abs() < 1e-10);
        assert_eq!(gain(-6., -24., -30.), -3.);
        assert_eq!(gain(6., 0., -30.), 6.);
        assert_eq!(gain(-6., -40., -30.), 0.);
    }

    #[test]
    fn sidechain_drives_reduction() {
        let b = Band {
            dynamic: true,
            external: true,
            auto: false,
            range: -8.,
            ..Band::default()
        };
        let mut e = Engine::new(Prepared::new(
            Settings {
                bands: vec![b],
                ..Settings::default()
            },
            48000.,
        ));
        let mut l = [0.001; 4096];
        let mut r = l;
        e.process(&mut l, &mut r);
        assert_eq!(e.live_gain(0), 0.);
        let sine: Vec<_> = (0..4096)
            .map(|i| (i as f32 * std::f32::consts::TAU / 48.).sin())
            .collect();
        e.process_with_sidechain(&mut l, &mut r, Some((&sine, &sine)));
        assert_eq!(e.live_gain(0), -8.);
    }

    /// Auto threshold sits 3 dB over the running average, 9 dB for spectral bands
    /// (eq-dynamics-analyzer.md §2.3).
    #[test]
    fn auto_threshold_offsets() {
        let sr = 48000.;
        let k = 0.5 * CHUNK as f64 / sr;
        for (spectral, offset) in [(false, 3.), (true, 9.)] {
            let b = Band {
                dynamic: true,
                auto: true,
                spectral,
                range: -30.,
                ..Band::default()
            };
            // A steady −20 dB level whose average still lags 20 dB behind.
            let mut env = Envelope { power: 0.01, avg: -40. };
            let expected = -0.5 * (20. * (1. - k) - offset);
            assert!((env.read(&b, sr, 1.) - expected).abs() < 1e-9, "{spectral}");
            assert!((env.avg - (-40. + 20. * k)).abs() < 1e-12);
        }
    }
}
