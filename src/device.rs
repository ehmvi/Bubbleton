//! A hosted device: a built-in effect, VST2, VST3 or CLAP plugin. One `Arc<Device>` is
//! shared by the UI (panel, editor, state) and the engine (audio thread).
//!
//! Threading contract, the same for every implementation of [`Processor`]:
//! - `process`, `process_with_sidechain`, `is_busy` and `midi` are called on the audio thread only.
//! - `params` and `editor_open` are also read there and must be lock-free.
//! - Everything else is called from non-realtime threads (UI thread, loader thread).
//! - `prepare` is only called while the device is not being processed: before it is handed to
//!   the engine, or while the caller holds the engine lock.
//! - All methods take `&self`. State that the audio thread changes sits behind a
//!   `parking_lot::Mutex` inside the implementation; the audio thread locks it (it is
//!   uncontended except during `prepare` and short state reads), so there is no `unsafe`
//!   sharing. Parameters are atomics.
//! - Plugin implementations move their non-realtime calls to the plugin thread
//!   (`plugin::host_thread`), so callers may call from any non-realtime thread.
use crate::model::{ChainDesc, PluginDesc};
use crate::util::AtomicF32;
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// One parameter of a built-in device, in its own unit (dB, ms, %, -1..1, 0/1).
pub struct Param {
    pub name: &'static str,
    /// "dB", "ms", "%", "s", "Hz", "bal", "on", "fmt" or "rate". Decides the control and the text.
    pub unit: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub value: AtomicF32,
    pub(crate) edited: AtomicBool,
}

