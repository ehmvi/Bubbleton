//! Limiter and Utility as devices: parameter tables and the glue to `dsp::limiter` and
//! `dsp::utility`. Spec: `fx-dynamics-rack` sections 2.1 to 2.4.
use crate::builtin::{params_state, set_params_state};
use crate::device::{Param, Processor};
use crate::dsp::{limiter, utility};
use parking_lot::Mutex;
use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct Limiter {
    /// Gain, Ceiling, Release.
    params: [Param; 3],
    dsp: Mutex<limiter::Limiter>,
    latency: AtomicUsize,
}

pub struct Utility {
    /// Gain, Width, Balance, Mono, Phase L, Phase R, Mute.
    params: [Param; 7],
    dsp: Mutex<utility::Utility>,
}

impl Default for Limiter {
    fn default() -> Limiter {
        Limiter::new()
    }
}

impl Default for Utility {
    fn default() -> Utility {
        Utility::new()
    }
}

impl Limiter {
    pub fn new() -> Limiter {
        Limiter {
            params: [
                Param::new("Gain", "dB", 0.0, 24.0, 0.0),
                Param::new("Ceiling", "dB", -24.0, 0.0, -0.3),
                Param::new("Release", "ms", 1.0, 1000.0, 100.0),
            ],
            dsp: Mutex::new(limiter::Limiter::new()),
            latency: AtomicUsize::new(0),
        }
    }

    /// Delay the limiter adds, in samples (its look-ahead).
    pub fn latency(&self) -> usize {
        self.latency.load(Ordering::Relaxed)
    }
}

impl Utility {
    pub fn new() -> Utility {
        Utility {
            params: [
                Param::new("Gain", "dB", -35.0, 35.0, 0.0),
                Param::new("Width", "%", 0.0, 200.0, 100.0),
                Param::new("Balance", "bal", -1.0, 1.0, 0.0),
                Param::new("Mono", "on", 0.0, 1.0, 0.0),
                Param::new("Phase L", "on", 0.0, 1.0, 0.0),
                Param::new("Phase R", "on", 0.0, 1.0, 0.0),
                Param::new("Mute", "on", 0.0, 1.0, 0.0),
            ],
            dsp: Mutex::new(utility::Utility::new()),
        }
    }
}

