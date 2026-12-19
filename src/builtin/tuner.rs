//! Strobe Tuner. Capture is independent of UI pitch detection and drawing.
use crate::device::Processor;
use crate::dsp::tuner::{MonoRing, Snapshot, TunerTracker};
use parking_lot::Mutex;
use std::any::Any;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// A transparent audio tap with UI-side pitch analysis.
pub struct StrobeTuner {
    ring: MonoRing,
    sr: AtomicU64,
    tracker: Mutex<TunerTracker>,
}

impl Default for StrobeTuner {
    fn default() -> Self {
        Self::new()
    }
}

impl StrobeTuner {
    /// Create a tuner with an empty capture ring.
    pub fn new() -> Self {
        Self {
            ring: MonoRing::new(),
            sr: AtomicU64::new(48000f64.to_bits()),
            tracker: Mutex::default(),
        }
    }

    /// Update the pitch reading and strobe phase once per visible frame.
    pub fn update_ui(&self, now: Instant) -> Snapshot {
        let sr = f64::from_bits(self.sr.load(Ordering::Relaxed));
        self.tracker.lock().update(&self.ring, sr, now)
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
    fn state(&self) -> Vec<u8> {
        Vec::new()
    }
    fn set_state(&self, _: &[u8]) {}
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(tuner.state().is_empty());
    }
}