impl Param {
    pub const fn new(name: &'static str, unit: &'static str, min: f32, max: f32, default: f32) -> Param {
        Param {
            name,
            unit,
            min,
            max,
            default,
            value: AtomicF32::new(default),
            edited: AtomicBool::new(false),
        }
    }
    pub fn get(&self) -> f32 {
        self.value.get()
    }
    /// Stores `v` clamped to `min..=max`. A NaN or infinite value (a damaged session or preset)
    /// stores the default instead: NaN would pass through `clamp` and silence the whole mix.
    pub fn set(&self, v: f32) {
        let v = if v.is_finite() { v } else { self.default };
        let v = v.clamp(self.min, self.max);
        if self.get() != v {
            self.value.set(v);
            self.edited.store(true, Ordering::Release);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevKind {
    Eq,
    Leveler,
    Limiter,
    Utility,
    Gate,
    Voice,
    Tuner,
    IrLoader,
    IrCapture,
    Vst2,
    Vst3,
    Clap,
}

/// How a device is doing. Only a plugin in a process of its own is ever not `Running`.
#[derive(Clone, Debug, PartialEq)]
pub enum Health {
    Running,
    /// Its plugin takes long to load. The device is bypassed until then.
    Loading,
    /// Its plugin ended, as described, and is being started again.
    Restarting(String),
    /// Its plugin ended again. The device stays bypassed until [`Processor::reload`].
    Crashed(String),
    /// Sound still passes, but the rest of the plugin does not react.
    NotAnswering,
}

impl Health {
    /// What to tell the user, if anything.
    pub fn trouble(&self) -> Option<String> {
        match self {
            Health::Running | Health::Loading => None,
            Health::Restarting(how) => Some(format!("{how}, starting it again")),
            Health::Crashed(how) => Some(how.clone()),
            Health::NotAnswering => Some("does not respond, but its sound goes on".into()),
        }
    }
}

pub trait Processor: Send + Sync {
    /// Sets the sample rate and the largest block `process` will be given, and resets the
    /// audio state. See the module docs for when this may be called.
    fn prepare(&self, sr: f64, max_block: usize);
    /// Audio thread. Processes one block in place. `l.len() == r.len() <= max_block`.
    fn process(&self, l: &mut [f32], r: &mut [f32]);
    /// Audio thread. A resolved key has the same frame count as the main input.
    fn process_with_sidechain(&self, l: &mut [f32], r: &mut [f32], _sc: Option<(&[f32], &[f32])>) {
        self.process(l, r);
    }
    /// Audio thread. Learning and capture need process calls even on a silent strip.
    fn is_busy(&self) -> bool {
        false
    }
    /// Whether this device accepts an external detector input.
    fn has_sidechain(&self) -> bool {
        false
    }
    /// Non-realtime. Activate or deactivate a plugin's auxiliary input bus.
    fn set_sidechain_active(&self, _active: bool) {}
    /// Delay added to the main input, for sidechain alignment at graph build time.
    fn latency_samples(&self) -> usize {
        0
    }
    /// Audio thread. MIDI for the block that the next `process` call handles. All events are
    /// taken at sample offset 0. At most 256 events.
    fn midi(&self, _events: &[[u8; 3]]) {}
    /// Built-in parameters in panel order. Empty for plugins.
    fn params(&self) -> &[Param] {
        &[]
    }
    /// State bytes as stored (hex-encoded) in `PluginDesc::state`.
    fn state(&self) -> Vec<u8>;
    fn set_state(&self, bytes: &[u8]);
    fn has_editor(&self) -> bool {
        false
    }
    /// Opens the editor window, or raises it if it is already open.
    fn open_editor(&self) {}
    fn close_editor(&self) {}
    fn editor_open(&self) -> bool {
        false
    }
    /// Makes sound of its own from MIDI, instead of changing its input.
    fn is_instrument(&self) -> bool {
        false
    }
    fn health(&self) -> Health {
        Health::Running
    }
    /// How the plugin ended, once, after it was started again and runs.
    fn take_restart(&self) -> Option<String> {
        None
    }
    /// How the plugin ended when it runs again, until [`Processor::dismiss_crash`].
    fn past_crash(&self) -> Option<String> {
        None
    }
    fn dismiss_crash(&self) {}
    /// What the user should know about this plugin: its trouble, or a crash it came back from.
    fn warning(&self) -> Option<String> {
        let past = || self.past_crash().map(|how| format!("{how} and was started again"));
        self.health().trouble().or_else(past)
    }
    /// Starts a plugin again that crashed or does not answer, with its last known state.
    fn reload(&self) {}
    /// For built-in panels that need access beyond the parameter list.
    fn as_any(&self) -> &dyn Any;
}

/// Match a key to a plugin sub-block when the host splits oversized input.
pub(crate) fn sidechain_block<'a>(
    sc: Option<(&'a [f32], &'a [f32])>,
    off: usize,
    n: usize,
) -> Option<(&'a [f32], &'a [f32])> {
    let (l, r) = sc?;
    Some((l.get(off..off + n)?, r.get(off..off + n)?))
}

/// NaN or infinite samples a device put out. The engine removes them before anything reads them.
#[derive(Default)]
pub struct InvalidAudio {
    /// Blocks that held such samples. Written by the audio thread.
    pub blocks: AtomicU64,
    /// The user was told once, and is not told again for this instance.
    told: AtomicBool,
}

pub struct Device {
    pub path: String,
    pub cid: String,
    pub name: String,
    pub kind: DevKind,
    /// "Device on". When false the engine skips `midi` and `process` and passes audio through.
    /// The UI keeps it equal to `PluginDesc::enabled`; the MIDI thread may toggle it directly.
    pub enabled: AtomicBool,
    /// Cumulative time in audio processing, sampled by the Performance Monitor.
    pub busy_ns: AtomicU64,
    pub invalid: InvalidAudio,
    pub imp: Box<dyn Processor>,
}

pub type DeviceRef = Arc<Device>;

impl Device {
    pub fn is_on(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }
    pub fn set_on(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed)
    }
}

/// The live side of one `PluginDesc` of a strip, at the same index as the description.
pub enum Live {
    /// The device could not be loaded. The description is kept and saved unchanged. The text
    /// is the load error.
    Missing(String),
    /// Switched off. The description retains the state for the next load.
    Unloaded,
    Dev(DeviceRef),
    /// One entry per chain, one entry per device of the chain (`None` = missing or unloaded).
    /// A chain never holds a rack at runtime; a rack description inside a chain is `None`.
    Rack(Vec<Vec<Option<DeviceRef>>>),
}

/// Result of a plugin module load, before it is wrapped in a [`Device`].
pub struct Loaded {
    /// Display name reported by the plugin (VST2 effect name, VST3 class name). May be empty;
    /// the caller then keeps the name it has.
    pub name: String,
    /// VST3 class id or CLAP descriptor id, otherwise empty.
    pub cid: String,
    pub imp: Box<dyn Processor>,
}

/// True for a device Bubbleton makes itself. Anything else is a plugin file, whose load may
/// take as long as the plugin likes, so it never runs on the UI thread.
pub fn is_builtin(path: &str) -> bool {
    path.starts_with("builtin:")
}

/// A CLAP module or bundle, matched without slicing inside a UTF-8 character.
pub fn is_clap_path(path: &str) -> bool {
    path.as_bytes()
        .last_chunk::<5>()
        .is_some_and(|s| s.eq_ignore_ascii_case(b".clap"))
}

/// True when `path` ends in ".vst3" in any letter case. Compared as bytes: slicing the string
/// five bytes from its end would panic inside a multi-byte character ("Größe.so").
pub fn is_vst3_path(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 5 && b[b.len() - 5..].eq_ignore_ascii_case(b".vst3")
}

fn plugin_kind(path: &str) -> DevKind {
    if is_clap_path(path) {
        DevKind::Clap
    } else if is_vst3_path(path) {
        DevKind::Vst3
    } else {
        DevKind::Vst2
    }
}

/// Creates a built-in or hosted plugin, preserving the saved name when present.
/// VST and built-ins restore state before prepare. CLAP restores it after
/// activation. Rack descriptions must be handled by the chain loader.
pub fn load(desc: &PluginDesc, sr: f64, max_block: usize) -> Result<DeviceRef, String> {
    use crate::model::hex_decode;
    let path = desc.path.as_str();
    #[cfg(test)]
    let slow_test = path.strip_prefix(slow::PREFIX).map(slow::load);
    #[cfg(not(test))]
    let slow_test: Option<Result<(DevKind, Loaded), String>> = None;
    let (kind, loaded) = if let Some(test) = slow_test {
        test?
    } else if is_builtin(path) {
        let (kind, imp) = crate::builtin::create(path).ok_or_else(|| format!("Could not load {path}"))?;
        (
            kind,
            Loaded {
                name: String::new(),
                cid: String::new(),
                imp,
            },
        )
    } else {
        let kind = plugin_kind(path);
        #[cfg(target_os = "linux")]
        if crate::plugin::isolated::enabled() {
            return crate::plugin::isolated::load(desc, kind, sr, max_block);
        }
        let loaded = match kind {
            DevKind::Clap => crate::plugin::clap::load(path, &desc.cid)?,
            DevKind::Vst3 => crate::plugin::vst3::load(path, &desc.cid)?,
            _ => crate::plugin::vst2::load(path)?,
        };
        (kind, loaded)
    };
    let dev = Device {
        path: desc.path.clone(),
        cid: if loaded.cid.is_empty() {
            desc.cid.clone()
        } else {
            loaded.cid
        },
        name: if desc.name.is_empty() {
            loaded.name
        } else {
            desc.name.clone()
        },
        kind,
        enabled: AtomicBool::new(desc.enabled),
        busy_ns: AtomicU64::new(0),
        invalid: InvalidAudio::default(),
        imp: loaded.imp,
    };
    // CLAP restores the saved stream after activation at the actual engine rate.
    if kind == DevKind::Clap {
        dev.imp.prepare(sr, max_block);
    }
    if !desc.state.is_empty() {
        dev.imp.set_state(&hex_decode(&desc.state));
    }
    if kind != DevKind::Clap {
        dev.imp.prepare(sr, max_block);
    }
    Ok(Arc::new(dev))
}

/// Loads every device of a strip's chain, racks included. Never fails: a device that cannot be
/// loaded becomes `Live::Missing` (or `None` inside a rack) and `"<name>: <error>"` is pushed
/// to `errors`.
pub fn load_chain(descs: &[PluginDesc], sr: f64, max_block: usize, errors: &mut Vec<String>) -> Vec<Live> {
    load_slots(descs, None, sr, max_block, errors)
}

/// A disabled device or enclosing container needs no live instance.
pub fn should_load(strip_active: bool, dev_enabled: bool, rack_enabled: bool, chain_active: bool) -> bool {
    strip_active && dev_enabled && rack_enabled && chain_active
}

/// Load only active devices, preserving the indices of unloaded devices and rack chains.
pub fn load_chain_active(
    descs: &[PluginDesc],
    strip_active: bool,
    sr: f64,
    max_block: usize,
    errors: &mut Vec<String>,
) -> Vec<Live> {
    load_slots(descs, Some(strip_active), sr, max_block, errors)
}

/// Load a strip with its activation state.
pub use load_chain_active as load_chain_for_strip;

/// [`load_chain_active`] for the built-in devices only: plugin slots stay empty
/// (`Live::Unloaded`, or `None` in a rack) for the loader thread to fill.
pub fn load_builtins_active(
    descs: &[PluginDesc],
    strip_active: bool,
    sr: f64,
    max_block: usize,
    errors: &mut Vec<String>,
) -> Vec<Live> {
    load_slots_where(
        descs,
        Some(strip_active),
        &|d| is_builtin(&d.path),
        sr,
        max_block,
        errors,
    )
}

/// True when a chain holds a plugin (not a built-in) that should be running, racks included.
pub fn wants_plugin(descs: &[PluginDesc], strip_active: bool) -> bool {
    descs.iter().any(|d| match &d.chains {
        Some(chains) => chains.iter().any(|c| {
            c.plugins.iter().any(|p| {
                !p.is_rack() && !is_builtin(&p.path) && should_load(strip_active, p.enabled, d.enabled, c.active)
            })
        }),
        None => !is_builtin(&d.path) && should_load(strip_active, d.enabled, true, true),
    })
}

fn load_slots(
    descs: &[PluginDesc],
    strip_active: Option<bool>,
    sr: f64,
    max_block: usize,
    errors: &mut Vec<String>,
) -> Vec<Live> {
    load_slots_where(descs, strip_active, &|_| true, sr, max_block, errors)
}

fn load_slots_where(
    descs: &[PluginDesc],
    strip_active: Option<bool>,
    now: &dyn Fn(&PluginDesc) -> bool,
    sr: f64,
    max_block: usize,
    errors: &mut Vec<String>,
) -> Vec<Live> {
    let wanted = |d: &PluginDesc, rack, chain| {
        now(d) && strip_active.is_none_or(|active| should_load(active, d.enabled, rack, chain))
    };
    let one = |d: &PluginDesc, errors: &mut Vec<String>| match load(d, sr, max_block) {
        Ok(dev) => Ok(dev),
        Err(e) => {
            errors.push(format!("{}: {}", d.name, e));
            Err(e)
        }
    };
    descs
        .iter()
        .map(|d| match &d.chains {
            Some(chains) => Live::Rack(
                chains
                    .iter()
                    .map(|c: &ChainDesc| {
                        c.plugins
                            .iter()
                            .map(|p| {
                                if p.is_rack() || !wanted(p, d.enabled, c.active) {
                                    None
                                } else {
                                    one(p, errors).ok()
                                }
                            })
                            .collect()
                    })
                    .collect(),
            ),
            None if !wanted(d, true, true) => Live::Unloaded,
            None => match one(d, errors) {
                Ok(dev) => Live::Dev(dev),
                Err(e) => Live::Missing(e),
            },
        })
        .collect()
}

/// Copies the current state of every live device into its description (`state` as lower-case
/// hex). `descs` and `live` are parallel. Missing and unloaded devices keep their stored state.
pub fn sync_states(descs: &mut [PluginDesc], live: &[Live]) {
    for (d, dev) in pairs(descs, live) {
        d.state = crate::model::hex_encode(&dev.imp.state());
    }
}

/// Every live device of a chain with the description it belongs to, devices inside racks
/// included, in the order [`sync_states`] visits them.
pub(crate) fn pairs<'a>(descs: &'a mut [PluginDesc], live: &'a [Live]) -> Vec<(&'a mut PluginDesc, &'a DeviceRef)> {
    let mut v = Vec::new();
    for (d, l) in descs.iter_mut().zip(live) {
        match l {
            Live::Missing(_) | Live::Unloaded => {}
            Live::Dev(dev) => v.push((d, dev)),
            Live::Rack(chains) => {
                let Some(cd) = d.chains.as_mut() else { continue };
                for (c, devs) in cd.iter_mut().zip(chains) {
                    for (p, dev) in c.plugins.iter_mut().zip(devs) {
                        if let Some(dev) = dev {
                            v.push((p, dev));
                        }
                    }
                }
            }
        }
    }
    v
}