impl Processor for Limiter {
    fn prepare(&self, sr: f64, _max_block: usize) {
        let mut dsp = self.dsp.lock();
        dsp.prepare(sr);
        self.latency.store(dsp.latency(), Ordering::Relaxed);
    }
    fn latency_samples(&self) -> usize {
        self.latency()
    }
    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        let [gain, ceiling, release] = &self.params;
        let (gain, ceiling, release) = (gain.get(), ceiling.get(), release.get());
        if let Some(mut dsp) = self.dsp.try_lock() {
            dsp.process(l, r, gain, ceiling, release);
        }
    }
    fn params(&self) -> &[Param] {
        &self.params
    }
    fn state(&self) -> Vec<u8> {
        params_state(&self.params)
    }
    fn set_state(&self, bytes: &[u8]) {
        set_params_state(&self.params, bytes);
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Processor for Utility {
    /// The smoothing state is kept across sample-rate and block-size changes, as in the original.
    fn prepare(&self, _sr: f64, _max_block: usize) {}
    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        let v = |i: usize| self.params[i].get();
        // `>= 0.5` reads a NaN toggle as off.
        let settings = utility::Settings {
            gain_db: v(0),
            width: v(1),
            balance: v(2),
            mono: v(3) >= 0.5,
            phase_l: v(4) >= 0.5,
            phase_r: v(5) >= 0.5,
            mute: v(6) >= 0.5,
        };
        self.dsp.lock().process(l, r, &settings);
    }
    fn params(&self) -> &[Param] {
        &self.params
    }
    fn state(&self) -> Vec<u8> {
        params_state(&self.params)
    }
    fn set_state(&self, bytes: &[u8]) {
        set_params_state(&self.params, bytes);
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin::value_text;
    use crate::model::{hex_decode, hex_encode};

    #[test]
    fn parameter_tables() {
        let lim = Limiter::new();
        let names: Vec<_> = lim
            .params()
            .iter()
            .map(|p| (p.name, p.unit, p.min, p.max, p.default))
            .collect();
        assert_eq!(
            names,
            [
                ("Gain", "dB", 0.0, 24.0, 0.0),
                ("Ceiling", "dB", -24.0, 0.0, -0.3),
                ("Release", "ms", 1.0, 1000.0, 100.0)
            ]
        );
        let texts: Vec<_> = lim.params().iter().map(|p| value_text(p.unit, p.get())).collect();
        assert_eq!(texts, ["0.0 dB", "-0.3 dB", "100 ms"]);
        let ut = Utility::new();
        let names: Vec<_> = ut
            .params()
            .iter()
            .map(|p| (p.name, p.unit, p.min, p.max, p.default))
            .collect();
        assert_eq!(
            names,
            [
                ("Gain", "dB", -35.0, 35.0, 0.0),
                ("Width", "%", 0.0, 200.0, 100.0),
                ("Balance", "bal", -1.0, 1.0, 0.0),
                ("Mono", "on", 0.0, 1.0, 0.0),
                ("Phase L", "on", 0.0, 1.0, 0.0),
                ("Phase R", "on", 0.0, 1.0, 0.0),
                ("Mute", "on", 0.0, 1.0, 0.0),
            ]
        );
        assert!(ut.params().iter().all(|p| p.get() == p.default));
    }

    #[test]
    fn default_states() {
        assert_eq!(hex_encode(&Limiter::new().state()), "000000009a9999be0000c842");
        assert_eq!(
            hex_encode(&Utility::new().state()),
            "000000000000c8420000000000000000000000000000000000000000"
        );
    }

    #[test]
    fn state_round_trip() {
        let a = Limiter::new();
        a.params()[0].set(6.5);
        a.params()[1].set(-3.0);
        a.params()[2].set(250.0);
        let b = Limiter::new();
        b.set_state(&hex_decode(&hex_encode(&a.state())));
        assert_eq!(b.state(), a.state());
        assert_eq!(b.params()[2].get(), 250.0);

        let a = Utility::new();
        for (i, v) in [-12.0, 150.0, -0.25, 1.0, 0.0, 1.0, 1.0].into_iter().enumerate() {
            a.params()[i].set(v);
        }
        let b = Utility::new();
        b.set_state(&a.state());
        assert_eq!(b.state(), a.state());
        assert_eq!(b.params()[1].get(), 150.0);
    }

    #[test]
    fn short_state_keeps_all_values() {
        let u = Utility::new();
        u.params()[5].set(1.0);
        // Gain and Width only, plus two stray bytes that do not make a float.
        let mut bytes = Vec::new();
        bytes.extend((-6.0f32).to_le_bytes());
        bytes.extend(50.0f32.to_le_bytes());
        bytes.extend([1, 2]);
        u.set_state(&bytes);
        let v: Vec<f32> = u.params().iter().map(|p| p.get()).collect();
        assert_eq!(v, [0.0, 100.0, 0.0, 0.0, 0.0, 1.0, 0.0]);

        let l = Limiter::new();
        l.set_state(&[]);
        assert_eq!(hex_encode(&l.state()), "000000009a9999be0000c842");
    }

    #[test]
    fn devices_process() {
        let lim = Limiter::new();
        lim.prepare(48000.0, 256);
        assert_eq!(lim.latency(), 72);
        lim.params()[0].set(24.0);
        let (mut l, mut r) = (vec![0.5f32; 256], vec![-0.5f32; 256]);
        lim.process(&mut l, &mut r);
        let c = 10f32.powf(-0.3 / 20.0);
        assert!(l.iter().chain(&r).all(|v| v.abs() <= c));
        assert!(l[..72].iter().all(|&v| v == 0.0));

        let ut = Utility::new();
        ut.prepare(48000.0, 256);
        ut.params()[4].set(1.0);
        let (mut l, mut r) = (vec![0.25f32; 8], vec![0.5f32; 8]);
        ut.process(&mut l, &mut r);
        assert_eq!((l[0], r[0]), (-0.25, 0.5));
    }
}
