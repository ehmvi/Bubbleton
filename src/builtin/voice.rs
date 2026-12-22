//! Voice Cleaner. Only the UI analyses captures and builds or retires engines.
use crate::device::{Param, Processor};
use crate::dsp::gate::{LearnCapture, LearnProgress, MAX_TONES, Tone};
use crate::dsp::voice::{self, Cleaner, MAX_BANDS, Profile};
use crate::util::AtomicF32;
use parking_lot::Mutex;
use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Index of the control that also changes the engine's sidechain compensation.
pub(crate) const LOOKAHEAD: usize = 6;

/// Linked stereo room noise reduction and downward expansion.
pub struct VoiceCleaner {
    params: [Param; 7],
    sr: AtomicU64,
    dsp: Mutex<Cleaner>,
    profile: Mutex<Profile>,
    pending: Mutex<Option<Cleaner>>,
    ready: AtomicBool,
    capture: Mutex<Option<LearnCapture>>,
    progress: LearnProgress,
    learning: AtomicBool,
    removing: AtomicF32,
}

impl Default for VoiceCleaner {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceCleaner {
    /// Start in automatic noise tracking mode.
    pub fn new() -> Self {
        Self {
            params: [
                Param::new("Reduction", "dB", 0., 40., 20.),
                Param::new("Sensitivity", "dB", 0., 12., 3.),
                Param::new("Threshold", "dB", -80., 0., -50.),
                Param::new("Range", "dB", 0., 40., 12.),
                Param::new("Attack", "ms", 0.5, 50., 2.),
                Param::new("Release", "ms", 20., 1000., 150.),
                Param::new("Lookahead", "ms", 0., 20., 8.),
            ],
            sr: AtomicU64::new(48000f64.to_bits()),
            dsp: Mutex::new(Cleaner::new(48000., &Profile::default())),
            profile: Mutex::default(),
            pending: Mutex::default(),
            ready: AtomicBool::new(false),
            capture: Mutex::default(),
            progress: LearnProgress::default(),
            learning: AtomicBool::new(false),
            removing: AtomicF32::default(),
        }
    }

    fn sample_rate(&self) -> f64 {
        f64::from_bits(self.sr.load(Ordering::Relaxed))
    }

    fn set_profile(&self, profile: Profile) {
        let engine = Cleaner::new(self.sample_rate(), &profile);
        *self.profile.lock() = profile;
        let mut pending = self.pending.lock();
        *pending = Some(engine);
        self.ready.store(true, Ordering::Release);
    }

    /// Arm one three-second capture. Repeated clicks leave it running.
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

    /// UI thread. Return true once when a new profile is installed.
    pub fn poll_learn(&self) -> bool {
        // The capture's lock is taken only once the audio thread has finished with it.
        if !self.learning.load(Ordering::Acquire) || !self.progress.is_complete() {
            return false;
        }
        let mut slot = self.capture.lock();
        if !slot.as_ref().is_some_and(LearnCapture::is_complete) {
            return false;
        }
        self.learning.store(false, Ordering::Release);
        let Some(capture) = slot.take() else { return false };
        drop(slot);
        self.set_profile(voice::learn(capture.mono, self.sample_rate()));
        true
    }

    /// Seconds remaining while listening.
    pub fn learn_remaining_secs(&self) -> Option<f64> {
        self.learning
            .load(Ordering::Acquire)
            .then(|| self.progress.remaining_secs(self.sample_rate()))
    }

    /// Frequencies in the saved profile, including an empty list for broadband noise.
    pub fn profile_tones(&self) -> Option<Vec<f32>> {
        let p = self.profile.lock();
        (!p.bands.is_empty()).then(|| p.tones.iter().map(|t| t.freq_hz).collect())
    }

    /// Bands in the saved profile, 0 when no room is learned.
    pub fn profile_bands(&self) -> usize {
        self.profile.lock().bands.len()
    }

    /// Resume minimum-statistics tracking.
    pub fn forget_noise(&self) {
        self.set_profile(Profile::default());
    }