/// [`sync_states`] for several chains, waiting at most `timeout` in all: the states are read
/// on a helper thread (a plugin's state call goes through the plugin thread, which a plugin
/// can keep busy for ever). Devices that have not answered in time keep their stored state;
/// their names are returned. The helper thread is left behind if it is stuck.
pub fn sync_states_until(chains: Vec<(&mut [PluginDesc], &[Live])>, timeout: std::time::Duration) -> Vec<String> {
    use crate::model::hex_encode;
    let mut slots: Vec<(&mut PluginDesc, &DeviceRef)> = chains.into_iter().flat_map(|(d, l)| pairs(d, l)).collect();
    let devs: Vec<DeviceRef> = slots.iter().map(|(_, d)| Arc::clone(d)).collect();
    let mut got = vec![false; slots.len()];
    let (tx, rx) = crossbeam_channel::unbounded();
    let reader = std::thread::Builder::new().name("save states".into()).spawn(move || {
        for (i, d) in devs.iter().enumerate() {
            if tx.send((i, d.imp.state())).is_err() {
                break;
            }
        }
    });
    if reader.is_ok() {
        let deadline = std::time::Instant::now() + timeout;
        // Ends when every state came (the sender is gone) or at the deadline.
        while let Ok((i, s)) = rx.recv_deadline(deadline) {
            slots[i].0.state = hex_encode(&s);
            got[i] = true;
        }
    }
    slots
        .iter()
        .zip(got)
        .filter(|(_, g)| !g)
        .map(|((_, d), _)| d.name.clone())
        .collect()
}

