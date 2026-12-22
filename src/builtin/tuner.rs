//! Strobe Tuner. Capture is independent of UI pitch detection and drawing.
use crate::device::{Param, Processor};
use crate::dsp::tuner::{A4_DEFAULT, A4_MAX, A4_MIN, MonoRing, Snapshot, TunerTracker};
use parking_lot::Mutex;
use std::any::Any;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Index of the A4 reference, the only parameter.
pub const A4: usize = 0;

/// A transparent audio tap with UI-side pitch analysis.
pub struct StrobeTuner {
    ring: MonoRing,
    sr: AtomicU64,
    tracker: Mutex<TunerTracker>,
    params: [Param; 1],
}

impl Default for StrobeTuner {
    fn default() -> Self {
        Self::new()
    }
}

impl StrobeTuner {
    /// Create a tuner with an empty capture ring and A4 at 440 Hz.
    pub fn new() -> Self {
        Self {
            ring: MonoRing::new(),
            sr: AtomicU64::new(48000f64.to_bits()),
            tracker: Mutex::default(),
            params: [Param::new("A4", "Hz", A4_MIN, A4_MAX, A4_DEFAULT)],
        }
    }

    /// Update the pitch reading and strobe phase once per visible frame.
    pub fn update_ui(&self, now: Instant) -> Snapshot {
        let sr = f64::from_bits(self.sr.load(Ordering::Relaxed));
        self.tracker.lock().update(&self.ring, sr, self.params[A4].get(), now)
    }
}

impl Processor for StrobeTuner {
    fn prepare(&self, sr: f64, _: usize) {
        if self.sr.swap(sr.to_bits(), Ordering::Relaxed) != sr.to_bits() {
            self.ring.clear();
            *self.tracker.lock() = TunerTracker::new();
        }
    }
    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        self.ring.push_stereo(l, r);
    }
    fn params(&self) -> &[Param] {
        &self.params
    }
    fn state(&self) -> Vec<u8> {
        super::params_state(&self.params)
    }
    /// States saved before the A4 control existed are empty and keep 440 Hz.
    fn set_state(&self, bytes: &[u8]) {
        super::set_params_state(&self.params, bytes);
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BUILTIN_TUNER, hex_decode, hex_encode};

    #[test]
    fn bit_identical_pass_through_and_pitch() {
        let tuner = StrobeTuner::new();
        tuner.prepare(24000.0, 2048);
        let now = Instant::now();
        for start in [0, 2048] {
            let mut l = std::array::from_fn::<_, 2048, _>(|i| {
                (std::f32::consts::TAU * 440.0 * (start + i) as f32 / 24000.0).sin()
            });
            let mut r = [-0.0; 2048];
            let before = l.map(f32::to_bits);
            tuner.process(&mut l, &mut r);
            assert_eq!(l.map(f32::to_bits), before);
            assert!(r.iter().all(|x| x.to_bits() == (-0.0f32).to_bits()));
            let reading = tuner.update_ui(now);
            assert_eq!(reading.has_note, start != 0);
            if reading.has_note {
                assert_eq!(reading.note, 69);
                assert!((reading.hz - 440.0).abs() < 0.1);
            }
        }
    }

    #[test]
    fn a4_parameter_and_state() {
        let (_, dev) = crate::builtin::create(BUILTIN_TUNER).unwrap();
        let p = &dev.params()[A4];
        assert_eq!(
            (p.name, p.unit, p.min, p.max, p.default),
            ("A4", "Hz", 380.0, 480.0, 440.0)
        );
        assert_eq!(hex_encode(&dev.state()), "0000dc43");
        p.set(432.5);
        let saved = hex_encode(&dev.state());
        let other = StrobeTuner::new();
        other.set_state(&hex_decode(&saved));
        assert_eq!(other.params[A4].get(), 432.5);
        // A state written before the control existed, or a damaged one, keeps 440 Hz.
        for old in ["", "00", "0000dc"] {
            let t = StrobeTuner::new();
            t.set_state(&hex_decode(old));
            assert_eq!(t.params[A4].get(), 440.0, "{old:?}");
        }
        let t = StrobeTuner::new();
        t.set_state(&1000f32.to_le_bytes());
        assert_eq!(t.params[A4].get(), 480.0);
    }

    #[test]
    fn a4_reference_moves_the_reading() {
        let tuner = StrobeTuner::new();
        tuner.prepare(48000.0, 4096);
        tuner.params[A4].set(432.0);
        let now = Instant::now();
        for start in [0, 4096] {
            let mut l = std::array::from_fn::<_, 4096, _>(|i| {
                (std::f32::consts::TAU * 432.0 * (start + i) as f32 / 48000.0).sin()
            });
            tuner.process(&mut l, &mut [0.0; 4096]);
            let reading = tuner.update_ui(now);
            if start != 0 {
                assert!(reading.has_note && reading.in_tune && reading.note == 69);
                assert!((reading.hz - 432.0).abs() < 0.1);
            }
        }
    }
}
