//! Built-in devices. The DSP itself lives in `crate::dsp`.
use crate::device::{DevKind, Processor};
use crate::model::{
    BUILTIN_2A, BUILTIN_EQ, BUILTIN_GATE, BUILTIN_IRCAPTURE, BUILTIN_IRLOADER, BUILTIN_LIMITER, BUILTIN_TUNER,
    BUILTIN_UTILITY, BUILTIN_VOICE,
};

pub mod eq;
pub mod gate;
pub mod ircapture;
pub mod irloader;
pub mod leveler;
pub mod simple;
pub mod tuner;
pub mod voice;

/// `(path, display name)` of the built-in devices, in browser order.
pub use crate::model::BUILTINS as LIST;

/// Creates a built-in device with default parameters, or `None` for an unknown path.
pub fn create(path: &str) -> Option<(DevKind, Box<dyn Processor>)> {
    Some(match path {
        BUILTIN_EQ => (DevKind::Eq, Box::new(eq::Eq::new())),
        BUILTIN_2A => (DevKind::Leveler, Box::new(leveler::Leveler::default())),
        BUILTIN_LIMITER => (DevKind::Limiter, Box::new(simple::Limiter::new())),
        BUILTIN_UTILITY => (DevKind::Utility, Box::new(simple::Utility::new())),
        BUILTIN_GATE => (DevKind::Gate, Box::new(gate::AdaptiveGate::new())),
        BUILTIN_VOICE => (DevKind::Voice, Box::new(voice::VoiceCleaner::new())),
        BUILTIN_TUNER => (DevKind::Tuner, Box::new(tuner::StrobeTuner::new())),
        BUILTIN_IRLOADER => (DevKind::IrLoader, Box::new(irloader::IrLoader::new())),
        BUILTIN_IRCAPTURE => (DevKind::IrCapture, Box::new(ircapture::IrCapture::new())),
        _ => return None,
    })
}

/// Value text of a built-in parameter: "{:.1} dB", "{:.0} ms", "{:.0} %", "{:.1} s",
/// "{} Hz" (shortest text of the f32), "50L".."C".."50R", "On"/"Off", "24-bit"/"32-bit float",
/// "Project".."192 kHz".
pub fn value_text(unit: &str, v: f32) -> String {
    match unit {
        "%" => format!("{v:.0} %"),
        "s" => format!("{v:.1} s"),
        "dB" => format!("{v:.1} dB"),
        "ms" => format!("{v:.0} ms"),
        "Hz" => format!("{v} Hz"),
        "bal" => {
            let n = (v * 50.0).round() as i32;
            match n {
                0 => "C".to_string(),
                n if n < 0 => format!("{}L", -n),
                n => format!("{n}R"),
            }
        }
        "fmt" => if v >= 0.5 { "32-bit float" } else { "24-bit" }.to_string(),
        "rate" => ircapture::RATES[(v.round().max(0.0) as usize).min(5)].0.to_string(),
        _ => if v >= 0.5 { "On" } else { "Off" }.to_string(),
    }
}

/// State bytes of a parameter list: every value as little-endian f32, in order.
pub fn params_state(params: &[crate::device::Param]) -> Vec<u8> {
    params.iter().flat_map(|p| p.get().to_le_bytes()).collect()
}

/// Restores parameters from [`params_state`] bytes. Fewer than four bytes per parameter restore
/// nothing, so a state saved before a control existed keeps every current value.
/// Returns the bytes after the parameters (the IR Loader keeps its path there).
pub fn set_params_state<'a>(params: &[crate::device::Param], bytes: &'a [u8]) -> &'a [u8] {
    if bytes.len() / 4 < params.len() {
        return &[];
    }
    let mut rest = bytes;
    for p in params {
        let Some((head, tail)) = rest.split_first_chunk::<4>() else {
            return &[];
        };
        p.set(f32::from_le_bytes(*head));
        rest = tail;
    }
    rest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Param;

    #[test]
    fn short_states_leave_all_controls_and_tails_alone() {
        for &(path, _) in LIST {
            let (_, dev) = create(path).unwrap();
            let ps = dev.params();
            for p in ps {
                p.set(p.max);
            }
            let before = dev.state();
            for len in 0..4 * ps.len() {
                // Voice Cleaner also accepts older, shorter layouts.
                if path == BUILTIN_VOICE && matches!(len, 8 | 16 | 24) {
                    continue;
                }
                dev.set_state(&vec![0; len]);
                assert_eq!(dev.state(), before, "{path}, {len} bytes");
            }
        }
        let ps = [Param::new("Mix", "%", 0.0, 100.0, 100.0)];
        let bytes = [0, 0, 0, 0, 42, 43, 44];
        assert_eq!(set_params_state(&ps, &bytes), &[42, 43, 44]);
        assert_eq!(ps[0].get(), 0.0);
    }

    /// A stored NaN or infinity restores the parameter's default.
    #[test]
    fn non_finite_state_restores_default() {
        let ps = [
            Param::new("Gain", "dB", -24.0, 24.0, 0.0),
            Param::new("Width", "%", 0.0, 200.0, 100.0),
        ];
        ps[0].set(6.0);
        ps[1].set(50.0);
        let mut bytes = vec![0x00, 0x00, 0xc0, 0x7f]; // NaN
        bytes.extend_from_slice(&f32::INFINITY.to_le_bytes());
        assert!(set_params_state(&ps, &bytes).is_empty());
        assert_eq!(ps[0].get(), 0.0);
        assert_eq!(ps[1].get(), 100.0);
        let bytes: Vec<u8> = [-100.0f32, 1000.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        set_params_state(&ps, &bytes);
        assert_eq!((ps[0].get(), ps[1].get()), (-24.0, 200.0));
    }
}
