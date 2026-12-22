//! RL-2A parameters, saved state and stereo meters.
use super::{params_state, set_params_state};
use crate::device::{Param, Processor};
use crate::dsp::leveler;
use crate::util::AtomicF32;
use parking_lot::Mutex;
use std::any::Any;

/// The panel and the editor read the same meters without touching the audio lock.
pub struct Leveler {
    params: [Param; 6],
    dsp: Mutex<leveler::Leveler>,
    reduction: AtomicF32,
    output: AtomicF32,
}

impl Default for Leveler {
    fn default() -> Self {
        Self {
            params: [
                Param::new("Peak Reduction", "%", 0.0, 100.0, 25.0),
                Param::new("Gain", "%", 0.0, 100.0, 30.0),
                Param::new("HF", "%", 0.0, 100.0, 0.0),
                Param::new("Mix", "%", 0.0, 100.0, 100.0),
                Param::new("Limit", "on", 0.0, 1.0, 0.0),
                Param::new("Meter", "", 0.0, 2.0, 0.0),
            ],
            dsp: Mutex::new(leveler::Leveler::new(48000.0)),
            reduction: AtomicF32::default(),
            output: AtomicF32::default(),
        }
    }
}

impl Leveler {
    /// Gain reduction (negative dB) and output VU envelope (linear).
    pub fn meters(&self) -> (f32, f32) {
        (self.reduction.get(), self.output.get())
    }
}

impl Processor for Leveler {
    fn prepare(&self, sr: f64, _: usize) {
        *self.dsp.lock() = leveler::Leveler::new(sr);
        self.reduction.set(0.0);
        self.output.set(0.0);
    }

    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        let Some(mut dsp) = self.dsp.try_lock() else { return };
        let [peak, gain, hf, mix, limit, _] = &self.params;
        let settings = leveler::Settings {
            peak: peak.get(),
            gain: gain.get(),
            hf: hf.get(),
            mix: mix.get(),
            limit: limit.get() >= 0.5,
        };
        let (gr, vu) = dsp.process(l, r, settings);
        self.reduction.set(gr);
        self.output.set(vu);
    }

    fn params(&self) -> &[Param] {
        &self.params
    }

    fn state(&self) -> Vec<u8> {
        params_state(&self.params)
    }

    fn set_state(&self, bytes: &[u8]) {
        // A state shorter than one float per parameter is ignored as a whole
        // (main-window-misc.md §2.1), never read in part.
        if bytes.len() >= 4 * self.params.len() {
            set_params_state(&self.params, bytes);
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        builtin,
        device::DevKind,
        model::{BUILTIN_2A, hex_encode},
    };

    #[test]
    fn registration_state_round_trip_and_short_state() {
        let (kind, dev) = builtin::create(BUILTIN_2A).unwrap();
        assert_eq!(kind, DevKind::Leveler);
        assert_eq!(
            hex_encode(&dev.state()),
            "0000c8410000f041000000000000c8420000000000000000"
        );
        assert_eq!(
            dev.params().iter().map(|p| p.name).collect::<Vec<_>>(),
            ["Peak Reduction", "Gain", "HF", "Mix", "Limit", "Meter"]
        );
        for (p, value) in dev.params().iter().zip([51.0, 44.5, 92.0, 50.0, 1.0, 2.0]) {
            p.set(value);
        }
        let restored = Leveler::default();
        restored.set_state(&dev.state());
        assert_eq!(restored.state(), dev.state());
        // A cut-short state is ignored as a whole, on a fresh or a used device.
        restored.set_state(&dev.state()[..23]);
        assert_eq!(restored.state(), dev.state());
        let fresh = Leveler::default();
        fresh.set_state(&dev.state()[..10]);
        assert_eq!(
            fresh.params.each_ref().map(Param::get),
            [25.0, 30.0, 0.0, 100.0, 0.0, 0.0]
        );
        restored.set_state(
            &[f32::NAN, -5.0, 125.0, 101.0, 2.0, 3.0]
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            restored.params.each_ref().map(Param::get),
            [25.0, 0.0, 100.0, 100.0, 1.0, 2.0]
        );
    }

    #[test]
    fn no_latency_and_prepare_clears_audio_history_only() {
        let dev = Leveler::default();
        dev.params[0].set(60.0);
        let state = dev.state();
        assert_eq!(dev.latency_samples(), 0);
        let mut l = [0.6; 512];
        dev.process(&mut l, &mut [0.0; 512]);
        assert!(l[0] > 0.0 && dev.meters().0 < 0.0 && dev.meters().1 > 0.0);
        dev.prepare(96000.0, 128);
        assert_eq!(dev.meters(), (0.0, 0.0));
        assert_eq!(dev.state(), state);
        let mut silence = [0.0; 128];
        dev.process(&mut silence, &mut [0.0; 128]);
        assert_eq!(silence, [0.0; 128]);
    }
}
