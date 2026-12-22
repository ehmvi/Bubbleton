//! RL-EQ device. Read a settings snapshot, edit it and call `set_settings`
//! once per changed UI frame. All filter builds and reclamation happen there.
use crate::{
    device::Processor,
    dsp::eq::{Engine, Measurements, Prepared, Settings},
};
use parking_lot::Mutex;
use std::{
    any::Any,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

struct Control {
    settings: Settings,
    sr: f64,
    // After pickup the slot holds retired buffers until the next non-RT edit.
    slot: Option<Prepared>,
}

/// Parametric equalizer with an independent control-thread editor.
pub struct Eq {
    control: Mutex<Control>,
    changed: AtomicBool,
    latency: AtomicUsize,
    engine: Mutex<Engine>,
    meters: Measurements,
}

impl Default for Eq {
    fn default() -> Self {
        Self::new()
    }
}

impl Eq {
    /// Flat stereo EQ at 48 kHz until the host prepares it.
    pub fn new() -> Self {
        let sr = 48000.;
        Self {
            control: Mutex::new(Control {
                sr,
                settings: Settings::default(),
                slot: None,
            }),
            changed: AtomicBool::new(false),
            latency: AtomicUsize::new(0),
            engine: Mutex::new(Engine::new(Prepared::new(Settings::default(), sr))),
            meters: Measurements::default(),
        }
    }

    /// The latest committed edit, including any change awaiting audio pickup.
    pub fn settings(&self) -> Settings {
        self.control.lock().settings.clone()
    }

    /// Sample rate for the graph, latency display and analyser.
    pub fn sample_rate(&self) -> f64 {
        self.control.lock().sr
    }

    /// Prepare a change off the audio thread. Returns whether the state changed.
    pub fn set_settings(&self, mut settings: Settings) -> bool {
        settings.sanitize();
        let mut c = self.control.lock();
        if settings == c.settings {
            return false;
        }
        let plan = Prepared::new(settings.clone(), c.sr);
        self.latency.store(plan.latency_samples(), Ordering::Release);
        c.slot = Some(plan);
        c.settings = settings;
        self.changed.store(true, Ordering::Release);
        true
    }

    /// Read live gains and output peak or pass directly to the UI analyser.
    pub fn measurements(&self) -> &Measurements {
        &self.meters
    }
}

impl Processor for Eq {
    fn prepare(&self, sr: f64, _: usize) {
        let mut c = self.control.lock();
        c.sr = if sr.is_finite() { sr.clamp(1000., 1e6) } else { 48000. };
        let plan = Prepared::new(c.settings.clone(), c.sr);
        self.latency.store(plan.latency_samples(), Ordering::Release);
        c.slot = None;
        self.changed.store(false, Ordering::Release);
        *self.engine.lock() = Engine::new(plan);
        self.meters.clear();
    }

    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        self.process_with_sidechain(l, r, None);
    }

    fn process_with_sidechain(&self, l: &mut [f32], r: &mut [f32], sc: Option<(&[f32], &[f32])>) {
        // Only prepare (stream stopped) ever takes this other than the audio thread.
        let Some(mut e) = self.engine.try_lock() else { return };
        if self.changed.load(Ordering::Acquire)
            && let Some(mut c) = self.control.try_lock()
            && let Some(next) = &mut c.slot
            && e.ready_for(next)
        {
            e.install(next);
            self.changed.store(false, Ordering::Release);
        }
        e.process_with_sidechain(l, r, sc);
        self.meters.publish(&e, l, r);
    }

    fn is_busy(&self) -> bool {
        self.changed.load(Ordering::Acquire)
    }

    fn has_sidechain(&self) -> bool {
        true
    }
    fn latency_samples(&self) -> usize {
        self.latency.load(Ordering::Acquire)
    }
    fn state(&self) -> Vec<u8> {
        serde_json::to_vec(&self.control.lock().settings).unwrap_or_default()
    }
    fn set_state(&self, bytes: &[u8]) {
        if let Ok(mut settings) = serde_json::from_slice::<Settings>(bytes) {
            // Listen is momentary. A state saved while it was held must not
            // load as a band soloed for good.
            for band in &mut settings.bands {
                band.solo = false;
            }
            self.set_settings(settings);
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::eq::{Band, Mode};

    #[test]
    fn state_is_json_and_bad_input_keeps_the_last_edit() {
        let eq = Eq::new();
        eq.set_state(br#"{"bands":[{"f":{"shape":"LowCut","slope":null}}],"mode":"NaturalPhase"}"#);
        let saved = eq.state();
        assert!(saved.starts_with(br#"{"bands":["#));
        assert_eq!(eq.settings().mode, Mode::NaturalPhase);
        assert_eq!(eq.settings().bands[0].f.slope, f64::INFINITY);
        eq.set_state(b"not JSON");
        assert_eq!(eq.state(), saved);
        let copy = Eq::new();
        copy.set_state(&saved);
        assert_eq!(copy.settings(), eq.settings());
    }

    #[test]
    fn saved_listen_is_not_restored() {
        let eq = Eq::new();
        eq.set_state(br#"{"bands":[{"solo":true},{"solo":true,"f":{"hz":200.0}}]}"#);
        assert!(eq.settings().bands.iter().all(|b| !b.solo));
        assert_eq!(eq.settings().bands[1].f.hz, 200.);
        // A held Listen still reaches the engine through an edit.
        let mut held = eq.settings();
        held.bands[0].solo = true;
        assert!(eq.set_settings(held));
        assert!(eq.settings().bands[0].solo);
    }

    #[test]
    fn sample_rate_change_and_nonblocking_pickup() {
        let eq = Eq::new();
        let band = Band {
            spectral: true,
            dynamic: true,
            range: -6.,
            ..Band::default()
        };
        let settings = Settings {
            bands: vec![band],
            spectral_hq: true,
            mode: Mode::LinearPhase,
            bypass: true,
            ..Settings::default()
        };
        eq.set_settings(settings.clone());
        assert_eq!(eq.latency_samples(), 4096 + 1024);
        let lock = eq.control.lock();
        let mut l = [1.; 16];
        eq.process(&mut l, &mut [0.; 16]);
        assert_eq!(l, [1.; 16]);
        drop(lock);
        eq.process(&mut l, &mut [0.; 16]);
        assert_eq!(l, [0.; 16]);
        eq.prepare(96000., 128);
        assert_eq!(eq.sample_rate(), 96000.);
        assert_eq!(eq.settings(), settings);
        assert_eq!(eq.latency_samples(), 4096 + 2048);
        assert_eq!(eq.measurements().take_peak_db(), -120.);
    }

    #[test]
    fn detector_and_spectral_processing_ignore_host_block_size() {
        for hq in [false, true] {
            let eq = Eq::new();
            let b = Band {
                dynamic: true,
                auto: false,
                range: -9.,
                ..Band::default()
            };
            eq.set_settings(Settings {
                bands: vec![b, Band { spectral: true, ..b }],
                spectral_hq: hq,
                ..Settings::default()
            });
            let render = |n| {
                eq.prepare(48000., n);
                let mut data: Vec<_> = (0..8192).map(|i| (i as f32 * 0.13).sin()).collect();
                for chunk in data.chunks_mut(n) {
                    eq.process(chunk, &mut chunk.to_vec());
                }
                assert!(eq.measurements().live_gains()[0] < -1.);
                data
            };
            assert_eq!(render(64), render(127));
        }
    }
}
