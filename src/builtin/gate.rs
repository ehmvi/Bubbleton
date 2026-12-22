//! Adaptive Gate. The UI owns analysis, profile updates and disposal of retired banks.
use crate::device::{Param, Processor};
use crate::dsp::gate::{self, GateState, LearnCapture, LearnProgress, NoiseProfile, ToneBank};
use crate::util::AtomicF32;
use parking_lot::Mutex;
use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Linked stereo gate with an optional external detector and learned noise profile.
pub struct AdaptiveGate {
    nr: Param,
    sr: AtomicU64,
    dsp: Mutex<GateState>,
    profile: Mutex<NoiseProfile>,
    pending: Mutex<Option<Box<ToneBank>>>,
    ready: AtomicBool,
    capture: Mutex<Option<LearnCapture>>,
    progress: LearnProgress,
    learning: AtomicBool,
    peak: AtomicF32,
    gain: AtomicF32,
    threshold: AtomicF32,
}

impl Default for AdaptiveGate {
    fn default() -> Self {
        Self::new()
    }
}

impl AdaptiveGate {
    /// Start closed with no learned noise.
    pub fn new() -> Self {
        Self {
            nr: Param::new("Noise Reduction", "%", 0.0, 100.0, gate::NR_DEFAULT),
            sr: AtomicU64::new(48000f64.to_bits()),
            dsp: Mutex::new(GateState::new(48000.0)),
            profile: Mutex::default(),
            pending: Mutex::default(),
            ready: AtomicBool::new(false),
            capture: Mutex::default(),
            progress: LearnProgress::default(),
            learning: AtomicBool::new(false),
            peak: AtomicF32::default(),
            gain: AtomicF32::default(),
            threshold: AtomicF32::default(),
        }
    }

    /// Rate used for capture and filtering.
    pub fn sample_rate(&self) -> f64 {
        f64::from_bits(self.sr.load(Ordering::Relaxed))
    }

    /// Arm one three-second capture. Clicking again while recording has no effect.
    pub fn start_learn(&self) {
        let mut slot = self.capture.lock();
        if slot.is_none() {
            let capture = LearnCapture::new(self.sample_rate());
            if capture.target > 0 {
                self.progress.start(&capture);
                *slot = Some(capture);
                self.learning.store(true, Ordering::Release);
            }
        }
    }

    /// UI thread. Analyse a completed capture once and return the new parameter value.
    pub fn poll_learn(&self) -> Option<f32> {
        // The capture's lock is taken only once the audio thread has finished with it.
        if !self.is_learning() || !self.progress.is_complete() {
            return None;
        }
        let capture = {
            let mut slot = self.capture.lock();
            if !slot.as_ref()?.is_complete() {
                return None;
            }
            self.learning.store(false, Ordering::Release);
            slot.take()?
        };
        let result = gate::analyze_capture(&capture, self.sample_rate());
        self.nr.set(result.auto_nr);
        self.set_profile(result.profile);
        Some(result.auto_nr)
    }

    /// True until the capture is collected or cancelled.
    pub fn is_learning(&self) -> bool {
        self.learning.load(Ordering::Acquire)
    }

    /// Seconds of audio still needed to complete Learn Noise.
    pub fn learn_remaining_secs(&self) -> f64 {
        if self.is_learning() {
            self.progress.remaining_secs(self.sample_rate())
        } else {
            0.0
        }
    }

    fn set_profile(&self, profile: NoiseProfile) {
        *self.profile.lock() = profile;
        self.rebuild_bank_from_profile();
    }

    /// Clear learned tones and return to the absolute gate threshold.
    pub fn forget_noise(&self) {
        self.set_profile(NoiseProfile::default());
    }

    /// Reset adaptation when the detector source changes.
    pub fn rebuild_bank_from_profile(&self) {
        let bank = ToneBank::build(&self.profile.lock(), self.sample_rate() as f32);
        let mut pending = self.pending.lock();
        *pending = bank;
        self.ready.store(true, Ordering::Release);
    }

    /// Whether a floor was learned, and the frequencies of all stored tones in Hz.
    pub fn profile_tones(&self) -> (bool, Vec<f32>) {
        let profile = self.profile.lock();
        (profile.is_learned(), profile.tones.iter().map(|t| t.freq_hz).collect())
    }

    /// Detector peak since the last read, current gain and threshold, all linear.
    pub fn take_meters(&self) -> (f32, f32, f32) {
        (self.peak.swap(0.0), self.gain.get(), self.threshold.get())
    }
}

impl Processor for AdaptiveGate {
    fn is_busy(&self) -> bool {
        self.is_learning()
    }

