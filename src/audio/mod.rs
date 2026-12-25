//! Shared mixer device API. The main output clocks the engine on both platforms.
#[cfg(target_os = "linux")]
mod jack;
pub mod programs;
#[cfg(target_os = "linux")]
mod pw;
#[cfg(target_os = "linux")]
pub use jack::*;

#[cfg(any(target_os = "macos", test))]
mod bridge;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

/// What is running. Shown by Preferences and the top bar.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    /// Sample rates offered in Preferences.
    pub rates: Vec<u32>,
    /// Buffer sizes offered in Preferences.
    pub blocks: Vec<usize>,
    pub sr: f64,
    /// Frames per callback now. On Linux another program can change it while audio runs.
    pub block: usize,
    /// Channels of the main input device (0 without one).
    pub in_ch: usize,
    /// Channels of the main output device.
    pub out_ch: usize,
    pub latency_ms: f64,
    /// Name of the main output device actually used (for the top bar).
    pub out_name: String,
}

/// A selectable device: name and number of available channels in that direction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dev {
    pub name: String,
    pub channels: usize,
}

const CLIENT_NAME: &str = "Bubbleton";
/// Most flat channels per direction (main and extra groups together, holes included).
const MAX_CH: usize = 512;
/// Most MIDI-track events kept per callback.
const MAX_EVENTS: usize = 512;
const RATES: [u32; 4] = [44100, 48000, 88200, 96000];
const BLOCKS: [usize; 7] = [32, 64, 128, 256, 512, 1024, 2048];

/// `base` with `actual` added when missing, ascending.
fn with_value<T: Ord + Copy>(base: &[T], actual: T) -> Vec<T> {
    let mut v = base.to_vec();
    if !v.contains(&actual) {
        v.push(actual);
    }
    v.sort_unstable();
    v
}

/// The info record. Latency: one buffer for the output, doubled when an input is running
/// (audio-devices 2.5 item 8). JACK port latency ranges are not used: on PipeWire they depend on
/// the device's own headroom settings and the simple figure stays comparable to the original.
fn make_info(sr: u32, block: usize, in_ch: usize, out_ch: usize, out_name: &str) -> Info {
    let bufs = if in_ch > 0 { 2.0 } else { 1.0 };
    let latency_ms = if sr > 0 {
        bufs * block as f64 * 1000.0 / sr as f64
    } else {
        0.0
    };
    Info {
        rates: with_value(&RATES, sr),
        blocks: with_value(&BLOCKS, block),
        sr: sr as f64,
        block,
        in_ch,
        out_ch,
        latency_ms,
        out_name: out_name.to_string(),
    }
}

/// A MIDI event as the 3-byte channel message the rest of the program uses (midi.md: every
/// channel-voice message 0x80..=0xEF). Program Change and Channel Pressure are 2 bytes;
/// they get a third byte 0, as a Windows short message carries them. Everything else
/// (system messages, SysEx, malformed lengths, data bytes above 127) gives `None`: MIDI data
/// bytes are 7-bit, and the maps and the VST2/VST3 event conversions rely on it.
fn channel_msg(bytes: &[u8]) -> Option<[u8; 3]> {
    let msg = match *bytes {
        [st @ 0xC0..=0xDF, d1 @ 0..=0x7F] => [st, d1, 0],
        [st @ 0x80..=0xEF, d1 @ 0..=0x7F, d2 @ 0..=0x7F] => [st, d1, d2],
        _ => return None,
    };
    Some(msg)
}

/// True when one of the `wanted` MIDI inputs was plugged in or unplugged between two lists.
#[cfg(any(target_os = "macos", test))]
fn plugged(wanted: &[String], before: &[String], now: &[String]) -> bool {
    wanted.iter().any(|n| now.contains(n) != before.contains(n))
}

/// The notes and sustain pedals one MIDI input holds down, to let go of them when it is unplugged.
#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
struct Held {
    notes: [u128; 16],
    pedals: u16,
}

#[cfg(any(target_os = "macos", test))]
impl Held {
    fn follow(&mut self, [status, d1, d2]: [u8; 3]) {
        let ch = usize::from(status & 0x0F);
        let note = 1u128 << (d1 & 0x7F);
        match status & 0xF0 {
            0x90 if d2 > 0 => self.notes[ch] |= note,
            0x80 | 0x90 => self.notes[ch] &= !note,
            0xB0 if d1 == 64 && d2 >= 64 => self.pedals |= 1 << ch,
            0xB0 if d1 == 64 => self.pedals &= !(1 << ch),
            _ => {}
        }
    }

    /// The messages the player would have sent: pedals up, then note-offs.
    fn releases(&self) -> impl Iterator<Item = [u8; 3]> + '_ {
        let pedals = (0..16u8)
            .filter(|c| self.pedals & 1 << c != 0)
            .map(|c| [0xB0 | c, 64, 0]);
        let notes = (0..16u8).flat_map(move |c| {
            (0..128u8)
                .filter(move |n| self.notes[usize::from(c)] & 1 << n != 0)
                .map(move |n| [0x80 | c, n, 0])
        });
        pedals.chain(notes)
    }
}