/// Calls `f` for every live device of a chain, devices inside racks included.
pub fn for_each(live: &[Live], f: &mut dyn FnMut(&DeviceRef)) {
    for l in live {
        match l {
            Live::Missing(_) | Live::Unloaded => {}
            Live::Dev(d) => f(d),
            Live::Rack(chains) => chains.iter().flatten().flatten().for_each(&mut *f),
        }
    }
}

/// The first plugin of a chain that is in trouble: its name and what happened.
pub fn trouble(live: &[Live]) -> Option<(String, String)> {
    let mut found = None;
    for_each(live, &mut |d| {
        if found.is_none() {
            found = d.imp.health().trouble().map(|what| (d.name.clone(), what));
        }
    });
    found
}

/// The first plugin of a chain with a [`Processor::warning`], and the warning.
pub fn warning(live: &[Live]) -> Option<(String, String)> {
    let mut found = None;
    for_each(live, &mut |d| {
        if found.is_none() {
            found = d.imp.warning().map(|what| (d.name.clone(), what));
        }
    });
    found
}

/// The first device of a chain that put out invalid audio and was not named by an earlier call.
pub fn newly_invalid(live: &[Live]) -> Option<String> {
    let mut found = None;
    for_each(live, &mut |d| {
        if found.is_none()
            && d.invalid.blocks.load(Ordering::Relaxed) > 0
            && !d.invalid.told.swap(true, Ordering::Relaxed)
        {
            found = Some(d.name.clone());
        }
    });
    found
}