    fn prepare(&self, sr: f64, _: usize) {
        self.learning.store(false, Ordering::Release);
        *self.capture.lock() = None;
        self.ready.store(false, Ordering::Release);
        *self.pending.lock() = None;
        self.sr.store(sr.to_bits(), Ordering::Relaxed);
        self.dsp.lock().prepare(sr, &self.profile.lock());
        self.peak.set(0.0);
        self.gain.set(0.0);
        self.threshold.set(0.0);
    }

    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        self.process_with_sidechain(l, r, None);
    }

    fn process_with_sidechain(&self, l: &mut [f32], r: &mut [f32], sc: Option<(&[f32], &[f32])>) {
        let Some(mut dsp) = self.dsp.try_lock() else { return };
        if self.ready.load(Ordering::Acquire)
            && let Some(mut pending) = self.pending.try_lock()
        {
            // Leave the retired bank in the slot for the next UI update to drop.
            *pending = dsp.install_bank(pending.take());
            self.ready.store(false, Ordering::Release);
        }
        if self.is_learning()
            && let Some(mut slot) = self.capture.try_lock()
            && let Some(capture) = slot.as_mut()
        {
            capture.push_block(l, r, sc);
            self.progress.update(capture);
        }
        let m = dsp.process(l, r, sc, self.nr.get());
        self.peak.raise(m.peak);
        self.gain.set(m.gain);
        self.threshold.set(m.threshold);
    }

    fn has_sidechain(&self) -> bool {
        true
    }

    fn params(&self) -> &[Param] {
        std::slice::from_ref(&self.nr)
    }

    fn state(&self) -> Vec<u8> {
        gate::encode_state(self.nr.get(), &self.profile.lock())
    }

    fn set_state(&self, bytes: &[u8]) {
        if let Some((nr, profile)) = gate::decode_state(bytes) {
            self.nr.set(nr);
            self.set_profile(profile);
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learn_remove_restore_and_forget_hum() {
        let gate = AdaptiveGate::new();
        let sr = 8000.0;
        gate.prepare(sr, 160);
        gate.start_learn();
        let hum = std::array::from_fn::<_, 160, _>(|i| 0.02 * (std::f32::consts::TAU * i as f32 / 80.0).sin());
        for _ in 0..50 {
            let (mut l, mut r) = (hum, hum);
            gate.process(&mut l, &mut r);
        }
        gate.start_learn();
        assert_eq!(gate.learn_remaining_secs(), 2.0);
        assert!(gate.poll_learn().is_none());
        for _ in 0..100 {
            let (mut l, mut r) = (hum, hum);
            gate.process(&mut l, &mut r);
        }
        let nr = gate.poll_learn().unwrap();
        assert_eq!(gate.params()[0].get(), nr);
        assert!(!gate.is_learning() && gate.poll_learn().is_none());
        let (learned, tones) = gate.profile_tones();
        assert!(learned && tones.iter().any(|f| (f - 100.0).abs() < 0.1));
        let restored = AdaptiveGate::new();
        restored.set_state(&gate.state());
        restored.start_learn();
        restored.prepare(sr, 160);
        assert!(!restored.is_learning());
        assert_eq!(restored.state(), gate.state());
        restored.params()[0].set(0.0);
        let mut l = hum;
        for _ in 0..50 {
            l = hum;
            let mut r = hum;
            restored.process(&mut l, &mut r);
        }
        assert!(l.iter().all(|x| x.abs() < 0.0002));
        restored.forget_noise();
        restored.process(&mut l, &mut [0.; 160]);
        assert_eq!(restored.profile_tones(), (false, vec![]));
        assert_eq!(restored.state(), 0f32.to_le_bytes());
        assert!(restored.pending.lock().is_some(), "old bank retired on UI side");
    }

    #[test]
    fn silent_key_closes_gate_and_main_input_opens_it() {
        let g = AdaptiveGate::new();
        assert!(g.has_sidechain());
        let mut l = [0.25; 512];
        g.process_with_sidechain(&mut l, &mut [0.25; 512], Some((&[0.; 512], &[0.; 512])));
        assert_eq!(l, [0.; 512]);
        assert_eq!(g.take_meters().1, 0.0);
        l.fill(0.25);
        g.process(&mut l, &mut [0.25; 512]);
        assert!(l[511] > 0.249);
        g.process(&mut [0.1; 32], &mut [0.1; 32]);
        let (peak, gain, threshold) = g.take_meters();
        assert_eq!(peak, 0.25);
        assert!(gain > 0.99 && threshold > 0.0);
        assert_eq!(g.take_meters().0, 0.0);
    }

    /// A UI frame must never hold the capture while the audio thread records into it.
    #[test]
    fn learning_progress_reads_skip_the_capture_lock() {
        let gate = AdaptiveGate::new();
        gate.prepare(8000.0, 160);
        gate.start_learn();
        gate.process(&mut [0.0; 160], &mut [0.0; 160]);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            // Stands in for the audio thread in the middle of a captured block.
            let held = gate.capture.lock();
            s.spawn(|| tx.send((gate.learn_remaining_secs(), gate.poll_learn())));
            let read = rx.recv_timeout(std::time::Duration::from_secs(2));
            drop(held);
            let (left, learned) = read.expect("the UI waited for the capture lock");
            assert_eq!(left, (3.0 * 8000.0 - 160.0) / 8000.0);
            assert!(learned.is_none());
        });
    }
}
