//! MIDI: routing of incoming messages, the mapping thread, mapping rules and texts.
//! Spec: `midi`.
//!
//! Flow: the audio callback reads the JACK MIDI port and calls [`Shared::from_audio`] for every
//! 3-byte channel message. Note, CC and Program Change messages go to the mapping thread ([`spawn`]), which
//! applies mappings to the engine at once and then queues the message for the UI. The UI takes
//! [`Shared::take_ui`] every frame and applies the same mappings to its model
//! ([`apply_to_strip`]) or, in Map Mode, learns.
use crate::dsp::gain::{FADER_UNITY, fader_db};
use crate::engine::EngineHandle;
use crate::model::{DB_OFF, Kind, Map, Strip, Target};
use parking_lot::{Mutex, RwLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::Thread;
use std::time::Duration;

pub struct Shared {
    /// Copy of `Session::maps` for the MIDI thread. The UI replaces it, through
    /// [`Shared::set_maps`] only, whenever its list differs.
    pub maps: RwLock<Vec<Map>>,
    /// True while MIDI Map Mode is on: the mapping thread then applies nothing.
    pub map_mode: AtomicBool,
    /// Messages waiting for the UI (Note Off, Note On, CC, Program Change), in arrival order.
    pub ui_queue: Mutex<Vec<[u8; 3]>>,
    /// Audio side of the ring to the mapping thread. `rtrb` wants a single producer, and two
    /// audio callbacks can run `from_audio` at once (an old and a new JACK client during a
    /// restart), so the producer sits behind a lock that is only ever `try_lock`ed: a taken
    /// lock drops the message instead of waiting. Since no thread ever waits on it, its unlock
    /// never has anyone to wake and stays a single atomic operation.
    tx: Mutex<rtrb::Producer<[u8; 3]>>,
    /// Mapping side of the ring, until [`spawn`] moves it into the mapping thread.
    rx: Mutex<Option<rtrb::Consumer<[u8; 3]>>>,
    /// The mapping thread, once it runs, for the audio thread to unpark.
    waker: OnceLock<Thread>,
    /// One bit per key that MIDI tracks do not get while it is mapped ([`held_key`]): what the
    /// audio thread reads instead of `maps`. Even a `try_read` of a `parking_lot::RwLock`
    /// is not enough there: dropping its guard while a writer is parked takes the parking
    /// lot's bucket lock to wake that writer.
    held_back: [AtomicU64; KEY_WORDS],
}

/// Messages the ring to the mapping thread holds.
const RING_CAP: usize = 1024;

/// Words of `Shared::held_back`: 16 channels of 128 controllers, then of 128 programs.
const KEY_WORDS: usize = 2 * 16 * 128 / 64;

/// Most messages kept for the UI. While the window is hidden nobody takes the queue, so the
/// oldest entries are dropped beyond this.
const UI_QUEUE_CAP: usize = 4096;

/// Longest sleep of the mapping thread. Normally the audio thread unparks it at once; the
/// timeout bounds the two cases where no unpark comes: a message pushed while the thread was
/// still registering itself as `waker`, and the end of the last `Arc<Shared>` (shutdown).
const PARK_TIMEOUT: Duration = Duration::from_millis(100);

impl Shared {
    pub fn new() -> Arc<Shared> {
        let (tx, rx) = rtrb::RingBuffer::new(RING_CAP);
        Arc::new(Shared {
            maps: RwLock::new(Vec::new()),
            map_mode: AtomicBool::new(false),
            ui_queue: Mutex::new(Vec::new()),
            tx: Mutex::new(tx),
            rx: Mutex::new(Some(rx)),
            waker: OnceLock::new(),
            held_back: [const { AtomicU64::new(0) }; KEY_WORDS],
        })
    }

    /// Audio thread, realtime-safe (no allocation, no blocking). Routes one channel message
    /// (as `audio::channel_msg` gives it: data bytes 0..=127): forwards Note Off / Note On /
    /// CC / Program Change to the mapping thread, and returns true if the message must also be
    /// given to MIDI tracks (status 0x80..=0xEF, and not a CC or program that is mapped).
    pub fn from_audio(&self, msg: [u8; 3]) -> bool {
        let [status, d1, _] = msg;
        let hi = status & 0xF0;
        if matches!(hi, 0x80 | 0x90 | 0xB0 | 0xC0) {
            // A full ring means the mapping thread is far behind: dropping beats blocking.
            // A busy producer means another callback is pushing: dropping beats waiting.
            let pushed = self.tx.try_lock().is_some_and(|mut tx| tx.push(msg).is_ok());
            if pushed && let Some(t) = self.waker.get() {
                // `unpark` takes no lock: it swaps the thread's parker state and, only when
                // the thread is parked, makes one wake call that does not wait (a futex wake
                // on Linux, the matching kernel wake on macOS). Its release ordering makes the
                // pushed message visible to the woken thread, and if the thread is not parked
                // yet the token makes its next `park` return at once, so no wake-up is lost.
                t.unpark();
            }
        }
        if let Some(k) = held_key(status, d1)
            && self.held_back[k / 64].load(Ordering::Relaxed) & 1 << (k % 64) != 0
        {
            return false;
        }
        (0x80..=0xEF).contains(&status)
    }

    /// UI thread: takes everything queued for the UI.
    pub fn take_ui(&self) -> Vec<[u8; 3]> {
        std::mem::take(&mut *self.ui_queue.lock())
    }

    /// UI thread: replaces the shared mapping copy if it differs from `maps`.
    pub fn set_maps(&self, maps: &[Map]) {
        if *self.maps.read() != maps {
            *self.maps.write() = maps.to_vec();
            let mut bits = [0u64; KEY_WORDS];
            for k in maps.iter().filter_map(|m| held_key(m.msg[0], m.msg[1])) {
                bits[k / 64] |= 1 << (k % 64);
            }
            // Word by word: a message read in between sees the old or the new state of its key.
            for (w, b) in self.held_back.iter().zip(bits) {
                w.store(b, Ordering::Relaxed);
            }
        }
    }

    /// Mapping thread: one message, as described on [`spawn`].
    fn handle(&self, engine: &EngineHandle, msg: [u8; 3], found: &mut Vec<Map>) {
        let [status, d1, d2] = msg;
        if !self.map_mode.load(Ordering::Relaxed) && is_learnable(status, d2) {
            self.collect(status, d1, d2, found);
            if !found.is_empty() {
                let mut eng = engine.engine.lock();
                for m in found.iter() {
                    eng.apply_map(m, status, d2);
                }
            }
        }
        self.push_ui(msg);
        crate::shell::request_repaint();
    }

    /// Copies out, in session order, the mappings the mapping thread applies for a message.
    /// A CC value of 0 does nothing on a toggle target.
    fn collect(&self, status: u8, d1: u8, d2: u8, found: &mut Vec<Map>) {
        found.clear();
        let zero = matches!(trigger(status, d2), Some((_, 0)));
        let maps = self.maps.read();
        found.extend(
            maps.iter()
                .filter(|m| matches(m, status, d1) && !(zero && is_toggle(m.target)))
                .copied(),
        );
    }

    /// Queues a message for the UI, dropping the oldest beyond [`UI_QUEUE_CAP`].
    fn push_ui(&self, msg: [u8; 3]) {
        let mut q = self.ui_queue.lock();
        if q.len() >= UI_QUEUE_CAP {
            let excess = q.len() + 1 - UI_QUEUE_CAP;
            q.drain(..excess);
        }
        q.push(msg);
    }
}

/// Starts the mapping thread, which runs until the last `Arc<Shared>` is dropped (for the
/// app: until the process ends). For each message: when Map Mode is off and the message is a
/// CC, a Note On with velocity > 0 or a Program Change, applies every matching mapping to the engine under its
/// lock (`Engine::apply_map`); then, always, queues the message for the UI and calls
/// `crate::shell::request_repaint()`. One `Shared` has one mapping thread: a second call does
/// nothing.
pub fn spawn(shared: Arc<Shared>, engine: EngineHandle) {
    match start(&shared, engine, PARK_TIMEOUT) {
        Some(Err(e)) => eprintln!("bubbleton: cannot start the MIDI thread: {e}"),
        Some(Ok(_)) => {}
        None => eprintln!("bubbleton: the MIDI thread already runs"),
    }
}

/// [`spawn`] with its park timeout; `None` when the ring's consumer is already taken.
fn start(
    shared: &Arc<Shared>,
    engine: EngineHandle,
    timeout: Duration,
) -> Option<std::io::Result<std::thread::JoinHandle<()>>> {
    let mut rx = shared.rx.lock().take()?;
    // A weak reference, so the thread does not keep `Shared` alive: it ends at its first wake
    // after the last owner is gone.
    let weak = Arc::downgrade(shared);
    Some(std::thread::Builder::new().name("midi".into()).spawn(move || {
        let mut found = Vec::new();
        if let Some(sh) = weak.upgrade() {
            // Registered before the first drain: a message pushed before this is seen by
            // that drain or, in the narrow window where neither side sees the other, by the
            // drain after the park timeout.
            let _ = sh.waker.set(std::thread::current());
        }
        loop {
            let Some(sh) = weak.upgrade() else {
                return;
            };
            while let Ok(msg) = rx.pop() {
                sh.handle(&engine, msg, &mut found);
            }
            // Not held while parked, so the last owner's drop really frees `Shared`.
            drop(sh);
            std::thread::park_timeout(timeout);
        }
    }))
}

/// True if `map` reacts to a message with this status byte and data1.
pub fn matches(map: &Map, status: u8, d1: u8) -> bool {
    map.msg == [status, d1]
}

/// Index of a CC or Program Change key in `Shared::held_back`: channel * 128 + data byte, the
/// programs after all controllers. `None` for other messages (a mapped note still plays) and
/// for a data byte above 127, which no device sends and which would alias the next channel's keys.
fn held_key(status: u8, d1: u8) -> Option<usize> {
    let bank = match status & 0xF0 {
        0xB0 => 0,
        0xC0 => 16 * 128,
        _ => return None,
    };
    (d1 <= 0x7F).then(|| bank + usize::from(status & 0x0F) * 128 + usize::from(d1))
}

/// What a message does to a mapped control: `(false, value)` for a CC, which moves it, and
/// `(true, value above 0)` for a press, which toggles it whatever `min` and `max` are: Note On
/// with velocity > 0, or a Program Change, which has no value of its own. `None` for the rest.
pub(crate) fn trigger(status: u8, d2: u8) -> Option<(bool, u8)> {
    match status & 0xF0 {
        0xB0 => Some((false, d2)),
        0x90 if d2 > 0 => Some((true, d2)),
        0xC0 => Some((true, 127)),
        _ => None,
    }
}

/// True for the messages that drive mappings and learning: every CC and Program Change, and
/// Note On with velocity > 0.
pub fn is_learnable(status: u8, d2: u8) -> bool {
    trigger(status, d2).is_some()
}

/// Targets that toggle (only the sign of the value matters).
fn is_toggle(t: Target) -> bool {
    matches!(t, Target::Active(_) | Target::Solo(_) | Target::DevOn(..))
}

/// What applying a mapping to the UI model did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    /// Nothing changed (index out of range, CC value 0 on a toggle, ...).
    Nothing,
    /// A strip field changed.
    Strip,
    /// `strip.plugins[i].enabled` was toggled; the caller copies it to the live device.
    Device(usize),
}