    /// Last completed detector step's reduction in dB (nonpositive).
    pub fn removing(&self) -> f32 {
        self.removing.get()
    }
}

impl Processor for VoiceCleaner {
    /// A strip that is learning its room must not park: the capture needs every block.
    fn is_busy(&self) -> bool {
        self.learning.load(Ordering::Acquire)
    }

    fn prepare(&self, sr: f64, _: usize) {
        let sr = if sr.is_finite() && (1.0..=1_000_000.).contains(&sr) {
            sr
        } else {
            48000.
        };
        self.learning.store(false, Ordering::Release);
        *self.capture.lock() = None;
        self.ready.store(false, Ordering::Release);
        *self.pending.lock() = None;
        self.sr.store(sr.to_bits(), Ordering::Relaxed);
        *self.dsp.lock() = Cleaner::new(sr, &self.profile.lock());
        self.removing.set(0.);
    }

    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        let Some(mut dsp) = self.dsp.try_lock() else { return };
        if self.ready.load(Ordering::Acquire)
            && let Some(mut pending) = self.pending.try_lock()
            && let Some(next) = pending.as_mut()
        {
            // The UI disposes of the previous engine on the next profile change.
            std::mem::swap(&mut *dsp, next);
            self.ready.store(false, Ordering::Release);
        }
        if self.learning.load(Ordering::Acquire)
            && let Some(mut slot) = self.capture.try_lock()
            && let Some(capture) = slot.as_mut()
        {
            capture.push_block(l, r, None);
            self.progress.update(capture);
        }
        self.removing
            .set(dsp.process(l, r, self.params.each_ref().map(Param::get)));
    }

    fn latency_samples(&self) -> usize {
        voice::latency(self.sample_rate(), self.params[LOOKAHEAD].get())
    }

    fn params(&self) -> &[Param] {
        &self.params
    }

    fn state(&self) -> Vec<u8> {
        let mut bytes = super::params_state(&self.params);
        let profile = self.profile.lock();
        if !profile.bands.is_empty() {
            bytes.extend((profile.bands.len() as f32).to_le_bytes());
            for power in &profile.bands {
                bytes.extend(power.to_le_bytes());
            }
            for tone in &profile.tones {
                bytes.extend(tone.freq_hz.to_le_bytes());
                bytes.extend(tone.amp.to_le_bytes());
            }
        }
        bytes
    }

