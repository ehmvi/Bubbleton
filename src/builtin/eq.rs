//! RL-EQ device. Read a settings snapshot, edit it and call `set_settings`
//! once per changed UI frame. The settings and the latency change at once; the
//! filters are built on a builder thread, which also drops retired plans.
use crate::{
    device::Processor,
    dsp::eq::{Band, Engine, Filter, Measurements, Prepared, Settings},
    persist::salvage::mend,
};
use parking_lot::Mutex;
use serde_json::Value;
use std::{
    any::Any,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

struct Control {
    settings: Settings,
    /// A saved state that could not be read. It is saved again as it is until the first edit,
    /// so that a flat EQ does not take its place.
    unread: Option<Vec<u8>>,
    sr: f64,
    // After pickup the slot holds retired buffers until the next build replaces them.
    slot: Option<Prepared>,
    /// Counts edits and rate changes.
    generation: u64,
    /// `generation` at the last rate change: a build started before it is for another rate
    /// and is thrown away. Any later build is kept even when a newer edit waits, so the
    /// sound follows a drag while it lasts instead of only when it ends.
    prepared: u64,
    /// The latest edit not built yet, for the builder thread.
    request: Option<(Settings, f64, u64)>,
    /// A builder thread is running; it takes requests until none is left.
    building: bool,
}

/// What the device shares with its builder thread.
struct Shared {
    control: Mutex<Control>,
    /// The slot holds a plan the audio thread has not picked up yet.
    changed: AtomicBool,
    /// An edit is waiting for its plan.
    pending: AtomicBool,
}

impl Shared {
    /// Builder thread: build the latest request until there is none. Builds run outside the
    /// lock, so neither the audio thread nor the editor ever waits for one.
    fn build_requests(&self) {
        loop {
            let (settings, sr, generation) = {
                let mut c = self.control.lock();
                let Some(job) = c.request.take() else {
                    c.building = false;
                    return;
                };
                job
            };
            let plan = Prepared::new(settings, sr);
            let mut c = self.control.lock();
            if generation > c.prepared {
                let retired = c.slot.replace(plan);
                self.changed.store(true, Ordering::Release);
                if generation == c.generation {
                    self.pending.store(false, Ordering::Release);
                }
                drop(c);
                drop(retired);
            }
        }
    }
}

/// Reads a saved state. In one that does not parse as a whole, an unusable value takes its
/// default and only a band that is not an object is skipped. `None` when nothing can be read.
fn read_settings(bytes: &[u8]) -> Option<Settings> {
    if let Ok(settings) = serde_json::from_slice(bytes) {
        return Some(settings);
    }
    let mut v: Value = serde_json::from_slice(bytes).ok()?;
    if !v.is_object() {
        return None;
    }
    if let Some(bands) = v.get_mut("bands").and_then(Value::as_array_mut) {
        bands.retain(Value::is_object);
        for band in bands {
            if let Some(filter) = band.get_mut("f") {
                mend(filter, &Filter::default());
            }
            mend(band, &Band::default());
        }
    }
    mend(&mut v, &Settings::default());
    serde_json::from_value(v).ok()
}

/// Parametric equalizer with an independent control-thread editor.
pub struct Eq {
    shared: Arc<Shared>,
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
            shared: Arc::new(Shared {
                control: Mutex::new(Control {
                    sr,
                    settings: Settings::default(),
                    unread: None,
                    slot: None,
                    generation: 0,
                    prepared: 0,
                    request: None,
                    building: false,
                }),
                changed: AtomicBool::new(false),
                pending: AtomicBool::new(false),
            }),
            latency: AtomicUsize::new(0),
            engine: Mutex::new(Engine::new(Prepared::new(Settings::default(), sr))),
            meters: Measurements::default(),
        }
    }

    /// The latest committed edit, including any change awaiting its build or audio pickup.
    pub fn settings(&self) -> Settings {
        self.shared.control.lock().settings.clone()
    }

    /// Sample rate for the graph, latency display and analyser.
    pub fn sample_rate(&self) -> f64 {
        self.shared.control.lock().sr
    }

    /// Commit an edit. Returns whether the state changed. The plan is built on the builder
    /// thread: a Linear Phase build of many bands takes tens of milliseconds, too long for
    /// the frame of a drag. Edits made meanwhile replace the waiting one.
    pub fn set_settings(&self, mut settings: Settings) -> bool {
        settings.sanitize();
        let mut c = self.shared.control.lock();
        if settings == c.settings {
            return false;
        }
        self.latency
            .store(Prepared::latency_for(&settings, c.sr), Ordering::Release);
        c.generation += 1;
        c.request = Some((settings.clone(), c.sr, c.generation));
        c.settings = settings;
        c.unread = None;
        self.shared.pending.store(true, Ordering::Release);
        if !c.building {
            let shared = self.shared.clone();
            match std::thread::Builder::new()
                .name("eq build".into())
                .spawn(move || shared.build_requests())
            {
                Ok(_) => c.building = true,
                Err(_) => {
                    // No thread: build here rather than lose the edit.
                    drop(c);
                    self.shared.build_requests();
                }
            }
        }
        true
    }

    /// Wait until the latest edit is built and ready for the audio thread, at most `timeout`.
    /// Returns whether it is. For callers that must hear an edit in the next block.
    pub fn wait_for_build(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while self.shared.pending.load(Ordering::Acquire) {
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        true
    }

    /// Read live gains and output peak or pass directly to the UI analyser.
    pub fn measurements(&self) -> &Measurements {
        &self.meters
    }
}