/// Fader dB for a Vol or Send toggle by a press: off if it was on, else 0 dB.
fn toggled_db(db: f32) -> f32 {
    if db > DB_OFF { DB_OFF } else { 0.0 }
}

/// UI side of a mapping: applies `map` to the strip it targets (the caller found it by id)
/// with the rules of `midi` section 2.5 (UI column), including "Solo is forced off
/// on a Master" and "Solo does nothing on a Return".
pub fn apply_to_strip(strip: &mut Strip, map: &Map, status: u8, d2: u8) -> Applied {
    let Some((press, d2)) = trigger(status, d2) else {
        return Applied::Nothing;
    };
    let x = map.position(d2);
    match map.target {
        Target::Vol(_) => {
            // `min`: the fader curve can overshoot its top by an ulp.
            strip.vol = if press {
                toggled_db(strip.vol)
            } else {
                fader_db(x).min(crate::model::VOL_MAX)
            };
        }
        Target::Pan(_) => {
            strip.pan = if press { 0.0 } else { (2.0 * x - 1.0).clamp(-1.0, 1.0) };
        }
        Target::Send(_, i) => {
            let Some(s) = strip.sends.get_mut(i as usize) else {
                return Applied::Nothing;
            };
            *s = if press {
                toggled_db(*s)
            } else {
                fader_db(FADER_UNITY * x).min(crate::model::SEND_MAX)
            };
        }
        _ if d2 == 0 => return Applied::Nothing,
        Target::Active(_) => match strip.kind {
            // The Master always plays and has no activator: switched off, the UI would
            // unload the devices the engine still runs.
            Kind::Master => return Applied::Nothing,
            _ => strip.active = !strip.active,
        },
        Target::Solo(_) => match strip.kind {
            Kind::Master => strip.solo = false,
            // Choice: the engine never solos a Return by MIDI, so the model does not either.
            Kind::Return => return Applied::Nothing,
            _ => strip.solo = !strip.solo,
        },
        Target::DevOn(_, i) => {
            let Some(p) = strip.plugins.get_mut(i as usize) else {
                return Applied::Nothing;
            };
            p.enabled = !p.enabled;
            return Applied::Device(i as usize);
        }
    }
    Applied::Strip
}