    fn set_state(&self, bytes: &[u8]) {
        let mut words = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(f32::from_le_bytes)
            .collect::<Vec<_>>();
        let mut len = bytes.len();
        // Insert in chronological order so a two-control state goes through all three upgrades.
        if len == 8 || (len >= 12 && words[2] > 0.5) {
            words.splice(2..2, [-50., 0.]);
            len += 8;
        }
        if len == 16 || (len >= 25 && words[4] == 30. && words[5] < 20.) {
            words.splice(4..4, [2., 150.]);
            len += 8;
        }
        if len == 24 || (len >= 28 && words[6] == 30.) {
            words.insert(6, self.params[LOOKAHEAD].default);
        }
        let Some((params, rest)) = words.split_first_chunk::<7>() else {
            return;
        };
        for (p, &v) in self.params.iter().zip(params) {
            p.set(v);
        }
        self.set_profile(decode_profile(rest).unwrap_or_default());
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn decode_profile(words: &[f32]) -> Option<Profile> {
    let (&count, rest) = words.split_first()?;
    let n = count as usize;
    if !(1..=MAX_BANDS).contains(&n) || count != n as f32 {
        return None;
    }
    let (bands, rest) = rest.split_at_checked(n)?;
    let valid = |v: f32| v > 0. && v < 1000.;
    if !bands.iter().copied().all(valid) {
        return None;
    }
    let tones = rest
        .as_chunks::<2>()
        .0
        .iter()
        .filter(|[hz, amp]| (20.0..100_000.).contains(hz) && valid(*amp))
        .take(MAX_TONES)
        .map(|&[freq_hz, amp]| Tone { freq_hz, amp })
        .collect();
    Some(Profile {
        bands: bands.to_vec(),
        tones,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        builtin,
        device::DevKind,
        model::{BUILTIN_VOICE, PluginDesc, hex_encode},
    };

    fn bytes(words: &[f32]) -> Vec<u8> {
        words.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn registration_parameters_and_default_state() {
        let (kind, dev) = builtin::create("builtin:voice").unwrap();
        assert_eq!(kind, DevKind::Voice);
        assert!(builtin::LIST.contains(&(BUILTIN_VOICE, "Voice Cleaner")));
        assert!(!dev.has_sidechain());
        assert_eq!(dev.params().len(), 7);
        let expected = [
            ("Reduction", "dB", 0., 40., 20., "20.0 dB"),
            ("Sensitivity", "dB", 0., 12., 3., "3.0 dB"),
            ("Threshold", "dB", -80., 0., -50., "-50.0 dB"),
            ("Range", "dB", 0., 40., 12., "12.0 dB"),
            ("Attack", "ms", 0.5, 50., 2., "2 ms"),
            ("Release", "ms", 20., 1000., 150., "150 ms"),
            ("Lookahead", "ms", 0., 20., 8., "8 ms"),
        ];
        assert_eq!(dev.state(), bytes(&[20., 3., -50., 12., 2., 150., 8.]));
        for (p, (name, unit, min, max, default, text)) in dev.params().iter().zip(expected) {
            assert_eq!(
                (p.name, p.unit, p.min, p.max, p.default, p.get()),
                (name, unit, min, max, default, default)
            );
            assert_eq!(builtin::value_text(p.unit, p.get()), text);
            p.set(min - 1.);
            assert_eq!(p.get(), min);
            p.set(max + 1.);
            assert_eq!(p.get(), max);
        }
    }

    #[test]
    fn state_round_trip_and_migrations_with_and_without_profile() {
        let mut desc = PluginDesc::builtin(BUILTIN_VOICE, "Voice Cleaner");
        let current = bytes(&[20., 3., -50., 12., 2., 150., 8., 2., 1e-6, 2e-6, 50., 0.001]);
        desc.state = hex_encode(&current);
        let dev = crate::device::load(&desc, 48000., 256).unwrap();
        assert_eq!(dev.imp.state(), current);
        let profile = [vec![30.], vec![1e-6; 30], vec![50., 0.001]].concat();
        for n in [2, 4, 6, 7] {
            for learned in [false, true] {
                let mut expected = [17., 6., -42., 18., 4., 100., 12.];
                let mut old = expected[..n].to_vec();
                if n == 2 {
                    expected[2..4].copy_from_slice(&[-50., 0.]);
                }
                if n <= 4 {
                    expected[4..6].copy_from_slice(&[2., 150.]);
                }
                if n <= 6 {
                    expected[6] = 8.;
                }
                let mut migrated = expected.to_vec();
                if learned {
                    old.extend(&profile);
                    migrated.extend(&profile);
                }
                dev.imp.set_state(&bytes(&old));
                assert_eq!(dev.imp.state(), bytes(&migrated));
            }
        }
    }

    #[test]
    fn invalid_bands_drop_profile_and_bad_tones_are_skipped() {
        for rest in [
            &[0.][..],
            &[31.],
            &[1.5, 0.1],
            &[2., 0.1],
            &[1., 0.],
            &[1., 1000.],
            &[1., f32::NAN],
        ] {
            assert!(decode_profile(rest).is_none());
        }
        let mut data = vec![1., 0.01, 19., 1., 100000., 1., 50., f32::NAN, 50., 0., 50., 1000.];
        for i in 0..70 {
            data.extend([20. + i as f32, 0.1]);
        }
        let profile = decode_profile(&data).unwrap();
        assert_eq!(profile.tones.len(), 64);
        assert_eq!(profile.tones[0].freq_hz, 20.);
        assert_eq!(profile.tones[63].freq_hz, 83.);
        let dev = VoiceCleaner::new();
        dev.set_state(&bytes(&[90., -1., -99., 70., 0., f32::NAN, 22., 1., f32::INFINITY]));
        assert_eq!(dev.state(), bytes(&[40., 0., -80., 40., 0.5, 150., 20.]));
    }

    #[test]
    fn latency_matches_impulse_and_changes_at_next_callback() {
        let dev = VoiceCleaner::new();
        dev.params[0].set(0.);
        dev.params[3].set(0.);
        for (sr, ms, d) in [
            (44100., 8., 353),
            (48000., 8., 384),
            (96000., 20., 1920),
            (48000., 0., 0),
            (44100., 0.5, 23),
        ] {
            dev.prepare(sr, 113);
            dev.params[LOOKAHEAD].set(ms);
            assert_eq!(dev.latency_samples(), d);
            let mut l = vec![0.; d + 50];
            l[3] = 0.5;
            let mut r = l.iter().map(|x| -x).collect::<Vec<_>>();
            for (l, r) in l.chunks_mut(113).zip(r.chunks_mut(113)) {
                dev.process(l, r);
            }
            let mut expected = vec![0.; d + 50];
            expected[d + 3] = 0.5;
            assert_eq!(l, expected);
            assert!(l.iter().zip(r).all(|(&x, y)| x == -y));
            dev.params[LOOKAHEAD].set(0.);
            let mut sample = [0.125];
            dev.process(&mut sample, &mut []);
            assert_eq!(dev.latency_samples(), 0);
            assert_eq!(sample, [0.125]);
        }
    }

    #[test]
    fn learn_before_filtering_relearn_forget_and_prepare() {
        let v = VoiceCleaner::new();
        v.prepare(8000., 160);
        v.params[0].set(27.);
        let initial = v.state();
        let tone = std::array::from_fn::<_, 160, _>(|i| 0.02 * (std::f32::consts::TAU * i as f32 / 80.).sin());
        for _ in 0..2 {
            v.start_learn();
            for i in 0..150 {
                if i == 50 {
                    v.start_learn();
                    assert_eq!(v.learn_remaining_secs(), Some(2.));
                    assert!(!v.poll_learn());
                }
                let mut input = tone;
                v.process(&mut input, &mut []);
            }
            assert!(v.poll_learn());
            assert!(!v.poll_learn());
            assert!(v.profile_tones().unwrap().iter().any(|f| (*f - 100.).abs() < 0.1));
            assert_eq!(&v.state()[..28], &initial);
        }
        let saved = v.state();
        v.start_learn();
        v.prepare(8000., 256);
        assert_eq!(v.learn_remaining_secs(), None);
        assert_eq!(saved, v.state());
        v.forget_noise();
        assert_eq!(v.state(), initial);
        assert!(v.profile_tones().is_none());
        let pending = v.pending.lock();
        v.process(&mut [0.; 160], &mut []);
        assert!(v.ready.load(Ordering::Acquire));
        drop(pending);
        v.process(&mut [0.; 160], &mut []);
        assert!(!v.ready.load(Ordering::Acquire));
        assert!(v.pending.lock().is_some());
        assert!(v.removing() < 0.);
    }

    /// A UI frame must never hold the capture while the audio thread records into it.
    #[test]
    fn learning_progress_reads_skip_the_capture_lock() {
        let v = VoiceCleaner::new();
        v.prepare(8000., 160);
        v.start_learn();
        v.process(&mut [0.; 160], &mut [0.; 160]);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            // Stands in for the audio thread in the middle of a captured block.
            let held = v.capture.lock();
            s.spawn(|| tx.send((v.learn_remaining_secs(), v.poll_learn())));
            let read = rx.recv_timeout(std::time::Duration::from_secs(2));
            drop(held);
            let (left, learned) = read.expect("the UI waited for the capture lock");
            assert_eq!(left, Some((3. * 8000. - 160.) / 8000.));
            assert!(!learned);
        });
    }
}