/// The first plugin of a chain that was started again since the last call, and how it ended.
#[cfg(target_os = "linux")]
pub fn restarted(live: &[Live]) -> Option<(String, String)> {
    let mut found = None;
    for_each(live, &mut |d| {
        if found.is_none() {
            found = d.imp.take_restart().map(|how| (d.name.clone(), how));
        }
    });
    found
}

/// Closes every open editor of a chain.
pub fn close_editors(live: &[Live]) {
    for_each(live, &mut |d| d.imp.close_editor());
}

/// A test plugin whose load waits while a test holds it, so a test can show that a load
/// does not run on the thread that asked for it. Its path is [`slow::path`].
#[cfg(test)]
pub(crate) mod slow {
    use super::{DevKind, Loaded};
    use std::sync::{Condvar, Mutex};
    use std::time::{Duration, Instant};

    pub(crate) const PREFIX: &str = "test:slow:";
    /// Long enough to show a load that waited, short enough that a failing test ends.
    pub(crate) const LIMIT: Duration = Duration::from_secs(3);
    static HELD: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static RELEASED: Condvar = Condvar::new();
    static STARTED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// Loads of `path(key)` wait while this lives (at most [`LIMIT`]).
    pub(crate) struct Hold(String);

    /// Holds the loads of `key`. Each test uses its own key: tests run in parallel.
    pub(crate) fn hold(key: &str) -> Hold {
        HELD.lock().unwrap_or_else(|e| e.into_inner()).push(key.to_string());
        Hold(key.to_string())
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = held.iter().position(|k| *k == self.0) {
                held.remove(i);
            }
            RELEASED.notify_all();
        }
    }

    /// The path of the slow plugin `key`. A key ending in "-fail" fails after its wait.
    pub(crate) fn path(key: &str) -> String {
        format!("{PREFIX}{key}")
    }

    /// Whether a load of `key` has begun, on any thread.
    pub(crate) fn started(key: &str) -> bool {
        STARTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|k| k == key)
    }

    pub(super) fn load(key: &str) -> Result<(DevKind, Loaded), String> {
        STARTED.lock().unwrap_or_else(|e| e.into_inner()).push(key.to_string());
        let end = Instant::now() + LIMIT;
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        while held.iter().any(|k| k == key) && Instant::now() < end {
            held = RELEASED
                .wait_timeout(held, Duration::from_millis(20))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        drop(held);
        if key.ends_with("-fail") {
            return Err("Not a plugin".into());
        }
        let (_, imp) = crate::builtin::create(crate::model::BUILTIN_UTILITY).ok_or("no utility")?;
        let loaded = Loaded {
            name: "Slow".into(),
            cid: String::new(),
            imp,
        };
        Ok((DevKind::Clap, loaded))
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;
    use crate::model::BUILTIN_GATE;

    #[test]
    fn unloaded_slots_keep_state_and_never_report_load_errors() {
        let mut off = PluginDesc::builtin("builtin:unknown", "Off");
        off.enabled = false;
        off.state = "abcd".into();
        let on = PluginDesc::builtin(BUILTIN_GATE, "Gate");
        let mut rack = PluginDesc::rack();
        let chains = rack.chains.as_mut().unwrap();
        chains[0].plugins = vec![off.clone(), on.clone()];
        chains.push(chains[0].clone());
        chains[1].active = false;
        let mut descs = [off, on, rack];
        for (strip, rack) in [(true, true), (true, false), (false, true)] {
            descs[2].enabled = rack;
            let mut errors = Vec::new();
            let live = load_chain_for_strip(&descs, strip, 48000.0, 64, &mut errors);
            assert!(errors.is_empty());
            assert!(matches!(live[0], Live::Unloaded));
            assert_eq!(matches!(live[1], Live::Dev(_)), strip);
            let Live::Rack(cs) = &live[2] else { panic!() };
            assert!(cs[0][0].is_none() && cs[1].iter().all(Option::is_none));
            assert_eq!(cs[0][1].is_some(), strip && rack);
            let mut count = 0;
            for_each(&live, &mut |_| count += 1);
            assert_eq!(count, usize::from(strip) + usize::from(strip && rack));
            sync_states(&mut descs, &live);
            assert_eq!(descs[0].state, "abcd");
            assert_eq!(descs[2].chains.as_ref().unwrap()[0].plugins[0].state, "abcd");
        }
    }

    #[test]
    fn vst3_suffix_is_found_without_slicing_characters() {
        assert!(is_vst3_path("/a/Comp.vst3"));
        assert!(is_vst3_path("/a/Comp.VST3"));
        assert!(!is_vst3_path("/a/Comp.so"));
        assert!(!is_vst3_path("vst3"));
        // Five bytes from the end falls inside a multi-byte character in each of these.
        for p in ["/a/Größe.so", "/a/Reverb€.so", "/a/リバーブ.so", "€", ""] {
            assert!(!is_vst3_path(p), "{p}");
        }
        assert!(is_vst3_path("/a/リバーブ.vst3"));
    }

    #[test]
    fn odd_plugin_names_fail_to_load_without_a_panic() {
        let mut d = crate::model::PluginDesc::builtin(crate::model::BUILTIN_UTILITY, "x");
        d.path = "/no/such/Größe.so".into();
        assert!(super::load(&d, 48000.0, 64).is_err());
    }
}