/// A MIDI input name as listed and matched: cut at the first NUL. Drivers that fill a
/// fixed-size name buffer can leave stray bytes after it.
pub fn clean_port_name(name: &str) -> &str {
    name.split('\0').next().unwrap_or_default()
}

/// Cleans the ticked input names saved by older versions the same way and removes repeats,
/// keeping the first and the order. True when the list changed.
pub fn clean_port_names(names: &mut Vec<String>) -> bool {
    let mut seen = std::collections::HashSet::new();
    let cleaned: Vec<String> = names
        .iter()
        .map(|n| clean_port_name(n).to_string())
        .filter(|n| seen.insert(n.clone()))
        .collect();
    let changed = cleaned != *names;
    *names = cleaned;
    changed
}

const NOTE_NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

/// "C3" for note 60, "C#3" for 61, ... (middle C = C3).
pub fn note_name(note: u8) -> String {
    format!("{}{}", NOTE_NAMES[(note % 12) as usize], note as i32 / 12 - 2)
}

fn is_note(status: u8) -> bool {
    matches!(status & 0xF0, 0x80 | 0x90)
}

fn is_program(status: u8) -> bool {
    status & 0xF0 == 0xC0
}

/// Long text of a message key for Preferences and status lines: "Note C3 ch1", "CC 7 ch1" or
/// "Program 5 ch1" (counted from 0, as the message has it).
pub fn msg_text(msg: [u8; 2]) -> String {
    let [status, d1] = msg;
    let ch = (status & 0x0F) + 1;
    if is_note(status) {
        format!("Note {} ch{ch}", note_name(d1))
    } else if is_program(status) {
        format!("Program {d1} ch{ch}")
    } else {
        format!("CC {d1} ch{ch}")
    }
}

/// Short text drawn on a mapped control in Map Mode: "N60", "CC7" or "PC5".
pub fn overlay_text(msg: [u8; 2]) -> String {
    let [status, d1] = msg;
    if is_note(status) {
        format!("N{d1}")
    } else if is_program(status) {
        format!("PC{d1}")
    } else {
        format!("CC{d1}")
    }
}

/// Text of a target for Preferences and status lines, e.g. "<strip> Volume". `send_name` is
/// the name of the Return a `Send` target feeds; `device_name` the device of a `DevOn` target.
///
/// The spec names a send by its letter ("Send A" for index 0), so `send_name` is not used.
/// An empty `device_name` means the index is out of range and gives "Device On".
pub fn target_text(target: Target, strip_name: &str, send_name: &str, device_name: &str) -> String {
    let _ = send_name;
    let control = match target {
        Target::Vol(_) => "Volume".to_string(),
        Target::Pan(_) => "Pan".to_string(),
        Target::Send(_, i) => match char::from_u32('A' as u32 + i as u32) {
            Some(c) => format!("Send {c}"),
            None => "Send".to_string(),
        },
        Target::Active(_) => "Track Activator".to_string(),
        Target::Solo(_) => "Solo".to_string(),
        Target::DevOn(..) if device_name.is_empty() => "Device On".to_string(),
        Target::DevOn(..) => format!("{device_name} On"),
    };
    format!("{strip_name} {control}")
}

/// Target text looked up in a strip list: "(deleted)" when no strip has the target's id,
/// otherwise [`target_text`] with the strip's name and, for `DevOn`, its top-level device.
pub fn target_name(target: Target, strips: &[Strip]) -> String {
    let Some(s) = strips.iter().find(|s| s.id == target.strip()) else {
        return "(deleted)".to_string();
    };
    let dev = match target {
        Target::DevOn(_, i) => s.plugins.get(i as usize).map_or("", |p| p.name.as_str()),
        _ => "",
    };
    target_text(target, &s.name, "", dev)
}