impl Processor for Eq {
    fn prepare(&self, sr: f64, _: usize) {
        let mut c = self.shared.control.lock();
        c.sr = if sr.is_finite() { sr.clamp(1000., 1e6) } else { 48000. };
        let plan = Prepared::new(c.settings.clone(), c.sr);
        self.latency.store(plan.latency_samples(), Ordering::Release);
        // The plan holds the latest edit: a build still running is for an older one.
        c.generation += 1;
        c.prepared = c.generation;
        c.request = None;
        c.slot = None;
        self.shared.changed.store(false, Ordering::Release);
        self.shared.pending.store(false, Ordering::Release);
        *self.engine.lock() = Engine::new(plan);
        self.meters.clear();
    }

    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        self.process_with_sidechain(l, r, None);
    }

    fn process_with_sidechain(&self, l: &mut [f32], r: &mut [f32], sc: Option<(&[f32], &[f32])>) {
        // Only prepare (stream stopped) ever takes this other than the audio thread.
        let Some(mut e) = self.engine.try_lock() else { return };
        if self.shared.changed.load(Ordering::Acquire)
            && let Some(mut c) = self.shared.control.try_lock()
            && let Some(next) = &mut c.slot
            && e.ready_for(next)
        {
            e.install(next);
            self.shared.changed.store(false, Ordering::Release);
        }
        e.process_with_sidechain(l, r, sc);
        self.meters.publish(&e, l, r);
    }

    fn is_busy(&self) -> bool {
        self.shared.changed.load(Ordering::Acquire) || self.shared.pending.load(Ordering::Acquire)
    }

    fn has_sidechain(&self) -> bool {
        true
    }
    fn latency_samples(&self) -> usize {
        self.latency.load(Ordering::Acquire)
    }
    fn state(&self) -> Vec<u8> {
        let c = self.shared.control.lock();
        c.unread
            .clone()
            .unwrap_or_else(|| serde_json::to_vec(&c.settings).unwrap_or_default())
    }
    fn set_state(&self, bytes: &[u8]) {
        let settings = read_settings(bytes);
        {
            let mut c = self.shared.control.lock();
            // An EQ that has settings keeps those, and saves them.
            let keep = settings.is_none() && !bytes.is_empty() && c.settings == Settings::default();
            c.unread = keep.then(|| bytes.to_vec());
        }
        if let Some(mut settings) = settings {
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
    use crate::dsp::eq::Mode;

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
    fn a_bad_value_costs_only_itself() {
        let eq = Eq::new();
        eq.set_state(
            br#"{"bands":[
                {"range":-6.0,"f":{"shape":"LowCut","hz":null,"gain":4.0,"slope":null},"place":7},
                null, 3, "band",
                {"f":[],"on":false,"threshold":"loud","solo":true},
                {"f":{"shape":"Notch","hz":300.0}}
            ],"mode":{"New":1},"scale":null,"output":-3.0,"bypass":"yes"}"#,
        );
        let s = eq.settings();
        let first = Band {
            range: -6.,
            f: Filter {
                shape: crate::dsp::eq::Shape::LowCut,
                gain: 4.,
                slope: f64::INFINITY,
                ..Filter::default()
            },
            ..Band::default()
        };
        assert_eq!(s.bands[0], first);
        assert_eq!(
            s.bands[1],
            Band {
                on: false,
                ..Band::default()
            }
        );
        assert_eq!((s.bands[2].f.hz, s.bands.len()), (300., 3));
        assert_eq!(
            (s.mode, s.scale, s.output, s.bypass),
            (Mode::ZeroLatency, 100., -3., false)
        );
        eq.set_state(br#"{"bands":{"a":1},"output":2.0}"#);
        assert_eq!((eq.settings().bands.len(), eq.settings().output), (0, 2.));
    }

    #[test]
    fn an_unreadable_state_is_saved_as_it_was_until_an_edit() {
        for bytes in [&b"{\"bands\":[{"[..], b"v2 binary", b"[1]", b"7"] {
            let eq = Eq::new();
            eq.set_state(bytes);
            eq.prepare(96000., 64);
            assert_eq!(eq.settings(), Settings::default());
            assert!(!eq.set_settings(eq.settings()), "looking is not an edit");
            assert_eq!(eq.state(), bytes);
            let copy = Eq::new();
            copy.set_state(&eq.state());
            assert_eq!(copy.state(), bytes);
            // An edit, even one back to flat, replaces it.
            eq.set_settings(Settings {
                output: -1.,
                ..Settings::default()
            });
            eq.set_settings(Settings::default());
            assert_eq!(eq.state(), serde_json::to_vec(&Settings::default()).unwrap());
            // So does a state that reads.
            copy.set_state(b"{}");
            assert_eq!(copy.state(), eq.state());
        }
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
        assert!(eq.wait_for_build(Duration::from_secs(10)));
        let lock = eq.shared.control.lock();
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

    /// Filters are built off the caller. During a drag longer than one build the audio
    /// thread still gets newer plans, and a rate change drops a build for the old rate.
    #[test]
    fn edits_build_off_the_caller_and_the_sound_follows_a_drag() {
        let eq = Eq::new();
        let heavy = |hz| Settings {
            bands: vec![
                Band {
                    f: crate::dsp::eq::Filter {
                        hz,
                        gain: 3.,
                        ..Default::default()
                    },
                    ..Band::default()
                };
                100
            ],
            mode: Mode::LinearPhase,
            resolution: 4,
            ..Settings::default()
        };
        assert!(eq.set_settings(heavy(1000.)));
        assert_eq!(eq.latency_samples(), (4096 << 4) / 2);
        assert!(eq.is_busy());
        let mut picked = false;
        let end = Instant::now() + Duration::from_secs(5);
        let mut hz = 1000.;
        while !picked && Instant::now() < end {
            hz += 1.;
            eq.set_settings(heavy(hz));
            picked = eq.shared.changed.load(Ordering::Acquire);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(picked, "no plan reached the audio thread during the drag");
        assert!(eq.wait_for_build(Duration::from_secs(30)));
        // The settings can be read while their build runs, so neither an edit nor the lock waits
        // for one. A busy machine can pause this thread for a whole build, hence the retries.
        let read_during_a_build = (0..20).any(|_| {
            hz += 1.;
            eq.set_settings(heavy(hz));
            loop {
                let c = eq.shared.control.lock();
                let built = !eq.shared.pending.load(Ordering::Acquire);
                if built || c.request.is_none() {
                    return !built;
                }
                drop(c);
                std::thread::yield_now();
            }
        });
        assert!(read_during_a_build, "the editor waits for the builds");
        eq.set_settings(heavy(500.));
        eq.prepare(96000., 128);
        assert!(!eq.is_busy());
        while eq.shared.control.lock().building {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(eq.shared.control.lock().slot.is_none(), "a plan for 48 kHz was kept");
        assert_eq!(eq.settings(), heavy(500.));
    }
}