/// Flush-to-zero and denormals-are-zero for the calling thread, so decaying signals (a muted
/// Utility, reverb tails) never turn into slow subnormal floats.
#[inline(always)]
fn denormals_off() {
    #[cfg(target_arch = "x86_64")]
    {
        let mut csr: u32 = 0;
        // SAFETY: stmxcsr/ldmxcsr only read/write the local and MXCSR; FTZ (0x8000) and DAZ
        // (0x0040) change denormal handling only.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &mut csr, options(nostack, preserves_flags));
            if (csr & 0x8040) != 0x8040 {
                csr |= 0x8040;
                std::arch::asm!("ldmxcsr [{}]", in(reg) &csr, options(nostack, preserves_flags, readonly));
            }
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let mut fpcr: u64;
        // SAFETY: reads and writes FPCR only; bit 24 (FZ) flushes denormals to zero.
        unsafe {
            std::arch::asm!("mrs {}, fpcr", out(reg) fpcr, options(nomem, nostack, preserves_flags));
            fpcr |= 1 << 24;
            std::arch::asm!("msr fpcr, {}", in(reg) fpcr, options(nomem, nostack, preserves_flags));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_lists_and_latency() {
        let i = make_info(48000, 1024, 4, 2, "Steinberg UR22C Stereo Line (output)");
        assert_eq!(i.rates, vec![44100, 48000, 88200, 96000]);
        assert_eq!(i.blocks, vec![32, 64, 128, 256, 512, 1024, 2048]);
        assert!((i.latency_ms - 42.666_666).abs() < 1e-3);
        let i = make_info(44100, 480, 0, 2, "x");
        assert_eq!(i.rates, vec![44100, 48000, 88200, 96000]);
        assert_eq!(i.blocks, vec![32, 64, 128, 256, 480, 512, 1024, 2048]);
        assert!((i.latency_ms - 480.0 * 1000.0 / 44100.0).abs() < 1e-9);
        let i = make_info(192000, 16, 2, 2, "x");
        assert_eq!(i.rates, vec![44100, 48000, 88200, 96000, 192000]);
        assert_eq!(i.blocks[0], 16);
        assert_eq!(make_info(0, 0, 0, 0, "").latency_ms, 0.0);
    }

    #[test]
    fn only_ticked_midi_inputs_count_as_plugged() {
        let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let wanted = l(&["Keys", "Pads"]);
        assert!(!plugged(&wanted, &l(&["Keys"]), &l(&["Keys"])));
        assert!(!plugged(&wanted, &l(&["Keys"]), &l(&["Other", "Keys"])));
        assert!(plugged(&wanted, &l(&["Keys"]), &l(&["Keys", "Pads"])));
        assert!(plugged(&wanted, &l(&["Keys", "Pads"]), &l(&["Pads"])));
        assert!(!plugged(&[], &l(&["Keys"]), &[]));
    }

    #[test]
    fn an_unplugged_input_lets_go_of_what_it_holds() {
        let mut h = Held::default();
        for m in [
            [0x90, 60, 100],
            [0x90, 64, 100],
            [0x93, 127, 1],
            [0xB3, 64, 127],
            [0xB0, 64, 127],
            [0x80, 60, 0],
            [0xB0, 64, 0],
            [0xB0, 1, 99],
            [0x95, 0, 9],
            [0x95, 0, 0],
        ] {
            h.follow(m);
        }
        let got: Vec<_> = h.releases().collect();
        assert_eq!(got, [[0xB3, 64, 0], [0x80, 64, 0], [0x83, 127, 0]]);
    }

    #[test]
    fn midi_events_become_channel_messages() {
        assert_eq!(channel_msg(&[0x90, 60, 100]), Some([0x90, 60, 100]));
        assert_eq!(channel_msg(&[0xEF, 0, 64]), Some([0xEF, 0, 64]));
        // Program Change and Channel Pressure are 2 bytes on JACK.
        assert_eq!(channel_msg(&[0xC3, 5]), Some([0xC3, 5, 0]));
        assert_eq!(channel_msg(&[0xD0, 77]), Some([0xD0, 77, 0]));
        assert_eq!(channel_msg(&[0xC0, 5, 0]), Some([0xC0, 5, 0]));
        // Truncated 3-byte messages, system messages, SysEx, data bytes: dropped.
        assert_eq!(channel_msg(&[0x90, 60]), None);
        assert_eq!(channel_msg(&[0xB0]), None);
        assert_eq!(channel_msg(&[0xF8]), None);
        assert_eq!(channel_msg(&[0xF2, 1, 2]), None);
        assert_eq!(channel_msg(&[0xF0, 1, 2, 0xF7]), None);
        assert_eq!(channel_msg(&[0x40, 1, 2]), None);
        assert_eq!(channel_msg(&[]), None);
    }

    #[test]
    fn denormals_are_flushed() {
        denormals_off();
        let tiny = std::hint::black_box(f32::MIN_POSITIVE);
        let r = std::hint::black_box(tiny * 0.5);
        assert_eq!(r, 0.0);
    }

    #[test]
    fn midi_data_bytes_above_127_are_refused() {
        assert_eq!(channel_msg(&[0x90, 0xC8, 100]), None);
        assert_eq!(channel_msg(&[0x90, 60, 0xFF]), None);
        assert_eq!(channel_msg(&[0xB0, 7, 0xFF]), None);
        assert_eq!(channel_msg(&[0xD0, 0xFF]), None);
        assert_eq!(channel_msg(&[0xE0, 0xFF, 0xFF]), None);
        assert_eq!(channel_msg(&[0xC0, 5, 0x80]), None);
        // 127 is the largest data byte.
        assert_eq!(channel_msg(&[0xE0, 0x7F, 0x7F]), Some([0xE0, 0x7F, 0x7F]));
        assert_eq!(channel_msg(&[0xD0, 0x7F]), Some([0xD0, 0x7F, 0]));
    }
}