/// Status text after learning: "Mapped <msg> to <target>".
pub fn mapped_text(msg: [u8; 2], target_name: &str) -> String {
    format!("Mapped {} to {target_name}", msg_text(msg))
}

/// Status text for a message received in Map Mode with no control picked.
pub fn received_text(msg: [u8; 2]) -> String {
    format!(
        "Received {}. Click a control first, then press it again.",
        msg_text(msg)
    )
}

/// Label of one row of the mappings list in Preferences: "<msg>   ->   <target>".
pub fn row_text(msg: [u8; 2], target_name: &str) -> String {
    format!("{} to {target_name}", msg_text(msg))
}

/// Hover text of a control in Map Mode. `msg` is the message mapped to it, if any.
pub fn hover_text(target_name: &str, msg: Option<[u8; 2]>) -> String {
    match msg {
        Some(m) => format!("{target_name} (mapped to {})\nRight-click to remove", msg_text(m)),
        None => format!("{target_name}\nClick, then press a button on your controller"),
    }
}

/// True when the Preferences row shows Min and Max: a CC mapped to Vol, Pan or Send.
pub fn has_range(map: &Map) -> bool {
    map.msg[0] & 0xF0 == 0xB0 && matches!(map.target, Target::Vol(_) | Target::Pan(_) | Target::Send(..))
}

/// Min/Max display for a Vol or Send mapping: the fader value `v` gives (Send: `0.85 * v`), as
/// "<x.x> dB", or "-inf dB" at or below -70 dB. Pan uses the strip's pan formatter instead.
pub fn range_db_text(target: Target, v: f32) -> String {
    let p = if matches!(target, Target::Send(..)) {
        FADER_UNITY * v
    } else {
        v
    };
    let db = fader_db(p);
    if p <= 0.0 || db <= DB_OFF {
        "-inf dB".to_string()
    } else {
        format!("{db:.1} dB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PluginDesc;
    use std::time::Instant;

    #[test]
    fn port_names_are_cut_at_the_first_nul_and_deduplicated() {
        assert_eq!(clean_port_name("nanoKONTROL2\0\u{1}garbage"), "nanoKONTROL2");
        assert_eq!(clean_port_name("Launchpad X"), "Launchpad X");
        assert_eq!(clean_port_name("\0x"), "");
        let mut names = vec![
            "B\0junk".to_string(),
            "A".to_string(),
            "B".to_string(),
            "A\0\0".to_string(),
            "b".to_string(),
        ];
        assert!(clean_port_names(&mut names));
        assert_eq!(names, ["B", "A", "b"]);
        assert!(!clean_port_names(&mut names));
    }

    fn map(msg: [u8; 2], target: Target, min: f32, max: f32) -> Map {
        Map { msg, target, min, max }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    /// Everything in the ring, oldest first (no mapping thread runs).
    fn ring(sh: &Shared) -> Vec<[u8; 3]> {
        let mut rx = sh.rx.lock();
        let rx = rx.as_mut().unwrap();
        std::iter::from_fn(|| rx.pop().ok()).collect()
    }

    /// Message number `i`: a CC whose two data bytes carry `i`.
    fn seq_msg(i: u32) -> [u8; 3] {
        [0xB0, (i >> 7 & 0x7F) as u8, (i & 0x7F) as u8]
    }

    #[test]
    fn routing() {
        let sh = Shared::new();
        sh.set_maps(&[
            map([0xB0, 7], Target::Vol(1), 0.0, 1.0),
            map([0x90, 60], Target::Active(1), 0.0, 1.0),
        ]);
        // Note on (mapped or not) and note off reach tracks and the mapping thread.
        assert!(sh.from_audio([0x90, 60, 100]));
        assert!(sh.from_audio([0x91, 61, 100]));
        assert!(sh.from_audio([0x80, 60, 0]));
        // Mapped CC: mapping thread only. Same CC on another channel or controller: both.
        assert!(!sh.from_audio([0xB0, 7, 64]));
        assert!(sh.from_audio([0xB1, 7, 64]));
        assert!(sh.from_audio([0xB0, 8, 64]));
        // Program change that is not mapped: both.
        assert!(sh.from_audio([0xC0, 5, 0]));
        // Pitch bend, pressure: tracks only.
        assert!(sh.from_audio([0xE0, 0, 64]));
        assert!(sh.from_audio([0xD3, 10, 0]));
        assert!(sh.from_audio([0xA0, 60, 5]));
        // System messages: nowhere.
        assert!(!sh.from_audio([0xF8, 0, 0]));
        assert!(!sh.from_audio([0xF0, 1, 2]));
        let got: Vec<[u8; 3]> = ring(&sh);
        assert_eq!(
            got,
            vec![
                [0x90, 60, 100],
                [0x91, 61, 100],
                [0x80, 60, 0],
                [0xB0, 7, 64],
                [0xB1, 7, 64],
                [0xB0, 8, 64],
                [0xC0, 5, 0]
            ]
        );
    }

    #[test]
    fn mapped_cc_is_held_back_while_maps_are_locked() {
        let sh = Shared::new();
        sh.set_maps(&[map([0xB0, 7], Target::Vol(1), 0.0, 1.0)]);
        // The audio thread never touches the lock, so a held one changes nothing.
        let w = sh.maps.write();
        assert!(!sh.from_audio([0xB0, 7, 1]));
        assert!(sh.from_audio([0xB0, 8, 1]));
        drop(w);
        let r = sh.maps.read();
        assert!(!sh.from_audio([0xB0, 7, 1]));
        drop(r);
    }

    #[test]
    fn cc_keys_follow_the_maps() {
        let sh = Shared::new();
        // Every channel and controller, at both ends of a word.
        let keys = [[0xB0, 0], [0xB0, 63], [0xB0, 64], [0xB0, 127], [0xBF, 0], [0xBF, 127]];
        let maps: Vec<Map> = keys.iter().map(|&k| map(k, Target::Vol(1), 0.0, 1.0)).collect();
        sh.set_maps(&maps);
        for st in 0xB0..=0xBF {
            for d1 in 0..=127 {
                assert_eq!(sh.from_audio([st, d1, 1]), !keys.contains(&[st, d1]), "{st:#x} {d1}");
            }
        }
        // A controller above 127 from a file maps nothing, and does not alias channel 2.
        sh.set_maps(&[map([0xB0, 200], Target::Vol(1), 0.0, 1.0)]);
        assert!(sh.from_audio([0xB1, 72, 1]));
        assert!(sh.from_audio([0xB0, 7, 1]));
        // Notes never hold anything back; an emptied list frees every key.
        sh.set_maps(&[map([0x90, 7], Target::Vol(1), 0.0, 1.0)]);
        assert!(sh.from_audio([0x90, 7, 1]));
        sh.set_maps(&[]);
        assert!(sh.held_back.iter().all(|w| w.load(Ordering::Relaxed) == 0));
    }

    #[test]
    fn mapped_programs_are_held_back_by_channel_and_number() {
        let sh = Shared::new();
        let keys = [[0xC0, 0], [0xC0, 127], [0xC1, 5], [0xCF, 127]];
        let maps: Vec<Map> = keys.iter().map(|&k| map(k, Target::Vol(1), 0.0, 1.0)).collect();
        sh.set_maps(&maps);
        for st in 0xC0..=0xCF {
            for d1 in 0..=127 {
                assert_eq!(sh.from_audio([st, d1, 0]), !keys.contains(&[st, d1]), "{st:#x} {d1}");
                // The controller of the same number and channel is another key.
                assert!(sh.from_audio([st - 0x10, d1, 1]));
            }
        }
    }

    #[test]
    fn full_ring_drops_the_newest() {
        let sh = Shared::new();
        for i in 0..2000u32 {
            sh.from_audio(seq_msg(i));
        }
        let got = ring(&sh);
        assert_eq!(got.len(), RING_CAP);
        assert!(got.iter().zip(0..).all(|(&m, i)| m == seq_msg(i)));
    }

    #[test]
    fn busy_producer_drops_instead_of_waiting() {
        let sh = Shared::new();
        let held = sh.tx.lock();
        // Another callback holds the producer: the message is dropped, the call returns.
        assert!(sh.from_audio([0x90, 60, 100]));
        drop(held);
        assert!(sh.from_audio([0x90, 61, 100]));
        assert_eq!(ring(&sh), vec![[0x90, 61, 100]]);
    }

    #[test]
    fn messages_from_another_thread_reach_the_ui_in_order() {
        let sh = Shared::new();
        spawn(sh.clone(), EngineHandle::new());
        let n = 3000u32;
        let producer = sh.clone();
        std::thread::spawn(move || {
            for i in 0..n {
                producer.from_audio(seq_msg(i));
            }
        })
        .join()
        .unwrap();
        // The ring may drop when the mapping thread falls behind, never reorder. Done when
        // nothing new came for 200 ms.
        let mut got = Vec::new();
        let (t0, mut last) = (Instant::now(), Instant::now());
        while last.elapsed() < Duration::from_millis(200) && t0.elapsed() < Duration::from_secs(10) {
            let new = sh.take_ui();
            if !new.is_empty() {
                last = Instant::now();
            }
            got.extend(new);
            std::thread::sleep(Duration::from_millis(5));
        }
        let seqs: Vec<u32> = got.iter().map(|m| u32::from(m[1]) << 7 | u32::from(m[2])).collect();
        assert!(seqs.len() >= RING_CAP, "{}", seqs.len());
        assert!(seqs.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(seqs[..RING_CAP], (0..RING_CAP as u32).collect::<Vec<_>>()[..]);
    }

    #[test]
    fn parked_thread_wakes_on_a_push() {
        let sh = Shared::new();
        // A park timeout far above the bound below: only the unpark can wake it in time.
        start(&sh, EngineHandle::new(), Duration::from_secs(30))
            .unwrap()
            .unwrap();
        let t = Instant::now();
        while sh.waker.get().is_none() && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(1));
        }
        for i in 0..3 {
            // Long enough for the thread to drain and park again.
            std::thread::sleep(Duration::from_millis(50));
            let t = Instant::now();
            sh.from_audio([0xB0, 7, i]);
            while sh.ui_queue.lock().is_empty() && t.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_micros(200));
            }
            assert_eq!(sh.take_ui(), vec![[0xB0, 7, i]], "woken after {:?}", t.elapsed());
        }
    }

    #[test]
    fn thread_ends_with_the_last_owner() {
        let sh = Shared::new();
        let h = start(&sh, EngineHandle::new(), Duration::from_millis(10))
            .unwrap()
            .unwrap();
        sh.from_audio([0x90, 60, 100]);
        assert!(start(&sh, EngineHandle::new(), Duration::from_millis(10)).is_none());
        drop(sh);
        let t = Instant::now();
        while !h.is_finished() && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(h.is_finished());
        h.join().unwrap();
    }

    #[test]
    fn thread_collects_in_order_and_skips_zero_toggles() {
        let sh = Shared::new();
        sh.set_maps(&[
            map([0xB0, 7], Target::Active(1), 0.0, 1.0),
            map([0xB0, 7], Target::Vol(2), 0.0, 1.0),
            map([0xB1, 7], Target::Vol(3), 0.0, 1.0),
            map([0xB0, 7], Target::Send(3, 1), 0.0, 1.0),
        ]);
        let mut found = Vec::new();
        sh.collect(0xB0, 7, 64, &mut found);
        let t: Vec<Target> = found.iter().map(|m| m.target).collect();
        assert_eq!(t, vec![Target::Active(1), Target::Vol(2), Target::Send(3, 1)]);
        sh.collect(0xB0, 7, 0, &mut found);
        let t: Vec<Target> = found.iter().map(|m| m.target).collect();
        assert_eq!(t, vec![Target::Vol(2), Target::Send(3, 1)]);
        // A program change always presses, and only its own program and channel.
        sh.set_maps(&[
            map([0xC0, 0], Target::Active(1), 0.0, 1.0),
            map([0xC0, 1], Target::Solo(1), 0.0, 1.0),
            map([0xC1, 0], Target::Solo(2), 0.0, 1.0),
            map([0xB0, 0], Target::Solo(3), 0.0, 1.0),
        ]);
        sh.collect(0xC0, 0, 0, &mut found);
        let t: Vec<Target> = found.iter().map(|m| m.target).collect();
        assert_eq!(t, vec![Target::Active(1)]);
    }

    #[test]
    fn ui_queue_is_capped() {
        let sh = Shared::new();
        for i in 0..UI_QUEUE_CAP + 10 {
            sh.push_ui([0x90, (i % 128) as u8, (i / 128) as u8]);
        }
        let q = sh.take_ui();
        assert_eq!(q.len(), UI_QUEUE_CAP);
        assert_eq!(q[0], [0x90, 10, 0]);
        assert!(sh.take_ui().is_empty());
    }

    #[test]
    fn learnable() {
        assert!(is_learnable(0xB0, 0));
        assert!(is_learnable(0x9F, 1));
        assert!(!is_learnable(0x90, 0));
        assert!(!is_learnable(0x80, 64));
        assert!(is_learnable(0xC0, 0));
        assert!(!is_learnable(0xD0, 0));
        assert!(!is_learnable(0xE0, 64));
    }

    fn track() -> Strip {
        let mut s = Strip::new(Kind::Track, "Mic", 0, 2);
        s.id = 1;
        s.plugins.push(PluginDesc::builtin("builtin:limiter", "Limiter"));
        s
    }

    #[test]
    fn vol_cc() {
        let mut s = track();
        let m = map([0xB0, 7], Target::Vol(1), 0.0, 1.0);
        assert_eq!(apply_to_strip(&mut s, &m, 0xB0, 127), Applied::Strip);
        assert!(close(s.vol, 6.0));
        apply_to_strip(&mut s, &m, 0xB0, 0);
        assert_eq!(s.vol, -70.0);
        // max = 0.85 puts the top of the controller at 0 dB.
        let m = map([0xB0, 7], Target::Vol(1), 0.0, 0.85);
        apply_to_strip(&mut s, &m, 0xB0, 127);
        assert!(close(s.vol, 0.0));
        // max = 0.24 puts the top of the controller at -36 dB.
        let m = map([0xB0, 7], Target::Vol(1), 0.0, 0.24);
        apply_to_strip(&mut s, &m, 0xB0, 127);
        assert!(close(s.vol, -36.0));
        // min > max inverts.
        let m = map([0xB0, 7], Target::Vol(1), 1.0, 0.0);
        apply_to_strip(&mut s, &m, 0xB0, 0);
        assert!(close(s.vol, 6.0));
        apply_to_strip(&mut s, &m, 0xB0, 127);
        assert_eq!(s.vol, -70.0);
        // min = max = 0.42 gives -24 dB whatever the value.
        let m = map([0xB0, 7], Target::Vol(1), 0.42, 0.42);
        apply_to_strip(&mut s, &m, 0xB0, 3);
        assert!(close(s.vol, -24.0));
    }

    #[test]
    fn pan_cc() {
        let mut s = track();
        let m = map([0xB0, 10], Target::Pan(1), 0.0, 1.0);
        apply_to_strip(&mut s, &m, 0xB0, 0);
        assert!(close(s.pan, -1.0));
        apply_to_strip(&mut s, &m, 0xB0, 127);
        assert!(close(s.pan, 1.0));
        apply_to_strip(&mut s, &m, 0xB0, 64);
        assert!(close(s.pan, 2.0 * 64.0 / 127.0 - 1.0));
        let m = map([0xB0, 10], Target::Pan(1), 0.25, 0.75);
        apply_to_strip(&mut s, &m, 0xB0, 0);
        assert!(close(s.pan, -0.5));
        apply_to_strip(&mut s, &m, 0xB0, 127);
        assert!(close(s.pan, 0.5));
    }

    #[test]
    fn send_cc() {
        let mut s = track();
        let m = map([0xB0, 7], Target::Send(1, 1), 0.0, 1.0);
        assert_eq!(apply_to_strip(&mut s, &m, 0xB0, 127), Applied::Strip);
        assert!(close(s.sends[1], 0.0));
        assert_eq!(s.sends[0], -70.0);
        apply_to_strip(&mut s, &m, 0xB0, 0);
        assert_eq!(s.sends[1], -70.0);
        let bad = map([0xB0, 7], Target::Send(1, 2), 0.0, 1.0);
        assert_eq!(apply_to_strip(&mut s, &bad, 0xB0, 127), Applied::Nothing);
    }

    #[test]
    fn note_toggles() {
        let mut s = track();
        let vol = map([0x90, 60], Target::Vol(1), 0.0, 1.0);
        assert_eq!(apply_to_strip(&mut s, &vol, 0x90, 1), Applied::Strip);
        assert_eq!(s.vol, -70.0);
        apply_to_strip(&mut s, &vol, 0x90, 127);
        assert_eq!(s.vol, 0.0);
        s.vol = -12.0;
        apply_to_strip(&mut s, &vol, 0x90, 5);
        assert_eq!(s.vol, -70.0);

        let send = map([0x90, 61], Target::Send(1, 0), 0.0, 1.0);
        apply_to_strip(&mut s, &send, 0x90, 100);
        assert_eq!(s.sends[0], 0.0);
        apply_to_strip(&mut s, &send, 0x90, 100);
        assert_eq!(s.sends[0], -70.0);

        s.pan = 0.7;
        let pan = map([0x90, 62], Target::Pan(1), 0.0, 1.0);
        apply_to_strip(&mut s, &pan, 0x90, 100);
        assert_eq!(s.pan, 0.0);

        // Note off and velocity 0 do nothing.
        assert_eq!(apply_to_strip(&mut s, &vol, 0x90, 0), Applied::Nothing);
        assert_eq!(apply_to_strip(&mut s, &vol, 0x80, 64), Applied::Nothing);
        assert_eq!(s.vol, -70.0);
        assert_eq!(apply_to_strip(&mut s, &vol, 0xE0, 64), Applied::Nothing);
    }

    #[test]
    fn program_change_presses_like_a_note() {
        let targets = [
            Target::Vol(1),
            Target::Pan(1),
            Target::Send(1, 0),
            Target::Active(1),
            Target::Solo(1),
            Target::DevOn(1, 0),
        ];
        let (mut note, mut program) = (track(), track());
        (note.pan, program.pan) = (0.7, 0.7);
        for _ in 0..3 {
            for t in targets {
                let before = program.clone();
                let a = apply_to_strip(&mut note, &map([0x90, 0], t, 0.2, 0.8), 0x90, 100);
                let b = apply_to_strip(&mut program, &map([0xC0, 0], t, 0.2, 0.8), 0xC0, 0);
                assert_eq!(a, b);
                assert_eq!(note, program);
                assert!(program != before || t == Target::Pan(1), "{t:?}");
            }
        }
        assert_eq!((program.vol, program.pan, program.active), (DB_OFF, 0.0, false));
    }

    #[test]
    fn switch_toggles() {
        let mut s = track();
        let act = map([0xB0, 1], Target::Active(1), 0.0, 1.0);
        assert_eq!(apply_to_strip(&mut s, &act, 0xB0, 0), Applied::Nothing);
        assert!(s.active);
        assert_eq!(apply_to_strip(&mut s, &act, 0xB0, 1), Applied::Strip);
        assert!(!s.active);
        apply_to_strip(&mut s, &act, 0x90, 64);
        assert!(s.active);
        // The Master has no activator: a map from a file cannot switch it off.
        let mut m = Strip::new(Kind::Master, "M", 0, 0);
        assert_eq!(apply_to_strip(&mut m, &act, 0xB0, 1), Applied::Nothing);
        assert!(m.active);

        let solo = map([0xB0, 2], Target::Solo(1), 0.0, 1.0);
        apply_to_strip(&mut s, &solo, 0xB0, 127);
        assert!(s.solo);
        apply_to_strip(&mut s, &solo, 0xB0, 127);
        assert!(!s.solo);

        let dev = map([0x90, 3], Target::DevOn(1, 0), 0.0, 1.0);
        assert_eq!(apply_to_strip(&mut s, &dev, 0x90, 10), Applied::Device(0));
        assert!(!s.plugins[0].enabled);
        assert_eq!(apply_to_strip(&mut s, &dev, 0xB0, 0), Applied::Nothing);
        assert!(!s.plugins[0].enabled);
        apply_to_strip(&mut s, &dev, 0xB0, 9);
        assert!(s.plugins[0].enabled);
        let bad = map([0x90, 3], Target::DevOn(1, 1), 0.0, 1.0);
        assert_eq!(apply_to_strip(&mut s, &bad, 0x90, 10), Applied::Nothing);
    }

    #[test]
    fn solo_exceptions() {
        let solo = map([0x90, 2], Target::Solo(1), 0.0, 1.0);
        let mut m = Strip::new(Kind::Master, "Main", 0, 0);
        m.solo = true;
        assert_eq!(apply_to_strip(&mut m, &solo, 0x90, 1), Applied::Strip);
        assert!(!m.solo);
        apply_to_strip(&mut m, &solo, 0x90, 1);
        assert!(!m.solo);
        let mut r = Strip::new(Kind::Return, "Return", 0, 0);
        assert_eq!(apply_to_strip(&mut r, &solo, 0x90, 1), Applied::Nothing);
        assert!(!r.solo);
        let mut g = Strip::new(Kind::Group, "Group", 0, 0);
        apply_to_strip(&mut g, &solo, 0x90, 1);
        assert!(g.solo);
    }

    #[test]
    fn note_names() {
        assert_eq!(note_name(0), "C-2");
        assert_eq!(note_name(60), "C3");
        assert_eq!(note_name(61), "C#3");
        assert_eq!(note_name(127), "G8");
        assert_eq!(note_name(23), "B-1");
    }

    #[test]
    fn texts() {
        assert_eq!(msg_text([144, 60]), "Note C3 ch1");
        assert_eq!(msg_text([0x8F, 61]), "Note C#3 ch16");
        assert_eq!(msg_text([176, 7]), "CC 7 ch1");
        assert_eq!(msg_text([177, 10]), "CC 10 ch2");
        assert_eq!(overlay_text([144, 60]), "N60");
        assert_eq!(overlay_text([176, 7]), "CC7");
        assert_eq!(msg_text([0xC0, 0]), "Program 0 ch1");
        assert_eq!(msg_text([0xCF, 127]), "Program 127 ch16");
        assert_eq!(overlay_text([0xC0, 5]), "PC5");

        assert_eq!(target_text(Target::Vol(1), "Mic", "", ""), "Mic Volume");
        assert_eq!(target_text(Target::Pan(1), "Mic", "", ""), "Mic Pan");
        assert_eq!(target_text(Target::Send(1, 0), "Mic", "Reverb", ""), "Mic Send A");
        assert_eq!(target_text(Target::Send(1, 1), "Mic", "", ""), "Mic Send B");
        assert_eq!(
            target_text(Target::Active(1), "Microphone", "", ""),
            "Microphone Track Activator"
        );
        assert_eq!(target_text(Target::Solo(1), "Mic", "", ""), "Mic Solo");
        assert_eq!(target_text(Target::DevOn(1, 0), "Mic", "", "Limiter"), "Mic Limiter On");
        assert_eq!(target_text(Target::DevOn(1, 4), "Mic", "", ""), "Mic Device On");

        let strips = vec![track()];
        assert_eq!(target_name(Target::Vol(9), &strips), "(deleted)");
        assert_eq!(target_name(Target::DevOn(1, 0), &strips), "Mic Limiter On");
        assert_eq!(target_name(Target::DevOn(1, 1), &strips), "Mic Device On");
        assert_eq!(target_name(Target::Send(1, 1), &strips), "Mic Send B");

        assert_eq!(
            mapped_text([144, 60], "Microphone Track Activator"),
            "Mapped Note C3 ch1 to Microphone Track Activator"
        );
        assert_eq!(
            received_text([176, 7]),
            "Received CC 7 ch1. Click a control first, then press it again."
        );
        assert_eq!(row_text([176, 7], "Mic Volume"), "CC 7 ch1 to Mic Volume");
        assert_eq!(
            hover_text("Mic Volume", None),
            "Mic Volume\nClick, then press a button on your controller"
        );
        assert_eq!(
            hover_text("Mic Volume", Some([176, 7])),
            "Mic Volume (mapped to CC 7 ch1)\nRight-click to remove"
        );
    }

    #[test]
    fn range() {
        assert!(has_range(&map([176, 7], Target::Vol(1), 0.0, 1.0)));
        assert!(has_range(&map([177, 7], Target::Pan(1), 0.0, 1.0)));
        assert!(has_range(&map([176, 7], Target::Send(1, 0), 0.0, 1.0)));
        assert!(!has_range(&map([144, 7], Target::Vol(1), 0.0, 1.0)));
        assert!(!has_range(&map([0xC0, 7], Target::Vol(1), 0.0, 1.0)));
        assert!(!has_range(&map([176, 7], Target::Active(1), 0.0, 1.0)));
        assert_eq!(range_db_text(Target::Vol(1), 1.0), "6.0 dB");
        assert_eq!(range_db_text(Target::Vol(1), 0.85), "0.0 dB");
        assert_eq!(range_db_text(Target::Vol(1), 0.0), "-inf dB");
        assert_eq!(range_db_text(Target::Send(1, 0), 1.0), "0.0 dB");
        assert_eq!(range_db_text(Target::Vol(1), 0.62), "-12.0 dB");
    }

    #[test]
    fn thread_forwards_every_note_and_cc_to_the_ui() {
        let sh = Shared::new();
        // Strip 1 does not exist in the empty engine: the mapping is ignored there.
        sh.set_maps(&[map([0xB0, 7], Target::Vol(1), 0.0, 1.0)]);
        spawn(sh.clone(), EngineHandle::new());
        let sent = [[0xB0, 7, 64], [0x90, 60, 100], [0x80, 60, 0], [0xE0, 0, 64]];
        for m in sent {
            sh.from_audio(m);
        }
        sh.map_mode.store(true, Ordering::Relaxed);
        sh.from_audio([0xB0, 7, 1]);
        let mut got = Vec::new();
        for _ in 0..200 {
            got.extend(sh.take_ui());
            if got.len() >= 4 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(got, vec![[0xB0, 7, 64], [0x90, 60, 100], [0x80, 60, 0], [0xB0, 7, 1]]);
    }
    #[test]
    fn cc_scaling_never_passes_the_control_tops() {
        let mut s = track();
        apply_to_strip(&mut s, &map([0xB0, 7], Target::Vol(1), 0.132, 1.0), 0xB0, 127);
        assert!(s.vol <= crate::model::VOL_MAX, "{}", s.vol);
        apply_to_strip(&mut s, &map([0xB0, 7], Target::Send(1, 0), 0.132, 1.0), 0xB0, 127);
        assert!(s.sends[0] <= crate::model::SEND_MAX, "{}", s.sends[0]);
        // Ranges a file can hold: out of 0..=1, reversed, NaN, infinite.
        let (nan, inf) = (f32::NAN, f32::INFINITY);
        for (min, max) in [
            (100.0, 100.0),
            (-5.0, 2.0),
            (1.0, 0.0),
            (nan, nan),
            (-inf, inf),
            (inf, -inf),
        ] {
            for d2 in 0..=127 {
                for t in [Target::Vol(1), Target::Pan(1), Target::Send(1, 0)] {
                    apply_to_strip(&mut s, &map([0xB0, 7], t, min, max), 0xB0, d2);
                }
                let ok = (-70.0..=crate::model::VOL_MAX).contains(&s.vol)
                    && (-1.0..=1.0).contains(&s.pan)
                    && (-70.0..=crate::model::SEND_MAX).contains(&s.sends[0]);
                assert!(ok, "{min} {max} {d2}: {} {} {}", s.vol, s.pan, s.sends[0]);
            }
        }
    }
}
