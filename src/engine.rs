//! The mixer engine. Spec: `engine` (routing, ramps, sends, solo, meters, LUFS, CPU
//! load, MIDI tracks) and `fx-dynamics-rack` section 2.5 (device slots and racks).
//!
//! One `Engine` sits in a `parking_lot::Mutex` shared by the audio callback and the
//! non-realtime threads. The audio callback locks it for the whole callback. The UI thread
//! locks it briefly for [`Engine::install`] and [`Engine::sync`]; the MIDI thread for
//! [`Engine::apply_map`]. Everything that allocates is done outside the lock.
use crate::device::DeviceRef;
use crate::dsp::gain::{FADER_UNITY, db_to_lin, fader_db, pan_gains, ramp};
use crate::model::{DB_OFF, Input, Kind, Map, Out, SEND_MAX, Target, VOL_MAX};
use crate::util::AtomicF32;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const SILENCE: f32 = 3.2e-5;

fn park_limit(sr: f64, enabled: bool) -> u64 {
    if enabled { (sr * 30.0) as u64 } else { u64::MAX }
}

fn above_silence(l: &[f32], r: &[f32]) -> bool {
    l.iter().chain(r).any(|x| x.abs() > SILENCE)
}

/// Lock-free meter cells of one strip, written by the engine and read by the UI. The cells
/// belong to the UI strip (`ui::Channel::meter`) and survive engine rebuilds.
pub struct Meter {
    /// Post-fader peak (linear, >= 0) since the UI last took it. Engine: `raise`. UI: `swap(0.0)`.
    pub peak: [AtomicF32; 2],
    /// Short-term loudness in LUFS, `f32::NEG_INFINITY` when silent or just rebuilt.
    pub lufs: AtomicF32,
    /// True while the running strip has parked its devices.
    pub parked: AtomicBool,
}

impl Default for Meter {
    fn default() -> Self {
        Meter {
            peak: [AtomicF32::new(0.0), AtomicF32::new(0.0)],
            lufs: AtomicF32::new(f32::NEG_INFINITY),
            parked: AtomicBool::new(false),
        }
    }
}

/// Where a strip's `Input` / `Out::Ext` channels are found in the flat channel lists given to
/// [`Engine::process`]: device channel k is flat channel `off + k` when `k < n`, otherwise it
/// does not exist (reads give silence, writes are dropped). The main device is `off = 0`.
/// A device that is not connected has `n = 0`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ports {
    pub off: usize,
    pub n: usize,
}

/// One device slot of a strip chain, at the same index as the strip's `PluginDesc`.
#[derive(Clone)]
pub enum Slot {
    /// A device that could not be loaded. Keeps the indices of `Target::DevOn` aligned.
    Empty,
    /// Runs when `Device::is_on()`.
    Dev(DeviceRef),
    /// The source remains an ordering dependency even when the device is unloaded.
    Sidechain {
        dev: Option<DeviceRef>,
        source: u32,
    },
    Rack {
        enabled: bool,
        chains: Vec<Chain>,
    },
}

/// One device inside a parallel rack chain.
#[derive(Clone)]
pub struct RackSlot {
    pub dev: Option<DeviceRef>,
    pub sidechain: Option<u32>,
}

impl RackSlot {
    /// Whether this slot currently processes audio.
    pub fn is_on(&self) -> bool {
        self.dev.as_ref().is_some_and(|d| d.is_on())
    }
}

#[derive(Clone)]
pub struct Chain {
    /// dB; the engine converts with `dsp::gain::db_to_lin`, capped at `model::VOL_MAX`.
    pub vol: f32,
    pub pan: f32,
    pub active: bool,
    pub devs: Vec<RackSlot>,
}

/// Everything the engine needs to know about one strip. Built by the UI from its model.
pub struct StripCfg {
    pub id: u32,
    pub kind: Kind,
    /// Group id or 0. Only honoured if a Group with that id comes earlier in the list.
    pub parent: u32,
    pub input: Input,
    pub in_ports: Ports,
    pub out: Out,
    pub out_ports: Ports,
    /// dB.
    pub vol: f32,
    pub pan: f32,
    /// dB, one per return.
    pub sends: Vec<f32>,
    pub active: bool,
    pub solo: bool,
    pub pre: bool,
    /// `Some(channel)` for a MIDI track (0 = all, 1..=16).
    pub midi: Option<u8>,
    pub slots: Vec<Slot>,
    pub meter: Arc<Meter>,
}

/// The handles the rest of the program keeps.
#[derive(Clone)]
pub struct EngineHandle {
    pub engine: Arc<Mutex<Engine>>,
    /// Smoothed CPU load, 1.0 = the whole block time is used. Written by the audio thread.
    pub cpu: Arc<AtomicF32>,
    /// Session option, read without locking at the start of each audio callback.
    pub park: Arc<AtomicBool>,
}

impl EngineHandle {
    pub fn new() -> EngineHandle {
        let cpu = Arc::new(AtomicF32::new(0.0));
        let engine = Engine::new(cpu.clone());
        EngineHandle {
            park: engine.park.clone(),
            engine: Arc::new(Mutex::new(engine)),
            cpu,
        }
    }

    /// Rebuild (structural change): builds outside the lock, installs, drops the old list
    /// after unlocking. Every strip fades in from silence over its first block.
    pub fn rebuild(&self, cfgs: Vec<StripCfg>, sr: f64, max_block: usize) {
        let built = Engine::build(cfgs, sr, max_block);
        let old = self.engine.lock().install(built);
        drop(old);
    }

    /// [`EngineHandle::rebuild`] that waits at most `timeout` for the engine lock (the audio
    /// callback holds it while devices process, so a device stuck in `process` would hold it
    /// for ever). False, and nothing changed, when the lock did not come in time.
    pub fn try_rebuild(&self, cfgs: Vec<StripCfg>, sr: f64, max_block: usize, timeout: std::time::Duration) -> bool {
        let built = Engine::build(cfgs, sr, max_block);
        let Some(mut e) = self.engine.try_lock_for(timeout) else {
            return false;
        };
        let old = e.install(built);
        drop(e);
        drop(old);
        true
    }

    /// Parameter sync. Returns false if the strip list does not match the installed one
    /// (different length, ids or slot shapes); the caller then does a rebuild.
    pub fn sync(&self, cfgs: &[StripCfg]) -> bool {
        self.engine.lock().sync(cfgs)
    }
}

impl Default for EngineHandle {
    fn default() -> Self {
        Self::new()
    }
}

/// A strip list ready to be installed: buffers allocated, K-weighting filters computed.
/// Opaque outside this module.
pub struct Built {
    strips: Vec<RtStrip>,
    // Stored separately so all sources can be borrowed while a strip runs in place.
    taps: Vec<Taps>,
    order: Vec<usize>,
    has_sidechains: bool,
    /// Index of the first Return or Master strip; `None` = no return section, so silence.
    first_ret: Option<usize>,
    /// Ids of the returns, in send order: send k of a strip feeds the return `ret_ids[k]`.
    ret_ids: Vec<u32>,
    sr: f64,
    max_block: usize,
}

pub struct Engine {
    b: Built,
    any_solo: bool,
    // A MIDI rack toggle changes the bypass flag before UI sync sees it.
    routing_dirty: bool,
    cpu: Arc<AtomicF32>,
    park: Arc<AtomicBool>,
}

/// The most MIDI events handed to a chain per block (engine.md 2.9).
const MAX_EVENTS: usize = 256;

/// Rack chain, audio-thread view. Buffers hold `max_block` frames.
struct RtChain {
    /// dB.
    vol: f32,
    pan: f32,
    active: bool,
    /// Precomputed linear `[left, right]` gain when active (`stereo_gain(vol, pan)`).
    gain_lin: [f32; 2],
    devs: Vec<RtDevice>,
    l: Vec<f32>,
    r: Vec<f32>,
    /// Gains applied at the end of the previous block (ramp state).
    prev: [f32; 2],
}

impl RtChain {
    /// The gains the chain ramps to.
    fn target(&self) -> [f32; 2] {
        if self.active { self.gain_lin } else { [0.0; 2] }
    }

    /// Whether both chains hold the same device object somewhere.
    fn shares_device(&self, o: &RtChain) -> bool {
        self.devs.iter().filter_map(|d| d.slot.dev.as_ref()).any(|a| {
            o.devs
                .iter()
                .filter_map(|d| d.slot.dev.as_ref())
                .any(|b| Arc::ptr_eq(a, b))
        })
    }
}

#[derive(Clone, Copy)]
struct SidechainRef {
    src: usize,
    delay: usize,
    pre_device: bool,
}

#[derive(Default)]
struct History {
    l: Vec<f32>,
    r: Vec<f32>,
}

impl History {
    fn reserve(&mut self, len: usize) {
        if self.l.len() < len {
            self.l.resize(len, 0.0);
            self.r.resize(len, 0.0);
        }
    }

    fn append(&mut self, l: &[f32], r: &[f32], signal: bool) {
        if self.l.is_empty() {
            return;
        }
        let n = l.len();
        let start = self.l.len() - n;
        for (buf, input) in [(&mut self.l, l), (&mut self.r, r)] {
            buf.copy_within(n.., 0);
            if signal {
                buf[start..].copy_from_slice(input);
            } else {
                buf[start..].fill(0.0);
            }
        }
    }

    fn read(&self, delay: usize, n: usize) -> (&[f32], &[f32]) {
        let end = self.l.len() - delay;
        (&self.l[end - n..end], &self.r[end - n..end])
    }
}

#[derive(Default)]
struct Taps {
    pre: History,
    post: History,
}

struct RtDevice {
    slot: RackSlot,
    key: Option<SidechainRef>,
    latency: usize,
    enabled: bool,
    editor: bool,
}

impl RtDevice {
    fn new(slot: RackSlot, own: usize, ids: &[u32]) -> Self {
        let key = slot.sidechain.and_then(|id| {
            let src = if id == 0 {
                own
            } else {
                ids.iter().position(|&x| x == id)?
            };
            Some(SidechainRef {
                src,
                pre_device: src == own,
                delay: 0,
            })
        });
        if let Some(dev) = &slot.dev {
            dev.imp.set_sidechain_active(key.is_some());
        }
        let latency = slot
            .dev
            .as_ref()
            .filter(|d| d.is_on())
            .map_or(0, |d| d.imp.latency_samples());
        Self {
            enabled: slot.is_on(),
            editor: false,
            slot,
            key,
            latency,
        }
    }

    fn wake(&mut self) -> bool {
        let enabled = self.slot.is_on();
        let changed = self.enabled != enabled;
        self.enabled = enabled;
        let Some(dev) = self.slot.dev.as_ref().filter(|_| enabled) else {
            return changed;
        };
        let editor = dev.imp.editor_open();
        let opened = self.editor != editor;
        self.editor = editor;
        changed
            || opened
            || dev.imp.is_busy()
            || dev
                .imp
                .params()
                .iter()
                .any(|p| p.edited.load(Ordering::Relaxed) && p.edited.swap(false, Ordering::Acquire))
    }

    fn same(&self, dev: Option<&DeviceRef>, source: Option<u32>) -> bool {
        self.slot.sidechain == source
            && match (&self.slot.dev, dev) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    Arc::ptr_eq(a, b) && self.latency == if b.is_on() { b.imp.latency_samples() } else { 0 }
                }
                _ => false,
            }
    }

    fn active(&self) -> Option<&DeviceRef> {
        self.slot.dev.as_ref().filter(|d| d.is_on())
    }

    fn run(&self, l: &mut [f32], r: &mut [f32], taps: &[Taps]) {
        let Some(dev) = self.active() else { return };
        let sc = self.key.map(|k| {
            let tap = &taps[k.src];
            let history = if k.pre_device { &tap.pre } else { &tap.post };
            history.read(k.delay, l.len())
        });
        let start = std::time::Instant::now();
        dev.imp.process_with_sidechain(l, r, sc);
        dev.busy_ns
            .fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        // Both sides, whatever the first gave. The input was finite: this device made them.
        if remove_nonfinite(l) | remove_nonfinite(r) {
            dev.invalid.blocks.fetch_add(1, Ordering::Relaxed);
        }
    }
}

enum RtSlot {
    Dev(RtDevice),
    Rack { enabled: bool, chains: Vec<RtChain> },
}

/// One strip, audio-thread view. Buffers hold `max_block` frames.
struct RtStrip {
    id: u32,
    kind: Kind,
    parent_id: u32,
    /// Index of the parent Group, valid only if it comes earlier in the track section.
    parent: Option<usize>,
    input: Input,
    in_ports: Ports,
    out: Out,
    out_ports: Ports,
    /// dB.
    vol: f32,
    pan: f32,
    /// Precomputed linear `[left, right]` fader gain (`stereo_gain(vol, pan)`).
    fader_lin: [f32; 2],
    /// dB, one per return.
    sends: Vec<f32>,
    /// Precomputed linear send gains, parallel to `sends`.
    send_lin: Vec<f32>,
    /// Current linear send gains (ramp state), parallel to `sends`.
    cur_send: Vec<f32>,
    active: bool,
    solo: bool,
    /// `solo` for a Track or Group, false otherwise.
    eff_solo: bool,
    /// Audible while some solo is on: own solo, a soloed ancestor or a soloed descendant.
    solo_audible: bool,
    pre: bool,
    midi: Option<u8>,
    slots: Vec<RtSlot>,
    meter: Arc<Meter>,
    l: Vec<f32>,
    r: Vec<f32>,
    /// True during a sub-block once non-silent audio has been written into `l`/`r`.
    has_signal: bool,
    /// Consecutive frames with quiet chain input and output, even when parking is disabled.
    silent_samples: u64,
    /// Current fader gains L/R (ramp state).
    cur: [f32; 2],
    lufs: crate::dsp::lufs::Lufs,
    /// Notes the chain received a note-on for and no note-off yet, one bit per note, per MIDI
    /// channel.
    held: [u128; 16],
    /// Note-offs owed to the chain (switch-off, channel change), same layout as `held`.
    release: [u128; 16],
    /// Channels owed a sustain-off, one bit per channel.
    pedal_off: u16,
    /// `active` as of the previous sub-block, to find the MIDI switch-off edge.
    was_active: bool,
}

/// Linear gain of a level of `db`, capped at the control's top `max`. Levels reach the
/// engine from files, MIDI maps and the UI unchecked, and a huge or non-finite one must not
/// become an infinite or NaN gain: NaN reads as off.
#[inline]
fn level_gain(db: f32, max: f32) -> f32 {
    if db.is_nan() { 0.0 } else { db_to_lin(db.min(max)) }
}

/// Linear send gain of a send level in dB (see [`level_gain`]).
#[inline]
fn send_gain(db: f32) -> f32 {
    level_gain(db, SEND_MAX)
}

/// Linear `[left, right]` gain of a fader or rack chain (see [`level_gain`]); a NaN pan
/// reads as centre.
#[inline]
fn stereo_gain(vol: f32, pan: f32) -> [f32; 2] {
    let v = level_gain(vol, VOL_MAX);
    let (gl, gr) = pan_gains(if pan.is_nan() { 0.0 } else { pan });
    [gl * v, gr * v]
}

impl RtStrip {
    fn new(c: StripCfg, sr: f64, max_block: usize, own: usize, ids: &[u32]) -> RtStrip {
        let device = |dev, sidechain| RtSlot::Dev(RtDevice::new(RackSlot { dev, sidechain }, own, ids));
        let slots = c
            .slots
            .into_iter()
            .map(|s| match s {
                Slot::Empty => device(None, None),
                Slot::Dev(d) => device(Some(d), None),
                Slot::Sidechain { dev, source } => device(dev, Some(source)),
                Slot::Rack { enabled, chains } => RtSlot::Rack {
                    enabled,
                    chains: chains
                        .into_iter()
                        .map(|ch| RtChain {
                            gain_lin: stereo_gain(ch.vol, ch.pan),
                            vol: ch.vol,
                            pan: ch.pan,
                            active: ch.active,
                            devs: ch.devs.into_iter().map(|d| RtDevice::new(d, own, ids)).collect(),
                            l: vec![0.0; max_block],
                            r: vec![0.0; max_block],
                            prev: [0.0; 2],
                        })
                        .collect(),
                },
            })
            .collect();
        let fader_lin = stereo_gain(c.vol, c.pan);
        let send_lin = c.sends.iter().map(|&db| send_gain(db)).collect();
        RtStrip {
            id: c.id,
            kind: c.kind,
            parent_id: c.parent,
            parent: None,
            input: c.input,
            in_ports: c.in_ports,
            out: c.out,
            out_ports: c.out_ports,
            vol: c.vol,
            pan: c.pan,
            fader_lin,
            cur_send: vec![0.0; c.sends.len()],
            send_lin,
            sends: c.sends,
            active: c.active,
            solo: c.solo,
            eff_solo: false,
            solo_audible: false,
            pre: c.pre,
            midi: c.midi,
            slots,
            meter: c.meter,
            l: vec![0.0; max_block],
            r: vec![0.0; max_block],
            has_signal: false,
            silent_samples: 0,
            cur: [0.0; 2],
            lufs: crate::dsp::lufs::Lufs::new(sr),
            held: [0; 16],
            release: [0; 16],
            pedal_off: 0,
            was_active: c.active,
        }
    }

    /// Each parallel chain starts at the same offset. The longest audible path
    /// sets the latency for the next serial device.
    fn walk_devices(&mut self, mut visit: impl FnMut(&mut RtDevice, usize)) -> usize {
        let mut pre: usize = 0;
        for slot in &mut self.slots {
            match slot {
                RtSlot::Dev(d) => {
                    visit(d, pre);
                    pre = pre.saturating_add(d.latency);
                }
                RtSlot::Rack { enabled, chains } => {
                    let mut end = pre;
                    for c in chains {
                        let mut offset = pre;
                        for d in &mut c.devs {
                            visit(d, offset);
                            offset = offset.saturating_add(d.latency);
                        }
                        if *enabled && c.active {
                            end = end.max(offset);
                        }
                    }
                    pre = end;
                }
            }
        }
        pre
    }

    /// The pre-device tap is only read locally. A post-device tap remains
    /// readable by later strips and by earlier strips in the next sub-block.
    fn process_devices(&mut self, idx: usize, taps: &mut [Taps], m: usize, alive: bool, midi: bool, limit: u64) {
        let (l, r) = (&mut self.l[..m], &mut self.r[..m]);
        if alive && self.has_signal {
            // Before the pre-device tap, so that sidechain keys are finite too.
            remove_nonfinite(l);
            remove_nonfinite(r);
        }
        let mut active = midi || (self.has_signal && above_silence(l, r)) || chain_busy(&mut self.slots);
        // Verify the output through the block that completes the quiet interval. A late
        // echo in that block starts a fresh interval. Any new activity wakes us immediately.
        let can_park = limit != u64::MAX;
        let run = alive && (!can_park || active || self.silent_samples < limit);
        // Keep both delay histories advancing even when passing quiet input through dry.
        taps[idx].pre.append(l, r, run && self.has_signal);
        if run && has_active_slots(&self.slots) {
            if !self.has_signal {
                l.fill(0.0);
                r.fill(0.0);
            }
            run_slots(&mut self.slots, l, r, taps);
            self.has_signal = true;
            active = active || above_silence(l, r);
        }
        taps[idx].post.append(l, r, run && self.has_signal);
        self.silent_samples = if active || !alive {
            0
        } else if run {
            self.silent_samples.saturating_add(m as u64)
        } else {
            self.silent_samples
        };
        self.meter
            .parked
            .store(alive && can_park && self.silent_samples >= limit, Ordering::Relaxed);
    }

    /// Takes over the running state of the same strip in the previous list (see
    /// [`Engine::install`]). Allocation-free: only fixed-size values are copied.
    fn carry_state(&mut self, o: &RtStrip, same_rate: bool, rets: &[u32], old_rets: &[u32]) {
        self.cur = o.cur;
        // Send k feeds return k; its ramp state follows the Return's id, so that it survives
        // a reorder of the Returns.
        for (c, id) in self.cur_send.iter_mut().zip(rets) {
            let old = old_rets.iter().position(|x| x == id);
            *c = old.and_then(|k| o.cur_send.get(k)).copied().unwrap_or(0.0);
        }
        if same_rate {
            // Only a chain that actually ran owns the evidence of quiet output.
            if self.active == o.active && self.same_chain(o) {
                self.silent_samples = o.silent_samples;
            }
            self.lufs.clone_from(&o.lufs);
        } else {
            self.lufs.reset();
            self.meter.lufs.set(f32::NEG_INFINITY);
        }
        self.held = o.held;
        self.release = o.release;
        self.pedal_off = o.pedal_off;
        self.was_active = o.was_active;
        // A rebuild can change the MIDI channel too.
        let midi = self.midi;
        self.midi = o.midi;
        self.set_midi(midi);
        // Slot indices shift when devices are added or moved, so a rack's ramp state goes to
        // the rack that shares a device with it, and a chain's to the chain of that rack
        // that shares one. A rack or chain without such a match is new (or holds no device)
        // and starts at its own target rather than ramping from another one's gains.
        for slot in self.slots.iter_mut() {
            let RtSlot::Rack { chains, .. } = slot else { continue };
            let old = o.slots.iter().find_map(|b| match b {
                RtSlot::Rack { chains: y, .. } if chains.iter().any(|c| y.iter().any(|p| c.shares_device(p))) => {
                    Some(y)
                }
                _ => None,
            });
            for c in chains.iter_mut() {
                c.prev = match old.and_then(|y| y.iter().find(|p| c.shares_device(p))) {
                    Some(p) => p.prev,
                    None => c.target(),
                };
            }
        }
    }

    fn same_chain(&self, old: &Self) -> bool {
        let same = |a: &RtDevice, b: &RtDevice| a.enabled == b.enabled && a.same(b.slot.dev.as_ref(), b.slot.sidechain);
        self.slots.len() == old.slots.len()
            && self.slots.iter().zip(&old.slots).all(|(a, b)| match (a, b) {
                (RtSlot::Dev(a), RtSlot::Dev(b)) => same(a, b),
                (RtSlot::Rack { enabled: e, chains: a }, RtSlot::Rack { enabled: f, chains: b }) => {
                    e == f
                        && a.len() == b.len()
                        && a.iter().zip(b).all(|(x, y)| {
                            x.active == y.active
                                && x.gain_lin == y.gain_lin
                                && x.devs.len() == y.devs.len()
                                && x.devs.iter().zip(&y.devs).all(|(a, b)| same(a, b))
                        })
                }
                _ => false,
            })
    }

    /// Exact compare with 0, as specified: a strip is processed while anything still sounds.
    #[inline]
    fn alive(&self) -> bool {
        self.active || self.cur[0] != 0.0 || self.cur[1] != 0.0 || self.cur_send.iter().any(|&g| g != 0.0)
    }

    /// Same id, kind, send count and slot shapes (the same device objects at the same places).
    fn same_shape(&self, c: &StripCfg, routed: bool) -> bool {
        self.id == c.id
            && self.kind == c.kind
            && self.parent_id == c.parent
            && self.sends.len() == c.sends.len()
            && self.slots.len() == c.slots.len()
            && self.slots.iter().zip(&c.slots).all(|(a, b)| match (a, b) {
                (RtSlot::Dev(x), Slot::Empty) => x.same(None, None),
                (RtSlot::Dev(x), Slot::Dev(y)) => x.same(Some(y), None),
                (RtSlot::Dev(x), Slot::Sidechain { dev, source }) => x.same(dev.as_ref(), Some(*source)),
                (RtSlot::Rack { chains: a, enabled: e }, Slot::Rack { chains: b, enabled: f }) => {
                    (!routed || e == f)
                        && a.len() == b.len()
                        && a.iter().zip(b).all(|(x, y)| {
                            (!routed || x.active == y.active)
                                && x.devs.len() == y.devs.len()
                                && x.devs
                                    .iter()
                                    .zip(&y.devs)
                                    .all(|(p, q)| p.same(q.dev.as_ref(), q.sidechain))
                        })
                }
                _ => false,
            })
    }

    fn copy_params(&mut self, c: &StripCfg) {
        self.input = c.input;
        self.in_ports = c.in_ports;
        self.out = c.out;
        self.out_ports = c.out_ports;
        if self.vol != c.vol || self.pan != c.pan {
            self.vol = c.vol;
            self.pan = c.pan;
            self.fader_lin = stereo_gain(c.vol, c.pan);
        }
        for ((dst, lin), &src) in self.sends.iter_mut().zip(&mut self.send_lin).zip(&c.sends) {
            if *dst != src {
                *dst = src;
                *lin = send_gain(src);
            }
        }
        if self.active != c.active {
            self.silent_samples = 0;
        }
        self.active = c.active;
        self.solo = c.solo;
        self.pre = c.pre;
        self.set_midi(c.midi);
        for (a, b) in self.slots.iter_mut().zip(&c.slots) {
            if let (RtSlot::Rack { enabled, chains }, Slot::Rack { enabled: e, chains: cs }) = (a, b) {
                if *enabled != *e {
                    self.silent_samples = 0;
                }
                *enabled = *e;
                for (x, y) in chains.iter_mut().zip(cs) {
                    if x.active != y.active || x.vol != y.vol || x.pan != y.pan {
                        self.silent_samples = 0;
                        x.vol = y.vol;
                        x.pan = y.pan;
                        x.gain_lin = stereo_gain(y.vol, y.pan);
                    }
                    x.active = y.active;
                }
            }
        }
    }

    /// Strip input stage of an audio track: copies the chosen device channels into L/R.
    /// Returns true when at least one input channel was connected; when false, `l`/`r` are left
    /// untouched (callers treat `!has_signal` as silence and zero only before running slots).
    fn read_input(&mut self, ins: &[&[f32]], off: usize, m: usize) -> bool {
        let ports = self.in_ports;
        let (sl, sr) = match self.input {
            Input::None => return false,
            Input::Mono(k) => {
                let c = in_ch(ins, ports, k as usize, off, m);
                (c, c)
            }
            Input::Stereo(p) => {
                let k = 2 * p as usize;
                (in_ch(ins, ports, k, off, m), in_ch(ins, ports, k + 1, off, m))
            }
        };
        if sl.is_none() && sr.is_none() {
            return false;
        }
        let (l, r) = (&mut self.l[..m], &mut self.r[..m]);
        copy_or_zero(l, sl);
        copy_or_zero(r, sr);
        true
    }

    /// Fader + pan ramp towards `a`·gain, then peak meter and LUFS (engine.md 2.4, 2.7, 2.13).
    fn fader(&mut self, m: usize, a: f32) {
        let t = [self.fader_lin[0] * a, self.fader_lin[1] * a];
        if !self.has_signal || (t[0] == 0.0 && t[1] == 0.0 && self.cur[0] == 0.0 && self.cur[1] == 0.0) {
            self.cur = t;
            self.has_signal = false;
            if let Some(v) = self.lufs.process_silence(m) {
                self.meter.lufs.set(v);
            }
            return;
        }
        let (l, r) = (&mut self.l[..m], &mut self.r[..m]);
        let pl = ramp_and_peak(l, self.cur[0], t[0]);
        let pr = ramp_and_peak(r, self.cur[1], t[1]);
        self.cur = t;
        if pl > 0.0 {
            self.meter.peak[0].raise(pl);
        }
        if pr > 0.0 {
            self.meter.peak[1].raise(pr);
        }
        if let Some(v) = self.lufs.process(l, r) {
            self.meter.lufs.set(v);
        }
    }

    /// Sends of this strip into the returns whose `pre` flag equals `phase` (engine.md 2.5).
    fn sends(&mut self, rets: &mut [RtStrip], m: usize, a: f32, phase: bool) {
        let has_sig = self.has_signal;
        for (j, ret) in rets.iter_mut().enumerate() {
            if ret.pre != phase {
                continue;
            }
            let (Some(&lin), Some(cur)) = (self.send_lin.get(j), self.cur_send.get_mut(j)) else {
                continue;
            };
            let target = lin * a;
            let c0 = *cur;
            *cur = target;
            if !has_sig || (target == 0.0 && c0 == 0.0) {
                continue;
            }
            let (sl, sr) = (&self.l[..m], &self.r[..m]);
            let (dl, dr) = (&mut ret.l[..m], &mut ret.r[..m]);
            if c0 == target {
                if !ret.has_signal {
                    mul_copy(dl, sl, c0);
                    mul_copy(dr, sr, c0);
                    ret.has_signal = true;
                } else {
                    add_scaled(dl, sl, c0);
                    add_scaled(dr, sr, c0);
                }
            } else {
                let step = (target - c0) / m as f32;
                if !ret.has_signal {
                    for k in 0..m {
                        let g = c0 + k as f32 * step;
                        dl[k] = sl[k] * g;
                        dr[k] = sr[k] * g;
                    }
                    ret.has_signal = true;
                } else {
                    for k in 0..m {
                        let g = c0 + k as f32 * step;
                        dl[k] += sl[k] * g;
                        dr[k] += sr[k] * g;
                    }
                }
            }
        }
    }

    /// Adds this strip's L/R into `dst`'s buffers (unity).
    #[inline]
    fn add_into(&self, dst: &mut RtStrip, m: usize) {
        if !self.has_signal {
            return;
        }
        let (sl, sr) = (&self.l[..m], &self.r[..m]);
        let (dl, dr) = (&mut dst.l[..m], &mut dst.r[..m]);
        if !dst.has_signal {
            dl.copy_from_slice(sl);
            dr.copy_from_slice(sr);
            dst.has_signal = true;
        } else {
            add(dl, sl);
            add(dr, sr);
        }
    }

    /// `Out::Ext` into the flat device outputs (engine.md 2.11). Missing channels are dropped.
    fn write_ext(&self, outs: &mut [&mut [f32]], off: usize, m: usize) {
        if !self.has_signal {
            return;
        }
        let Out::Ext(dest) = self.out else { return };
        let (l, r) = (&self.l[..m], &self.r[..m]);
        match dest {
            Input::None => {}
            Input::Mono(k) => {
                if let Some(o) = out_ch(outs, self.out_ports, k as usize, off, m) {
                    for i in 0..m {
                        o[i] += (l[i] + r[i]) * 0.5;
                    }
                }
            }
            Input::Stereo(p) => {
                let k = 2 * p as usize;
                if let Some(o) = out_ch(outs, self.out_ports, k, off, m) {
                    add(o, l);
                }
                if let Some(o) = out_ch(outs, self.out_ports, k + 1, off, m) {
                    add(o, r);
                }
            }
        }
    }

    /// MIDI input stage. Delivers, in one list of at most `MAX_EVENTS`, the releases still owed
    /// (sustain-offs first, then note-offs) and, while the track is active, the `events` its
    /// channel filter lets through. Releases that do not fit wait for the next sub-block.
    /// Returns true for any delivery, including releases owed to an inactive track.
    fn midi_input(&mut self, events: &[[u8; 3]]) -> bool {
        let pass = channel_mask(self.midi);
        if self.was_active && !self.active {
            // Linux choice (ARCHITECTURE.md 2.4): the release list is sent once on the edge,
            // whatever the fader state.
            self.owe_release(u16::MAX);
            self.pedal_off |= pass;
        }
        let mut list = [[0u8; 3]; MAX_EVENTS];
        let mut n = 0;
        for c in 0..16u8 {
            if n < MAX_EVENTS && self.pedal_off & (1 << c) != 0 {
                list[n] = [0xB0 | c, 64, 0];
                n += 1;
                self.pedal_off &= !(1 << c);
            }
        }
        for c in 0..16u8 {
            let bits = &mut self.release[c as usize];
            while n < MAX_EVENTS && *bits != 0 {
                let note = bits.trailing_zeros() as u8;
                list[n] = [0x80 | c, note, 0];
                n += 1;
                *bits &= !(1u128 << note);
            }
        }
        if self.active {
            for e in events {
                if n == MAX_EVENTS {
                    break;
                }
                let c = (e[0] & 0x0F) as usize;
                if pass & (1 << c) == 0 {
                    continue;
                }
                // Only what the chain receives is held, so that only that is released.
                let note = e[1] & 0x7F;
                match e[0] & 0xF0 {
                    0x80 => self.held[c] &= !(1u128 << note),
                    0x90 if e[2] == 0 => self.held[c] &= !(1u128 << note),
                    0x90 => self.held[c] |= 1u128 << note,
                    _ => {}
                }
                list[n] = *e;
                n += 1;
            }
        }
        if n > 0 {
            deliver(&self.slots, &list[..n]);
        }
        n > 0
    }

    /// Moves the held notes of the channels in `channels` (bit c = MIDI channel c) to the
    /// release list.
    fn owe_release(&mut self, channels: u16) {
        for (c, (held, release)) in self.held.iter_mut().zip(&mut self.release).enumerate() {
            if channels & (1 << c) != 0 {
                *release |= *held;
                *held = 0;
            }
        }
    }

    /// Owes the chain a release for the channels a new MIDI filter `midi` no longer lets
    /// through: the chain would never see their note-offs.
    fn set_midi(&mut self, midi: Option<u8>) {
        let dropped = channel_mask(self.midi) & !channel_mask(midi);
        self.owe_release(dropped);
        self.pedal_off |= dropped;
        self.midi = midi;
    }
}

/// The MIDI channels (bit c = status low nibble c) a track's filter lets through: all for
/// channel 0, one for 1..=16, none for an audio track.
fn channel_mask(midi: Option<u8>) -> u16 {
    match midi {
        None => 0,
        Some(0) => u16::MAX,
        Some(ch) => 1u16.checked_shl(u32::from(ch) - 1).unwrap_or(0),
    }
}

/// Device channel `k` of `ports` at `off..off + m`, if it exists.
#[inline]
fn in_ch<'a>(ins: &[&'a [f32]], ports: Ports, k: usize, off: usize, m: usize) -> Option<&'a [f32]> {
    if k >= ports.n {
        return None;
    }
    ins.get(ports.off.checked_add(k)?)?.get(off..off.checked_add(m)?)
}

#[inline]
fn out_ch<'a>(outs: &'a mut [&mut [f32]], ports: Ports, k: usize, off: usize, m: usize) -> Option<&'a mut [f32]> {
    if k >= ports.n {
        return None;
    }
    outs.get_mut(ports.off.checked_add(k)?)?
        .get_mut(off..off.checked_add(m)?)
}

#[inline]
fn copy_or_zero(dst: &mut [f32], src: Option<&[f32]>) {
    match src {
        Some(s) if s.len() == dst.len() => dst.copy_from_slice(s),
        _ => dst.fill(0.0),
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn has_avx2_fma() -> bool {
    std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
}

#[inline]
fn add(dst: &mut [f32], src: &[f32]) {
    #[cfg(target_arch = "x86_64")]
    if has_avx2_fma() && dst.len() >= 8 {
        // SAFETY: AVX2 detected above; length bounded by min(dst, src).
        unsafe { add_avx2(dst, src) };
        return;
    }
    for (d, &s) in dst.iter_mut().zip(src) {
        *d += s;
    }
}

#[inline]
fn mul_copy(dst: &mut [f32], src: &[f32], g: f32) {
    #[cfg(target_arch = "x86_64")]
    if has_avx2_fma() && dst.len() >= 8 {
        // SAFETY: AVX2 detected above; length bounded by min(dst, src).
        unsafe { mul_copy_avx2(dst, src, g) };
        return;
    }
    for (d, &s) in dst.iter_mut().zip(src) {
        *d = s * g;
    }
}

#[inline]
fn add_scaled(dst: &mut [f32], src: &[f32], g: f32) {
    #[cfg(target_arch = "x86_64")]
    if has_avx2_fma() && dst.len() >= 8 {
        // SAFETY: AVX2+FMA detected above; length bounded by min(dst, src).
        unsafe { add_scaled_avx2(dst, src, g) };
        return;
    }
    for (d, &s) in dst.iter_mut().zip(src) {
        *d += s * g;
    }
}

/// Fused ramp + peak meter over one channel. NaN samples are ignored in the peak (compare is false).
#[inline]
fn ramp_and_peak(x: &mut [f32], cur: f32, target: f32) -> f32 {
    if cur == target {
        if cur == 0.0 {
            x.fill(0.0);
            return 0.0;
        }
        #[cfg(target_arch = "x86_64")]
        if has_avx2_fma() && x.len() >= 8 {
            // SAFETY: AVX2 detected above; slice bounds respected.
            return unsafe { scale_and_peak_avx2(x, cur) };
        }
        if cur == 1.0 {
            let mut p = [0.0f32; 4];
            let (chunks, rem) = x.as_chunks::<4>();
            for c in chunks {
                for i in 0..4 {
                    let a = c[i].abs();
                    if a > p[i] {
                        p[i] = a;
                    }
                }
            }
            let mut m = p[0].max(p[1]).max(p[2].max(p[3]));
            for &v in rem {
                let a = v.abs();
                if a > m {
                    m = a;
                }
            }
            return m;
        }
        let mut m = 0.0f32;
        for v in x.iter_mut() {
            let y = *v * cur;
            *v = y;
            let a = y.abs();
            if a > m {
                m = a;
            }
        }
        return m;
    }
    let step = (target - cur) / x.len() as f32;
    let mut m = 0.0f32;
    for (k, v) in x.iter_mut().enumerate() {
        let y = *v * (cur + k as f32 * step);
        *v = y;
        let a = y.abs();
        if a > m {
            m = a;
        }
    }
    m
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn add_avx2(dst: &mut [f32], src: &[f32]) {
    use std::arch::x86_64::*;
    let len = dst.len().min(src.len());
    let (pd, ps) = (dst.as_mut_ptr(), src.as_ptr());
    let mut i = 0;
    while i + 8 <= len {
        unsafe {
            let v = _mm256_add_ps(_mm256_loadu_ps(pd.add(i)), _mm256_loadu_ps(ps.add(i)));
            _mm256_storeu_ps(pd.add(i), v);
        }
        i += 8;
    }
    while i < len {
        dst[i] += src[i];
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn mul_copy_avx2(dst: &mut [f32], src: &[f32], g: f32) {
    use std::arch::x86_64::*;
    let len = dst.len().min(src.len());
    let (pd, ps) = (dst.as_mut_ptr(), src.as_ptr());
    let vg = _mm256_set1_ps(g);
    let mut i = 0;
    while i + 8 <= len {
        unsafe {
            let v = _mm256_mul_ps(_mm256_loadu_ps(ps.add(i)), vg);
            _mm256_storeu_ps(pd.add(i), v);
        }
        i += 8;
    }
    while i < len {
        dst[i] = src[i] * g;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn add_scaled_avx2(dst: &mut [f32], src: &[f32], g: f32) {
    use std::arch::x86_64::*;
    let len = dst.len().min(src.len());
    let (pd, ps) = (dst.as_mut_ptr(), src.as_ptr());
    let vg = _mm256_set1_ps(g);
    let mut i = 0;
    while i + 8 <= len {
        unsafe {
            let v = _mm256_fmadd_ps(_mm256_loadu_ps(ps.add(i)), vg, _mm256_loadu_ps(pd.add(i)));
            _mm256_storeu_ps(pd.add(i), v);
        }
        i += 8;
    }
    while i < len {
        dst[i] += src[i] * g;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn scale_and_peak_avx2(x: &mut [f32], g: f32) -> f32 {
    use std::arch::x86_64::*;
    let len = x.len();
    let px = x.as_mut_ptr();
    let abs_mask = _mm256_castsi256_ps(_mm256_set1_epi32(0x7FFF_FFFF));
    let mut pm = _mm256_setzero_ps();
    let mut i = 0;
    if g == 1.0 {
        while i + 8 <= len {
            unsafe {
                let av = _mm256_and_ps(_mm256_loadu_ps(px.add(i)), abs_mask);
                // First operand `av`, second `pm`: x86 vmaxps returns `pm` if `av` is NaN.
                pm = _mm256_max_ps(av, pm);
            }
            i += 8;
        }
    } else {
        let vg = _mm256_set1_ps(g);
        while i + 8 <= len {
            unsafe {
                let v = _mm256_mul_ps(_mm256_loadu_ps(px.add(i)), vg);
                _mm256_storeu_ps(px.add(i), v);
                let av = _mm256_and_ps(v, abs_mask);
                pm = _mm256_max_ps(av, pm);
            }
            i += 8;
        }
    }
    let lo = _mm256_castps256_ps128(pm);
    let hi = _mm256_extractf128_ps(pm, 1);
    let m4 = _mm_max_ps(lo, hi);
    let m2 = _mm_max_ps(m4, _mm_movehdup_ps(m4));
    let mut m = _mm_cvtss_f32(_mm_max_ss(m2, _mm_movehl_ps(m2, m2)));
    if g == 1.0 {
        while i < len {
            let a = x[i].abs();
            if a > m {
                m = a;
            }
            i += 1;
        }
    } else {
        while i < len {
            let y = x[i] * g;
            x[i] = y;
            let a = y.abs();
            if a > m {
                m = a;
            }
            i += 1;
        }
    }
    m
}

/// The largest magnitude, as bits, is below infinity. No early exit, so that it vectorises.
#[inline(always)]
fn all_finite_scalar(x: &[f32]) -> bool {
    x.iter().fold(0, |max, v| u32::max(max, v.to_bits() & 0x7FFF_FFFF)) < f32::INFINITY.to_bits()
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn all_finite_avx2(x: &[f32]) -> bool {
    all_finite_scalar(x)
}

/// True when any slot in `slots` will actually run audio processing.
#[inline]
fn has_active_slots(slots: &[RtSlot]) -> bool {
    for s in slots {
        match s {
            RtSlot::Dev(d) => {
                if d.slot.is_on() {
                    return true;
                }
            }
            RtSlot::Rack { enabled, chains } => {
                if *enabled && !chains.is_empty() {
                    return true;
                }
            }
        }
    }
    false
}

/// An armed capture can start after parking, so check even skipped racks.
fn chain_busy(slots: &mut [RtSlot]) -> bool {
    slots.iter_mut().any(|slot| match slot {
        RtSlot::Dev(d) => d.wake(),
        RtSlot::Rack { enabled, chains } => *enabled && chains.iter_mut().flat_map(|c| &mut c.devs).any(RtDevice::wake),
    })
}

/// Delivers `list` (already filtered and capped by [`RtStrip::midi_input`]) to every enabled
/// device of the chain, devices in rack chains included.
fn deliver(slots: &[RtSlot], list: &[[u8; 3]]) {
    for s in slots {
        match s {
            RtSlot::Dev(d) => {
                if let Some(d) = d.active() {
                    d.imp.midi(list);
                }
            }
            // Choice (spec open): a disabled rack is treated like a disabled device and gets
            // nothing, since it is bypassed and would never consume the events.
            RtSlot::Rack { enabled, chains } => {
                if *enabled {
                    for d in chains.iter().flat_map(|c| &c.devs) {
                        if let Some(d) = d.active() {
                            d.imp.midi(list);
                        }
                    }
                }
            }
        }
    }
}

/// Removes NaN and infinite samples, so one misbehaving device cannot break the state of the
/// next one, the Master or the meters. A gap is bridged by a straight line between its
/// neighbours, which clicks less than a jump to 0; the ends of the block count as 0, so a block
/// without one good sample is silent. True when there was something to remove.
#[inline]
fn remove_nonfinite(x: &mut [f32]) -> bool {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: AVX2 detected first.
    let ok = if has_avx2_fma() {
        unsafe { all_finite_avx2(x) }
    } else {
        all_finite_scalar(x)
    };
    #[cfg(not(target_arch = "x86_64"))]
    let ok = all_finite_scalar(x);
    if !ok {
        bridge_nonfinite(x);
    }
    !ok
}

#[cold]
fn bridge_nonfinite(x: &mut [f32]) {
    let mut before = 0.0;
    let mut i = 0;
    while i < x.len() {
        if x[i].is_finite() {
            before = x[i];
            i += 1;
            continue;
        }
        let gap = x[i..].iter().take_while(|v| !v.is_finite()).count();
        let after = x.get(i + gap).copied().unwrap_or(0.0);
        for (k, v) in x[i..i + gap].iter_mut().enumerate() {
            let t = (k + 1) as f32 / (gap + 1) as f32;
            // Between two samples near f32::MAX, rounding could overflow.
            *v = (before * (1.0 - t) + after * t).clamp(f32::MIN, f32::MAX);
        }
        i += gap;
    }
}

/// Runs a strip's device chain in place on one sub-block (fx-dynamics-rack.md 2.5). `l` and `r`
/// come in finite and stay so between devices ([`RtDevice::run`]).
fn run_slots(slots: &mut [RtSlot], l: &mut [f32], r: &mut [f32], taps: &[Taps]) {
    let m = l.len();
    for s in slots.iter_mut() {
        match s {
            RtSlot::Dev(d) => d.run(l, r, taps),
            RtSlot::Rack { enabled, chains } => {
                if !*enabled || chains.is_empty() {
                    continue;
                }
                for c in chains.iter_mut() {
                    let t = c.target();
                    let (cl, cr) = (&mut c.l[..m], &mut c.r[..m]);
                    cl.copy_from_slice(l);
                    cr.copy_from_slice(r);
                    // An inactive chain still runs; only its output fades to silence.
                    for d in &c.devs {
                        d.run(cl, cr, taps);
                    }
                    ramp(cl, c.prev[0], t[0]);
                    ramp(cr, c.prev[1], t[1]);
                    c.prev = t;
                }
                l.fill(0.0);
                r.fill(0.0);
                for c in chains.iter() {
                    add(l, &c.l[..m]);
                    add(r, &c.r[..m]);
                }
                // Finite chains can still overflow in their gains or their sum.
                remove_nonfinite(l);
                remove_nonfinite(r);
            }
        }
    }
}

/// Sets FTZ (bit 15) and DAZ (bit 6) in MXCSR for the calling thread.
#[cfg(target_arch = "x86_64")]
pub(crate) fn set_ftz_daz() {
    let mut csr: u32 = 0;
    // SAFETY: stmxcsr/ldmxcsr only read/write the 4-byte local and the MXCSR register; setting
    // FTZ and DAZ changes denormal handling only.
    unsafe {
        std::arch::asm!("stmxcsr [{}]", in(reg) &mut csr, options(nostack, preserves_flags));
        if (csr & 0x8040) != 0x8040 {
            csr |= 0x8040;
            std::arch::asm!("ldmxcsr [{}]", in(reg) &csr, options(nostack, preserves_flags, readonly));
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
pub(crate) fn set_ftz_daz() {}

impl Built {
    fn empty() -> Built {
        // Choice: 48 kHz until the first install, so that a caller asking early gets a usable rate.
        Built {
            strips: Vec::new(),
            taps: Vec::new(),
            order: Vec::new(),
            has_sidechains: false,
            first_ret: None,
            ret_ids: Vec::new(),
            sr: 48000.0,
            max_block: 0,
        }
    }

    /// Resolve all delays after the source latencies are known. Only live
    /// readers need storage. Disabled descriptors still affect ordering.
    fn route_sidechains(&mut self) {
        let totals: Vec<_> = self.strips.iter_mut().map(|s| s.walk_devices(|_, _| {})).collect();
        let mut dependencies = vec![Vec::new(); self.strips.len()];
        let cap = (2.0 * self.sr) as usize;
        for (i, strip) in self.strips.iter_mut().enumerate() {
            strip.walk_devices(|d, pre| {
                let Some(key) = &mut d.key else { return };
                self.has_sidechains = true;
                if !key.pre_device {
                    dependencies[i].push(key.src);
                }
                if d.slot.dev.is_none() {
                    return;
                }
                let taps = &mut self.taps[key.src];
                let (history, source_latency) = if key.pre_device {
                    (&mut taps.pre, 0)
                } else {
                    (&mut taps.post, totals[key.src])
                };
                key.delay = pre.saturating_sub(source_latency).min(cap);
                history.reserve(self.max_block + key.delay);
            });
        }

        // Preserve the reverse UI order for ties. Break feedback at a sidechain
        // edge before breaking a group dependency. Returns and master run later.
        let end = self.first_ret.unwrap_or(self.strips.len());
        let mut pending: Vec<_> = (0..end).rev().collect();
        let mut waiting = vec![true; end];
        let mut children = vec![0usize; end];
        // Sorting uses the stored parent id even for malformed, out-of-order
        // groups. Audio routing itself still accepts only earlier parents.
        let tracks = &self.strips[..end];
        let parents: Vec<_> = tracks
            .iter()
            .map(|s| {
                let parent = tracks
                    .iter()
                    .position(|g| g.kind == Kind::Group && g.id == s.parent_id && s.parent_id != 0);
                if let Some(p) = parent {
                    children[p] += 1;
                }
                parent
            })
            .collect();
        while !pending.is_empty() {
            let ready = pending
                .iter()
                .position(|&i| children[i] == 0 && dependencies[i].iter().all(|&src| src >= end || !waiting[src]));
            let next = ready
                .or_else(|| pending.iter().position(|&i| children[i] == 0))
                .unwrap_or(0);
            let i = pending.remove(next);
            waiting[i] = false;
            if let Some(p) = parents[i] {
                children[p] -= 1;
            }
            self.order.push(i);
        }
    }

    /// Group parents: only a Group that comes earlier in the track section counts.
    fn resolve_parents(&mut self) {
        let end = self.first_ret.unwrap_or(self.strips.len());
        for i in 0..self.strips.len() {
            let pid = self.strips[i].parent_id;
            let p = if i < end && pid != 0 {
                self.strips
                    .iter()
                    .position(|g| g.id == pid)
                    .filter(|&p| p < i && self.strips[p].kind == Kind::Group)
            } else {
                None
            };
            self.strips[i].parent = p;
        }
    }
}

impl Engine {
    /// An engine with no strips: `process` writes silence.
    pub fn new(cpu: Arc<AtomicF32>) -> Engine {
        Engine {
            b: Built::empty(),
            any_solo: false,
            routing_dirty: false,
            park: Arc::new(AtomicBool::new(true)),
            cpu,
        }
    }

    /// Non-realtime. Allocates everything for the given strips (order: tracks and groups,
    /// returns, master last) at sample rate `sr`, for sub-blocks of at most `max_block` frames.
    pub fn build(cfgs: Vec<StripCfg>, sr: f64, max_block: usize) -> Built {
        let ids: Vec<_> = cfgs.iter().map(|c| c.id).collect();
        let strips: Vec<RtStrip> = cfgs
            .into_iter()
            .enumerate()
            .map(|(i, c)| RtStrip::new(c, sr, max_block, i, &ids))
            .collect();
        let first_ret = strips
            .iter()
            .position(|s| matches!(s.kind, Kind::Return | Kind::Master));
        // The strips `sub_block` treats as returns: from `first_ret` up to, without, the last.
        let ret_ids = first_ret
            .and_then(|fr| strips.get(fr..strips.len() - 1))
            .map_or(Vec::new(), |r| r.iter().map(|s| s.id).collect());
        let mut b = Built {
            taps: (0..strips.len()).map(|_| Taps::default()).collect(),
            order: Vec::with_capacity(strips.len()),
            has_sidechains: false,
            strips,
            first_ret,
            ret_ids,
            sr,
            max_block,
        };
        b.resolve_parents();
        b.route_sidechains();
        b
    }

    /// Swaps the strip list in and returns the old one so the caller can drop it outside the
    /// lock. Sets the sample rate and block size from `built` and recomputes solo state.
    ///
    /// Choice (the original restarts every strip from silence, engine.md 2.12): a strip whose
    /// id and kind were already installed keeps its ramp state (fader, sends, rack chains),
    /// held MIDI notes and, at an unchanged rate, its LUFS history; only new strips fade in
    /// from 0 with their LUFS cell at -inf. A structural change elsewhere (a device added on
    /// another strip, a strip moved) then leaves the signal of unchanged strips untouched
    /// instead of dipping to 0 for one block, which is an audible click.
    pub fn install(&mut self, built: Built) -> Built {
        self.routing_dirty = false;
        let mut old = std::mem::replace(&mut self.b, built);
        let same_rate = old.sr == self.b.sr;
        for (i, s) in self.b.strips.iter_mut().enumerate() {
            match old.strips.iter().position(|o| o.id == s.id && o.kind == s.kind) {
                Some(j) => {
                    s.carry_state(&old.strips[j], same_rate, &self.b.ret_ids, &old.ret_ids);
                    if same_rate {
                        let a = &mut self.b.taps[i];
                        let b = &mut old.taps[j];
                        for (dst, src) in [(&mut a.pre, &mut b.pre), (&mut a.post, &mut b.post)] {
                            if src.l.len() == dst.l.len() {
                                std::mem::swap(dst, src);
                            }
                        }
                    }
                }
                None => {
                    s.cur = [0.0; 2];
                    s.cur_send.fill(0.0);
                    s.lufs.reset();
                    s.meter.lufs.set(f32::NEG_INFINITY);
                    for slot in s.slots.iter_mut() {
                        if let RtSlot::Rack { chains, .. } = slot {
                            for c in chains.iter_mut() {
                                c.prev = [0.0; 2];
                            }
                        }
                    }
                }
            }
        }
        self.recompute_solo();
        old
    }

    /// Copies the parameters of `cfgs` into the installed strips and keeps all ramp state:
    /// input/output and ports, vol, pan, sends, active, solo, pre, MIDI channel, rack enabled,
    /// chain vol/pan/active. Recomputes solo state. Returns false, changing nothing, if
    /// the lists do not match structurally.
    pub fn sync(&mut self, cfgs: &[StripCfg]) -> bool {
        let st = &mut self.b.strips;
        if self.routing_dirty
            || st.len() != cfgs.len()
            || !st.iter().zip(cfgs).all(|(s, c)| s.same_shape(c, self.b.has_sidechains))
        {
            return false;
        }
        for (s, c) in st.iter_mut().zip(cfgs) {
            s.copy_params(c);
        }
        self.recompute_solo();
        true
    }

    /// Audio thread. `ins` and `outs` are planar channel lists of `frames` samples each; `outs`
    /// is overwritten (cleared first). `frames` may be any size: the engine works in
    /// sub-blocks of at most `max_block`. `midi` holds the channel messages for MIDI tracks
    /// received for this callback; they are delivered in the first sub-block. Sets FTZ/DAZ,
    /// measures the CPU load, never allocates and never blocks.
    pub fn process(&mut self, ins: &[&[f32]], outs: &mut [&mut [f32]], frames: usize, midi: &[[u8; 3]]) {
        let t0 = std::time::Instant::now();
        set_ftz_daz();
        for o in outs.iter_mut() {
            let n = frames.min(o.len());
            o[..n].fill(0.0);
        }
        let mb = self.b.max_block;
        if mb > 0 {
            let limit = park_limit(self.b.sr, self.park.load(Ordering::Relaxed));
            let mut off = 0;
            while off < frames {
                let m = (frames - off).min(mb);
                self.sub_block(ins, outs, off, m, if off == 0 { midi } else { &[] }, limit);
                off += m;
            }
        }
        // Whatever a device produced, no NaN or infinity reaches an output port.
        for o in outs.iter_mut() {
            let n = frames.min(o.len());
            remove_nonfinite(&mut o[..n]);
        }
        let sr = self.b.sr;
        if frames > 0 && sr > 0.0 {
            let load = (t0.elapsed().as_secs_f64() * sr / frames as f64) as f32;
            let old = self.cpu.get();
            self.cpu.set(old + (load - old) * 0.05);
        }
    }

    /// One sub-block of `m <= max_block` frames at offset `off` (engine.md 2.2).
    fn sub_block(
        &mut self,
        ins: &[&[f32]],
        outs: &mut [&mut [f32]],
        off: usize,
        m: usize,
        events: &[[u8; 3]],
        limit: u64,
    ) {
        let any_solo = self.any_solo;
        let Some(fr) = self.b.first_ret else { return };
        let strips = &mut self.b.strips;
        if fr >= strips.len() {
            return;
        }
        // Groups, returns and master start silent; their first contributor copies instead of adding.
        for (i, s) in strips.iter_mut().enumerate() {
            if i >= fr || s.kind == Kind::Group {
                s.has_signal = false;
            }
        }
        let (tracks, rs) = strips.split_at_mut(fr);
        let Some((master, rets)) = rs.split_last_mut() else {
            return;
        };

        let taps = &mut self.b.taps;
        for &i in &self.b.order {
            let (before, rest) = tracks.split_at_mut(i);
            let s = &mut rest[0];
            let mut alive = s.alive();
            let mut midi = false;
            if s.kind == Kind::Track {
                // A chain that gets releases while inactive runs so it can act on them. An
                // audio track only gets the releases it still owed as a MIDI track.
                let delivered = s.midi_input(events);
                alive |= delivered;
                midi = delivered || (s.midi.is_some() && s.held.iter().any(|&notes| notes != 0));
                s.has_signal = match s.midi {
                    Some(_) => false,
                    None if alive => s.read_input(ins, off, m),
                    None => false,
                };
            }
            s.was_active = s.active;
            s.process_devices(i, taps, m, alive, midi, limit);
            let a = if s.active && (!any_solo || s.solo_audible) {
                1.0
            } else {
                0.0
            };
            s.sends(rets, m, a, true);
            s.fader(m, a);
            s.sends(rets, m, a, false);
            if s.has_signal {
                match s.out {
                    Out::Ext(_) => s.write_ext(outs, off, m),
                    Out::SendsOnly => {}
                    Out::Master => match s.parent.and_then(|p| before.get_mut(p)) {
                        Some(g) => s.add_into(g, m),
                        None => s.add_into(master, m),
                    },
                }
            }
        }

        for (j, s) in rets.iter_mut().enumerate() {
            s.process_devices(fr + j, taps, m, s.alive(), false, limit);
            s.was_active = s.active;
            // Returns ignore solo.
            s.fader(m, if s.active { 1.0 } else { 0.0 });
            if s.has_signal {
                match s.out {
                    Out::Ext(_) => s.write_ext(outs, off, m),
                    Out::Master | Out::SendsOnly => s.add_into(master, m),
                }
            }
        }

        // The Master ignores `active` and always plays, so its devices always run: `alive()`
        // would skip them while its ramp state is still 0, letting the dry mix through.
        master.process_devices(fr + rets.len(), taps, m, true, false, limit);
        master.fader(m, 1.0);
        master.write_ext(outs, off, m);
    }

    /// Effective solo, `any_solo` and solo audibility with group propagation (engine.md 2.6).
    fn recompute_solo(&mut self) {
        let st = &mut self.b.strips;
        let n = st.len();
        for s in st.iter_mut() {
            s.eff_solo = s.solo && matches!(s.kind, Kind::Track | Kind::Group);
            s.solo_audible = s.eff_solo;
        }
        self.any_solo = st.iter().any(|s| s.eff_solo);
        for i in 0..n {
            let mut steps = 0;
            let mut p = st[i].parent;
            let own = st[i].eff_solo;
            while let Some(pi) = p {
                if steps >= n || pi >= n {
                    break;
                }
                steps += 1;
                if own {
                    // A group containing a soloed strip plays.
                    st[pi].solo_audible = true;
                }
                if st[pi].eff_solo {
                    // A child of a soloed group plays.
                    st[i].solo_audible = true;
                }
                p = st[pi].parent;
            }
        }
    }

    /// MIDI thread, under the lock. Applies one mapping to the installed strips with the rules
    /// of `midi` section 2.5 (engine column). `status` and `d2` are the message's
    /// status byte and third byte. A strip or index that does not exist is ignored.
    pub fn apply_map(&mut self, map: &Map, status: u8, d2: u8) {
        // A released key has no mapping effect (the mapping thread never passes one).
        let Some((press, d2)) = crate::midi::trigger(status, d2) else {
            return;
        };
        let id = map.target.strip();
        let Some(s) = self.b.strips.iter_mut().find(|s| s.id == id) else {
            return;
        };
        let x = map.position(d2);
        let toggle_db = |db: f32| if db > DB_OFF { DB_OFF } else { 0.0 };
        match map.target {
            Target::Vol(_) => {
                // `min`: the fader curve can overshoot its top by an ulp.
                s.vol = if press {
                    toggle_db(s.vol)
                } else {
                    fader_db(x).min(VOL_MAX)
                };
                s.fader_lin = stereo_gain(s.vol, s.pan);
            }
            Target::Pan(_) => {
                s.pan = if press { 0.0 } else { (2.0 * x - 1.0).clamp(-1.0, 1.0) };
                s.fader_lin = stereo_gain(s.vol, s.pan);
            }
            Target::Send(_, i) => {
                if let Some(v) = s.sends.get_mut(i as usize) {
                    *v = if press {
                        toggle_db(*v)
                    } else {
                        fader_db(FADER_UNITY * x).min(SEND_MAX)
                    };
                    if let Some(lin) = s.send_lin.get_mut(i as usize) {
                        *lin = send_gain(*v);
                    }
                }
            }
            Target::Active(_) => {
                // The Master always plays and has no activator: it stays on.
                if d2 > 0 && s.kind != Kind::Master {
                    s.active = !s.active;
                    s.silent_samples = 0;
                }
            }
            Target::Solo(_) => {
                if d2 > 0 && !matches!(s.kind, Kind::Return | Kind::Master) {
                    s.solo = !s.solo;
                }
            }
            Target::DevOn(_, i) => {
                if d2 > 0 {
                    match s.slots.get_mut(i as usize) {
                        Some(RtSlot::Dev(d)) => {
                            if let Some(d) = &d.slot.dev {
                                d.set_on(!d.is_on());
                            }
                        }
                        Some(RtSlot::Rack { enabled, .. }) => {
                            *enabled = !*enabled;
                            s.silent_samples = 0;
                            self.routing_dirty = self.b.has_sidechains;
                        }
                        None => {}
                    }
                }
            }
        }
        self.recompute_solo();
    }

    pub fn sample_rate(&self) -> f64 {
        self.b.sr
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{DevKind, Device, Processor};
    use std::any::Any;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    const SR: f64 = 48000.0;

    /// Multiplies by a constant and counts process calls.
    struct Gain(f32, AtomicUsize);
    impl Processor for Gain {
        fn prepare(&self, _: f64, _: usize) {}
        fn process(&self, l: &mut [f32], r: &mut [f32]) {
            self.1.fetch_add(1, Ordering::Relaxed);
            l.iter_mut().chain(r.iter_mut()).for_each(|v| *v *= self.0);
        }
        fn state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn set_state(&self, _: &[u8]) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    /// Records MIDI deliveries.
    #[derive(Default)]
    struct Rec(parking_lot::Mutex<Vec<Vec<[u8; 3]>>>);
    impl Processor for Rec {
        fn prepare(&self, _: f64, _: usize) {}
        fn process(&self, _: &mut [f32], _: &mut [f32]) {}
        fn midi(&self, ev: &[[u8; 3]]) {
            self.0.lock().push(ev.to_vec());
        }
        fn state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn set_state(&self, _: &[u8]) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn dev(p: impl Processor + 'static) -> DeviceRef {
        Arc::new(Device {
            path: String::new(),
            cid: String::new(),
            name: String::new(),
            kind: DevKind::Utility,
            enabled: AtomicBool::new(true),
            busy_ns: Default::default(),
            invalid: Default::default(),
            imp: Box::new(p),
        })
    }
    fn gain(g: f32) -> DeviceRef {
        dev(Gain(g, AtomicUsize::new(0)))
    }
    fn calls(d: &DeviceRef) -> usize {
        d.imp.as_any().downcast_ref::<Gain>().unwrap().1.load(Ordering::Relaxed)
    }
    fn rec(d: &DeviceRef) -> Vec<Vec<[u8; 3]>> {
        d.imp.as_any().downcast_ref::<Rec>().unwrap().0.lock().clone()
    }

    fn cfg(id: u32, kind: Kind) -> StripCfg {
        StripCfg {
            id,
            kind,
            parent: 0,
            input: if kind == Kind::Track {
                Input::Stereo(0)
            } else {
                Input::None
            },
            in_ports: Ports { off: 0, n: 2 },
            out: if kind == Kind::Master {
                Out::Ext(Input::Stereo(0))
            } else {
                Out::Master
            },
            out_ports: Ports { off: 0, n: 2 },
            vol: 0.0,
            pan: 0.0,
            sends: Vec::new(),
            active: true,
            solo: false,
            pre: false,
            midi: None,
            slots: Vec::new(),
            meter: Arc::new(Meter::default()),
        }
    }
    fn track(id: u32) -> StripCfg {
        cfg(id, Kind::Track)
    }
    fn master(id: u32) -> StripCfg {
        cfg(id, Kind::Master)
    }
    /// A copy of `c` sharing its devices and meter, for `sync`.
    fn copy(c: &StripCfg) -> StripCfg {
        StripCfg {
            sends: c.sends.clone(),
            slots: c.slots.clone(),
            meter: c.meter.clone(),
            ..*c
        }
    }
    fn copies(c: &[StripCfg]) -> Vec<StripCfg> {
        c.iter().map(copy).collect()
    }

    fn engine(cfgs: Vec<StripCfg>, mb: usize) -> Engine {
        let mut e = Engine::new(Arc::new(AtomicF32::new(0.0)));
        e.install(Engine::build(cfgs, SR, mb));
        e
    }
    /// Runs one call with constant input channels and `nout` outputs.
    fn run(e: &mut Engine, ins: &[f32], nout: usize, frames: usize, midi: &[[u8; 3]]) -> Vec<Vec<f32>> {
        let bufs: Vec<Vec<f32>> = ins.iter().map(|&v| vec![v; frames]).collect();
        run_bufs(e, &bufs, nout, frames, midi)
    }
    fn run_bufs(e: &mut Engine, ins: &[Vec<f32>], nout: usize, frames: usize, midi: &[[u8; 3]]) -> Vec<Vec<f32>> {
        let ins: Vec<&[f32]> = ins.iter().map(|v| v.as_slice()).collect();
        let mut outs = vec![vec![7.0f32; frames]; nout];
        {
            let mut o: Vec<&mut [f32]> = outs.iter_mut().map(|v| v.as_mut_slice()).collect();
            e.process(&ins, &mut o, frames, midi);
        }
        outs
    }
    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-6
    }
    /// Last sample of each output channel after a warm-up block.
    fn steady(e: &mut Engine, ins: &[f32], nout: usize) -> Vec<f32> {
        run(e, ins, nout, 64, &[]);
        run(e, ins, nout, 64, &[]).iter().map(|c| c[63]).collect()
    }

    /// Expose both channels of a resolved key at the output, otherwise pass through.
    struct Monitor;
    impl Processor for Monitor {
        fn prepare(&self, _: f64, _: usize) {}
        fn process(&self, _: &mut [f32], _: &mut [f32]) {}
        fn has_sidechain(&self) -> bool {
            true
        }
        fn process_with_sidechain(&self, l: &mut [f32], r: &mut [f32], sc: Option<(&[f32], &[f32])>) {
            if let Some((sl, sr)) = sc {
                l.copy_from_slice(sl);
                r.copy_from_slice(sr);
            }
        }
        fn state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn set_state(&self, _: &[u8]) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn listen(source: u32) -> Slot {
        Slot::Sidechain {
            dev: Some(dev(Monitor)),
            source,
        }
    }

    fn limiter() -> DeviceRef {
        let d = dev(crate::builtin::simple::Limiter::new());
        d.imp.prepare(SR, 128);
        d
    }

    #[test]
    fn track_input_precedes_gain_and_own_id_also_means_input() {
        for source in [0, 7, 99] {
            let mut t = track(7);
            t.slots = vec![Slot::Dev(gain(0.5)), listen(source)];
            let mut e = engine(vec![t, master(8)], 32);
            let expected = if source == 99 {
                vec![0.25, -0.125]
            } else {
                vec![0.5, -0.25]
            };
            assert_eq!(steady(&mut e, &[0.5, -0.25], 2), expected);
            assert_eq!(e.b.taps[0].pre.l.len(), if source == 99 { 0 } else { 32 });
            assert!(e.b.taps[0].post.l.is_empty());
        }
    }

    #[test]
    fn cross_track_post_device_key_ignores_fader_and_solo_then_fades_out() {
        for reverse in [false, true] {
            let mut src = track(7);
            src.out = Out::SendsOnly;
            src.slots = vec![Slot::Dev(gain(2.0))];
            let mut reader = track(8);
            reader.input = Input::None;
            reader.slots = vec![listen(7)];
            let mut configs = vec![src, reader, master(9)];
            if reverse {
                configs.swap(0, 1);
            }
            let source = usize::from(reverse);
            let mut e = engine(copies(&configs), 8);
            assert_eq!(e.b.order, [source, 1 - source]);
            run(&mut e, &[0., 0.], 2, 8, &[]);
            configs[source].vol = DB_OFF;
            configs[1 - source].solo = true;
            assert!(e.sync(&configs));
            let out = run(&mut e, &[0.25, -0.125], 2, 8, &[]);
            assert_eq!(out, [[0.5; 8], [-0.25; 8]]);
            assert_eq!(e.b.strips[source].cur, [0.0; 2]);
            assert_eq!(run(&mut e, &[0.125, 0.5], 2, 8, &[]), [[0.25; 8], [1.0; 8]]);
            configs[source].vol = 0.0;
            configs[1 - source].solo = false;
            assert!(e.sync(&configs));
            run(&mut e, &[0.125, 0.5], 2, 8, &[]);
            configs[source].active = false;
            assert!(e.sync(&configs));
            assert_eq!(run(&mut e, &[0.2, 0.3], 2, 8, &[]), [[0.4; 8], [0.6; 8]]);
            assert_eq!(run(&mut e, &[0.2, 0.3], 2, 8, &[]), [[0.0; 8]; 2]);
        }
    }

    #[test]
    fn voice_lookahead_edit_realigns_the_next_devices_key() {
        let mut t = track(1);
        let voice = dev(crate::builtin::voice::VoiceCleaner::new());
        t.slots = vec![Slot::Dev(voice.clone()), listen(0)];
        let configs = [t, master(2)];
        let mut e = engine(copies(&configs), 32);
        assert_eq!(e.b.taps[0].pre.l.len(), 32 + 384);
        assert!(e.sync(&configs));
        voice.imp.params()[crate::builtin::voice::LOOKAHEAD].set(1.5);
        assert!(!e.sync(&configs));
        e.install(Engine::build(copies(&configs), SR, 32));
        assert_eq!(e.b.taps[0].pre.l.len(), 32 + 72);
        run(&mut e, &[0., 0.], 2, 32, &[]);
        let mut impulse = vec![0.; 83];
        impulse[3] = 0.25;
        let output = run_bufs(&mut e, &[impulse], 2, 83, &[]);
        assert_eq!(output[0][75], 0.25);
    }

    #[test]
    fn limiter_aligns_track_input_across_partial_sub_blocks() {
        let mut t = track(1);
        let lim = limiter();
        t.slots = vec![Slot::Dev(lim.clone()), listen(0)];
        let configs = [t, master(2)];
        let mut e = engine(copies(&configs), 32);
        assert_eq!(e.b.taps[0].pre.l.len(), 32 + 72);
        run(&mut e, &[0., 0.], 2, 32, &[]);
        let mut impulse = vec![0.; 83];
        impulse[3] = 0.25;
        let output = run_bufs(&mut e, &[impulse], 2, 83, &[]);
        let mut expected = vec![0.; 83];
        expected[75] = 0.25;
        assert_eq!(output[0], expected);
        lim.set_on(false);
        assert!(!e.sync(&configs), "latency change requires a rebuild");
        e.install(Engine::build(copies(&configs), SR, 32));
        assert_eq!(e.b.taps[0].pre.l.len(), 32);
        assert_eq!(run(&mut e, &[0.25, 0.125], 2, 8, &[]), [[0.25; 8], [0.125; 8]]);
    }

    #[test]
    fn rack_key_uses_its_chain_offset_and_subtracts_source_latency() {
        let mut src = track(4);
        src.out = Out::SendsOnly;
        src.slots = vec![Slot::Dev(limiter())];
        let mut keyed = chain(vec![limiter(), limiter(), dev(Monitor)]);
        keyed.devs[2].sidechain = Some(4);
        let mut reader = rack(vec![chain(vec![limiter()]), keyed]);
        reader.input = Input::None;
        reader.slots.push(Slot::Sidechain {
            dev: Some(gain(1.0)),
            source: 0,
        });
        let mut e = engine(vec![src, reader, master(9)], 32);
        assert_eq!(e.b.order, [0, 1]);
        assert_eq!(e.b.taps[0].post.l.len(), 32 + 72);
        assert_eq!(e.b.taps[1].pre.l.len(), 32 + 144);
        run(&mut e, &[0., 0.], 2, 32, &[]);
        let mut input = vec![0.; 160];
        input[0] = 0.25;
        let output = run_bufs(&mut e, &[input], 2, 160, &[]);
        assert_eq!(output[0][144], 0.25);
        assert_eq!(output[0].iter().sum::<f32>(), 0.25);
    }

    #[test]
    fn child_precedes_its_group_even_when_keyed_by_that_group() {
        let group = cfg(1, Kind::Group);
        let mut child = track(2);
        child.parent = group.id;
        child.slots = vec![listen(group.id)];
        let mut reader = track(3);
        reader.slots = vec![listen(group.id)];
        let mut configs = vec![group, child, reader, master(4)];
        let e = engine(copies(&configs), 64);
        // No strip is ready. The first non-parent in reverse order wins each tie.
        assert_eq!(e.b.order, [2, 1, 0]);
        configs[1].slots.clear();
        let e = engine(configs, 64);
        assert_eq!(e.b.order, [1, 0, 2]);
    }

    #[test]
    fn feedback_and_return_keys_read_the_previous_sub_block() {
        for via_return in [false, true] {
            let mut reader = track(2);
            reader.input = Input::None;
            let mut src = track(1);
            src.out = Out::SendsOnly;
            let mut e = if via_return {
                src.sends = vec![0.0];
                reader.slots = vec![listen(3)];
                let mut ret = cfg(3, Kind::Return);
                ret.vol = DB_OFF;
                engine(vec![src, reader, ret, master(4)], 8)
            } else {
                // A disabled descriptor still influences ordering. Reverse index
                // breaks this cycle by running the reader first.
                src.slots = vec![Slot::Sidechain { dev: None, source: 2 }];
                reader.slots = vec![listen(1)];
                engine(vec![src, reader, master(4)], 8)
            };
            assert_eq!(e.b.order, [1, 0]);
            run(&mut e, &[0., 0.], 2, 8, &[]);
            assert_eq!(run(&mut e, &[0.5, 0.25], 2, 8, &[]), [[0.; 8]; 2]);
            assert_eq!(run(&mut e, &[0.1, 0.2], 2, 8, &[]), [[0.5; 8], [0.25; 8]]);
        }
    }

    #[test]
    fn unloaded_descriptions_pass_audio_without_a_history() {
        use crate::device::Live;
        use crate::model::{BUILTIN_GATE, PluginDesc};
        let mut t = track(1);
        let mut desc = PluginDesc::builtin(BUILTIN_GATE, "Gate");
        desc.enabled = false;
        for source in [None, Some(0)] {
            desc.sidechain = source;
            t.slots.push(crate::ui::app::slot(&desc, Some(&Live::Unloaded)));
        }
        let mut e = engine(vec![t, master(2)], 32);
        assert_eq!(steady(&mut e, &[0.25, -0.5], 2), [0.25, -0.5]);
        assert!(e.b.taps[0].pre.l.is_empty());
    }

    #[test]
    fn silence_without_strips_or_return_section() {
        let mut e = Engine::new(Arc::new(AtomicF32::new(0.0)));
        let o = run(&mut e, &[1.0, 1.0], 2, 100, &[]);
        assert!(o.iter().flatten().all(|&v| v == 0.0));
        let mut t = track(1);
        t.out = Out::Ext(Input::Stereo(0));
        let mut e = engine(vec![t], 64);
        assert_eq!(steady(&mut e, &[1.0, 1.0], 2), vec![0.0, 0.0]);
    }

    #[test]
    fn track_to_master_gain_pan_and_off() {
        let mut t = track(1);
        t.vol = -6.0;
        t.pan = 0.5;
        let cfgs = vec![t, master(2)];
        let mut e = engine(copies(&cfgs), 64);
        let o = steady(&mut e, &[1.0, 1.0], 2);
        let (gl, gr) = pan_gains(0.5);
        let v = 10f32.powf(-6.0 / 20.0);
        assert!(close(o[0], gl * v) && close(o[1], gr * v), "{o:?}");
        assert!(gl < 1.0 && close(gr, 1.0));
        let mut c = copies(&cfgs);
        c[0].vol = -70.0;
        assert!(e.sync(&c));
        assert_eq!(steady(&mut e, &[1.0, 1.0], 2), vec![0.0, 0.0]);
    }

    #[test]
    fn ramp_after_install_and_after_change() {
        let mut t = track(1);
        t.out = Out::Ext(Input::Stereo(0));
        let mut m = master(2);
        m.out = Out::Ext(Input::None);
        let cfgs = vec![t, m];
        let mut e = engine(copies(&cfgs), 4);
        // Fade in from 0 over the first block.
        let o = run(&mut e, &[1.0, 1.0], 2, 4, &[]);
        assert_eq!(o[0], vec![0.0, 0.25, 0.5, 0.75]);
        assert_eq!(run(&mut e, &[1.0, 1.0], 2, 4, &[])[0], vec![1.0; 4]);
        // 1.0 -> 0.5: cur + k*(target - cur)/m.
        let mut c = copies(&cfgs);
        c[0].vol = 20.0 * 0.5f32.log10();
        assert!(e.sync(&c));
        let o = run(&mut e, &[1.0, 1.0], 2, 4, &[]);
        let want = [1.0, 0.875, 0.75, 0.625];
        assert!(o[0].iter().zip(want).all(|(a, b)| close(*a, b)), "{:?}", o[0]);
        assert!(run(&mut e, &[1.0, 1.0], 2, 4, &[])[0].iter().all(|v| close(*v, 0.5)));
        // A new install keeps the ramp state of a strip that was already installed.
        e.install(Engine::build(copies(&c), SR, 4));
        assert!(run(&mut e, &[1.0, 1.0], 2, 4, &[])[0].iter().all(|v| close(*v, 0.5)));
        // A strip with a new id fades in from 0.
        let mut d = copies(&c);
        d[0].id = 7;
        e.install(Engine::build(d, SR, 4));
        assert_eq!(run(&mut e, &[1.0, 1.0], 2, 4, &[])[0][0], 0.0);
    }

    /// Writes NaN, +inf and -inf into the first three samples.
    struct Poison;
    impl Processor for Poison {
        fn prepare(&self, _: f64, _: usize) {}
        fn process(&self, l: &mut [f32], r: &mut [f32]) {
            for (i, v) in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY].into_iter().enumerate() {
                if i < l.len() {
                    l[i] = v;
                    r[i] = v;
                }
            }
        }
        fn state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn set_state(&self, _: &[u8]) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[test]
    fn no_nan_or_inf_reaches_the_outputs() {
        // A device's NaN/inf on the Master and on a direct Ext output.
        let mut t = track(1);
        t.slots = vec![Slot::Dev(dev(Poison))];
        let mut d = track(2);
        d.slots = vec![Slot::Dev(dev(Poison))];
        d.out = Out::Ext(Input::Stereo(1));
        d.out_ports = Ports { off: 0, n: 4 };
        let mut e = engine(vec![t, d, master(3)], 8);
        for k in 0..3 {
            let o = run(&mut e, &[0.5, 0.5], 4, 8, &[]);
            assert!(o.iter().flatten().all(|v| v.is_finite()), "{o:?}");
            if k > 0 {
                // Past the fade-in, the samples the device left alone come through unchanged.
                assert_eq!((o[0][7], o[2][7]), (0.5, 0.5), "{o:?}");
            }
        }
    }

    /// Outputs NaN in every sample.
    struct NanOut;
    impl Processor for NanOut {
        fn prepare(&self, _: f64, _: usize) {}
        fn process(&self, l: &mut [f32], r: &mut [f32]) {
            l.fill(f32::NAN);
            r.fill(f32::NAN);
        }
        fn state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn set_state(&self, _: &[u8]) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    /// One strip whose plugin outputs NaN, and one rack chain doing the same, silence only
    /// themselves: the other strips, the other chain, the Master and every meter stay finite
    /// and at their level.
    #[test]
    fn nan_from_one_device_stays_on_its_strip() {
        let mut bad = track(1);
        bad.slots = vec![Slot::Dev(dev(NanOut))];
        let mut good = track(2);
        good.slots = vec![Slot::Dev(gain(0.5))];
        let mut racked = track(3);
        racked.slots = vec![Slot::Rack {
            enabled: true,
            chains: vec![chain(vec![dev(NanOut)]), chain(vec![gain(1.0)])],
        }];
        let m = master(4);
        let meters: Vec<Arc<Meter>> = [&bad, &good, &racked, &m].iter().map(|c| c.meter.clone()).collect();
        let mut e = engine(vec![bad, good, racked, m], 64);
        // 0.5 s of audio, so LUFS has full 400 ms windows.
        for _ in 0..375 {
            let o = run(&mut e, &[0.5, 0.5], 2, 64, &[]);
            assert!(o.iter().flatten().all(|v| v.is_finite()));
        }
        for p in &meters {
            p.peak[0].swap(0.0);
            p.peak[1].swap(0.0);
        }
        let o = run(&mut e, &[0.5, 0.5], 2, 64, &[]);
        // Track 2: 0.5 · 0.5; track 3: chain 2 only, 0.5; track 1: nothing.
        assert!(o.iter().flatten().all(|v| close(*v, 0.75)), "{o:?}");
        let peaks: Vec<[f32; 2]> = meters.iter().map(|p| [p.peak[0].get(), p.peak[1].get()]).collect();
        assert_eq!(peaks[0], [0.0, 0.0]);
        assert!(close(peaks[1][0], 0.25) && close(peaks[1][1], 0.25), "{peaks:?}");
        assert!(close(peaks[2][0], 0.5) && close(peaks[2][1], 0.5), "{peaks:?}");
        assert!(close(peaks[3][0], 0.75) && close(peaks[3][1], 0.75), "{peaks:?}");
        for p in &meters[1..] {
            assert!(p.lufs.get().is_finite(), "LUFS {}", p.lufs.get());
        }
        assert!(!meters[0].lufs.get().is_nan());
    }

    /// Gives `v` on the left in sample 2 of its first block, otherwise passes through.
    struct Once(f32, AtomicBool);
    impl Processor for Once {
        fn prepare(&self, _: f64, _: usize) {}
        fn process(&self, l: &mut [f32], _: &mut [f32]) {
            if !self.1.swap(true, Ordering::Relaxed) {
                l[2] = self.0;
            }
        }
        fn state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn set_state(&self, _: &[u8]) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    /// A one-pole low-pass on the key, or without one on the left: one NaN stays in it for good.
    #[derive(Default)]
    struct Pole(AtomicF32);
    impl Processor for Pole {
        fn prepare(&self, _: f64, _: usize) {}
        fn process(&self, l: &mut [f32], r: &mut [f32]) {
            self.process_with_sidechain(l, r, None);
        }
        fn process_with_sidechain(&self, l: &mut [f32], r: &mut [f32], sc: Option<(&[f32], &[f32])>) {
            for i in 0..l.len() {
                let x = sc.map_or(l[i], |(key, _)| key[i]);
                self.0.set(self.0.get() + (x - self.0.get()) * 0.5);
                l[i] = self.0.get();
                r[i] = l[i];
            }
        }
        fn state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn set_state(&self, _: &[u8]) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn invalid(d: &DeviceRef) -> u64 {
        d.invalid.blocks.load(Ordering::Relaxed)
    }

    #[test]
    fn a_filter_recovers_from_the_device_before_it_which_alone_is_counted() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for racked in [false, true] {
                let devs = [
                    gain(1.0),
                    dev(Once(bad, AtomicBool::new(false))),
                    dev(Pole::default()),
                    gain(1.0),
                ];
                let mut t = track(1);
                t.slots = if racked {
                    vec![Slot::Rack {
                        enabled: true,
                        chains: vec![chain(devs.to_vec())],
                    }]
                } else {
                    devs.iter().cloned().map(Slot::Dev).collect()
                };
                let mut e = engine(vec![t, master(2)], 32);
                run(&mut e, &[0.5, 0.5], 2, 32, &[]);
                let o = run(&mut e, &[0.5, 0.5], 2, 32, &[]);
                assert!(o.iter().flatten().all(|v| close(*v, 0.5)), "{bad} {racked}: {o:?}");
                assert_eq!(devs.each_ref().map(invalid), [0, 1, 0, 0], "{bad} {racked}");
            }
        }
    }

    /// The first device, a sidechain key and another strip's key get clean audio when the
    /// strip's input is broken, and no device is blamed for it.
    #[test]
    fn broken_input_reaches_no_device_and_blames_none() {
        let filters: [DeviceRef; 3] = std::array::from_fn(|_| dev(Pole::default()));
        let mut t = track(1);
        t.slots = vec![
            Slot::Dev(filters[0].clone()),
            Slot::Sidechain {
                dev: Some(filters[1].clone()),
                source: 0,
            },
        ];
        let mut key = track(2);
        key.slots = vec![Slot::Sidechain {
            dev: Some(filters[2].clone()),
            source: 3,
        }];
        // Without devices, so its post-device tap carries its input.
        let mut e = engine(vec![t, key, track(3), master(4)], 32);
        let mut input = vec![0.5; 32];
        input[3..6].copy_from_slice(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY]);
        run_bufs(&mut e, &[input.clone(), input], 2, 32, &[]);
        run(&mut e, &[0.5, 0.5], 2, 32, &[]);
        for d in &filters {
            let state = d.imp.as_any().downcast_ref::<Pole>().unwrap().0.get();
            assert!(close(state, 0.5), "{state}");
            assert_eq!(invalid(d), 0);
        }
    }

    #[test]
    fn nonfinite_gaps_are_bridged() {
        let (nan, inf) = (f32::NAN, f32::INFINITY);
        // Long enough for the vector code and its remainder.
        for at in 0..19 {
            for bad in [nan, inf, -inf] {
                let mut x = [0.5f32; 19];
                assert!(!remove_nonfinite(&mut x));
                x[at] = bad;
                assert!(remove_nonfinite(&mut x));
                let expected = if at == 0 || at == 18 { 0.25 } else { 0.5 };
                assert_eq!(x[at], expected);
                assert_eq!(
                    x.iter().filter(|v| **v == 0.5).count(),
                    if expected == 0.5 { 19 } else { 18 }
                );
            }
        }
        let mut x = [1.0, nan, inf, -inf, -1.0];
        remove_nonfinite(&mut x);
        assert_eq!(x, [1.0, 0.5, 0.0, -0.5, -1.0]);
        let mut x = [nan; 9];
        remove_nonfinite(&mut x);
        assert_eq!(x, [0.0; 9]);
        let mut x = [f32::MAX, nan, nan, f32::MAX, nan, f32::MIN];
        remove_nonfinite(&mut x);
        assert!(x.iter().all(|v| v.is_finite()), "{x:?}");
    }

    /// Two loud chains whose sum overflows do not break the device after the rack.
    #[test]
    fn rack_overflow_does_not_reach_the_next_device() {
        let after = dev(Pole::default());
        let loud = || chain(vec![gain(f32::MAX)]);
        let mut t = rack(vec![loud(), loud()]);
        t.slots.push(Slot::Dev(after.clone()));
        let mut e = engine(vec![t, master(2)], 16);
        run(&mut e, &[1.0, 1.0], 2, 16, &[]);
        run(&mut e, &[0.0, 0.0], 2, 16, &[]);
        let state = after.imp.as_any().downcast_ref::<Pole>().unwrap().0.get();
        assert!(state.is_finite());
        assert_eq!(invalid(&after), 0);
    }

    /// Cost of the per-strip guard: 8 strips of 128 frames, with and without the two passes.
    /// Run with `--ignored --nocapture` in release for the numbers.
    #[test]
    #[ignore]
    fn nonfinite_guard_cost() {
        let strips: Vec<StripCfg> = (1..=8).map(track).chain([master(9)]).collect();
        let mut e = engine(strips, 128);
        let bufs: Vec<Vec<f32>> = vec![vec![0.25; 128]; 2];
        let ins: Vec<&[f32]> = bufs.iter().map(|v| v.as_slice()).collect();
        let mut outs = vec![vec![0.0f32; 128]; 2];
        let n = 200_000;
        let t0 = std::time::Instant::now();
        for _ in 0..n {
            let mut o: Vec<&mut [f32]> = outs.iter_mut().map(|v| v.as_mut_slice()).collect();
            e.process(&ins, &mut o, 128, &[]);
        }
        let per_block = t0.elapsed().as_secs_f64() / n as f64;
        let mut x = vec![0.25f32; 128];
        let t0 = std::time::Instant::now();
        for _ in 0..n * 18 {
            std::hint::black_box(remove_nonfinite(std::hint::black_box(&mut x)));
        }
        let per_pass = t0.elapsed().as_secs_f64() / (n * 18) as f64;
        eprintln!(
            "engine block (8 tracks + Master, 128 frames): {:.2} µs; one guard pass over 128 samples: {:.1} ns; 18 passes per block: {:.2} µs ({:.1} % of the block)",
            per_block * 1e6,
            per_pass * 1e9,
            per_pass * 18.0 * 1e6,
            100.0 * per_pass * 18.0 / per_block
        );
    }

    #[test]
    fn rebuild_keeps_state_of_unchanged_strips() {
        // Track 1 and 2 to the Master; a rebuild that adds a device to track 2 and moves the
        // strips must not touch track 1's signal (no fade from 0), its send ramp or its LUFS.
        let mut a = track(1);
        a.sends = vec![0.0];
        let b = track(2);
        let mut r = cfg(3, Kind::Return);
        r.out = Out::Ext(Input::Stereo(1));
        r.out_ports = Ports { off: 0, n: 4 };
        let mut m = master(4);
        m.out = Out::Ext(Input::Stereo(0));
        let cfgs = vec![a, b, r, m];
        let mut e = engine(copies(&cfgs), 8);
        for _ in 0..3 {
            run(&mut e, &[0.5, 0.5], 4, 8, &[]);
        }
        let lufs_before = format!("{:?}", e.b.strips[0].lufs);
        let mut c = copies(&cfgs);
        c.swap(0, 1);
        c[0].slots.push(Slot::Dev(gain(0.0)));
        e.install(Engine::build(c, SR, 8));
        assert_eq!(e.b.strips[1].id, 1);
        assert_eq!(
            format!("{:?}", e.b.strips[1].lufs),
            lufs_before,
            "LUFS history restarted"
        );
        let o = run(&mut e, &[0.5, 0.5], 4, 8, &[]);
        // Master: track 1 only (track 2 is silenced by its gain-0 device), steady at 0.5 from
        // the first sample. Return: track 1's send, steady too.
        assert!(o[0].iter().all(|v| close(*v, 0.5)), "fader ramp restarted: {:?}", o[0]);
        assert!(o[2].iter().all(|v| close(*v, 0.5)), "send ramp restarted: {:?}", o[2]);
        // At another rate the LUFS history restarts.
        e.install(Engine::build(copies(&cfgs), 44100.0, 8));
        assert_eq!(e.b.strips[0].meter.lufs.get(), f32::NEG_INFINITY);
    }

    fn direct(input: Input, in_ports: Ports) -> Vec<StripCfg> {
        let mut t = track(1);
        t.input = input;
        t.in_ports = in_ports;
        vec![t, master(2)]
    }

    #[test]
    fn inputs_and_ports() {
        let ins = [0.1, 0.2, 0.3, 0.4, 0.5];
        let p = Ports { off: 0, n: 4 };
        let mut e = engine(direct(Input::Mono(1), p), 64);
        assert_eq!(steady(&mut e, &ins, 2), vec![0.2, 0.2]);
        let mut e = engine(direct(Input::Stereo(1), p), 64);
        assert_eq!(steady(&mut e, &ins, 2), vec![0.3, 0.4]);
        // Channel 3 is past the device's 3 channels: silence on that side.
        let mut e = engine(direct(Input::Stereo(1), Ports { off: 0, n: 3 }), 64);
        assert_eq!(steady(&mut e, &ins, 2), vec![0.3, 0.0]);
        let mut e = engine(direct(Input::Mono(9), p), 64);
        assert_eq!(steady(&mut e, &ins, 2), vec![0.0, 0.0]);
        let mut e = engine(direct(Input::None, p), 64);
        assert_eq!(steady(&mut e, &ins, 2), vec![0.0, 0.0]);
        // Second device at flat channels 2..4.
        let mut e = engine(direct(Input::Stereo(0), Ports { off: 2, n: 2 }), 64);
        assert_eq!(steady(&mut e, &ins, 2), vec![0.3, 0.4]);
        // Device not connected.
        let mut e = engine(direct(Input::Stereo(0), Ports { off: 2, n: 0 }), 64);
        assert_eq!(steady(&mut e, &ins, 2), vec![0.0, 0.0]);
        // Flat channel list shorter than the ports claim: silence, no panic.
        let mut e = engine(direct(Input::Stereo(0), Ports { off: 4, n: 2 }), 64);
        assert_eq!(steady(&mut e, &ins, 2), vec![0.5, 0.0]);
    }

    #[test]
    fn ext_outputs_and_out_ports() {
        let mk = |out: Out, ports: Ports| {
            let mut t = track(1);
            t.out = out;
            t.out_ports = ports;
            let mut m = master(2);
            m.out = Out::Ext(Input::None);
            vec![t, m]
        };
        let ins = [1.0, 0.5];
        let mut e = engine(mk(Out::Ext(Input::Stereo(0)), Ports { off: 2, n: 2 }), 64);
        assert_eq!(steady(&mut e, &ins, 4), vec![0.0, 0.0, 1.0, 0.5]);
        let mut e = engine(mk(Out::Ext(Input::Mono(1)), Ports { off: 0, n: 4 }), 64);
        assert_eq!(steady(&mut e, &ins, 4), vec![0.0, 0.75, 0.0, 0.0]);
        let mut e = engine(mk(Out::Ext(Input::Stereo(1)), Ports { off: 0, n: 2 }), 64);
        assert_eq!(steady(&mut e, &ins, 4), vec![0.0; 4]);
        let mut e = engine(mk(Out::SendsOnly, Ports { off: 0, n: 2 }), 64);
        assert_eq!(steady(&mut e, &ins, 4), vec![0.0; 4]);
        // Out-of-range flat channel: dropped without panic.
        let mut e = engine(mk(Out::Ext(Input::Stereo(0)), Ports { off: 3, n: 2 }), 64);
        assert_eq!(steady(&mut e, &ins, 4), vec![0.0, 0.0, 0.0, 1.0]);
        // No clipping at the outputs.
        let mut t = track(1);
        t.vol = 6.0;
        let mut e = engine(vec![t, master(2)], 64);
        assert!(steady(&mut e, &[1.0, 1.0], 2)[0] > 1.9);
    }

    /// Track (vol -6 dB, hard left) -> return A (pre, out ch 0/1) and return B (post, ch 2/3).
    fn send_setup() -> Vec<StripCfg> {
        let mut t = track(1);
        t.vol = 20.0 * 0.5f32.log10();
        t.pan = -1.0;
        t.out = Out::SendsOnly;
        t.sends = vec![0.0, 0.0];
        let mut a = cfg(2, Kind::Return);
        a.pre = true;
        a.out = Out::Ext(Input::Stereo(0));
        a.out_ports = Ports { off: 0, n: 4 };
        let mut b = cfg(3, Kind::Return);
        b.out = Out::Ext(Input::Stereo(1));
        b.out_ports = Ports { off: 0, n: 4 };
        let mut m = master(4);
        m.out = Out::Ext(Input::None);
        vec![t, a, b, m]
    }

    #[test]
    fn sends_pre_and_post_by_return_flag() {
        let mut e = engine(send_setup(), 64);
        let o = steady(&mut e, &[1.0, 1.0], 4);
        let (_, gr) = pan_gains(-1.0);
        assert!(close(o[0], 1.0) && close(o[1], 1.0), "pre ignores fader and pan: {o:?}");
        assert!(close(o[2], 0.5) && close(o[3], 0.5 * gr), "post follows them: {o:?}");
        // The track's own `pre` flag does not matter.
        let mut c = send_setup();
        c[0].pre = true;
        let mut e = engine(c, 64);
        assert!(close(steady(&mut e, &[1.0, 1.0], 4)[2], 0.5));
        // After install the send and the return's fader both ramp from 0: (k/m)².
        let mut e = engine(send_setup(), 4);
        let o = run(&mut e, &[1.0, 1.0], 4, 4, &[]);
        assert_eq!(o[0], vec![0.0, 0.0625, 0.25, 0.5625]);
    }

    #[test]
    fn muted_or_solo_excluded_track_sends_nothing() {
        let mut c = send_setup();
        c[0].active = false;
        let mut e = engine(c, 64);
        assert_eq!(steady(&mut e, &[1.0, 1.0], 4), vec![0.0; 4]);
        let mut c = send_setup();
        let mut other = track(9);
        other.solo = true;
        other.sends = vec![-70.0, -70.0];
        c.insert(0, other);
        let mut e = engine(c, 64);
        assert_eq!(steady(&mut e, &[1.0, 1.0], 4), vec![0.0; 4]);
    }

    /// [G1 (group), T2 in G1, G3 (group) in G1, T4 in G3, T5, master].
    fn solo_setup() -> Vec<StripCfg> {
        let mut t2 = track(2);
        t2.parent = 1;
        let mut g3 = cfg(3, Kind::Group);
        g3.parent = 1;
        let mut t4 = track(4);
        t4.parent = 3;
        vec![cfg(1, Kind::Group), t2, g3, t4, track(5), master(6)]
    }
    fn audible(e: &Engine) -> Vec<bool> {
        e.b.strips[..5].iter().map(|s| !e.any_solo || s.solo_audible).collect()
    }

    #[test]
    fn solo_with_groups() {
        let mut e = engine(solo_setup(), 64);
        assert_eq!(audible(&e), vec![true; 5]);
        // Own solo, and the groups above a soloed strip play.
        let mut c = solo_setup();
        c[3].solo = true;
        assert!(e.sync(&c));
        assert_eq!(audible(&e), vec![true, false, true, true, false]);
        // Children of a soloed group play, through nested groups.
        let mut c = solo_setup();
        c[0].solo = true;
        assert!(e.sync(&c));
        assert_eq!(audible(&e), vec![true, true, true, true, false]);
        // Solo on a Return or Master is ignored.
        let mut c = solo_setup();
        c[5].solo = true;
        assert!(e.sync(&c));
        assert!(!e.any_solo);
        // Audio: soloed T5 alone is heard (each track 1.0 -> master).
        let mut c = solo_setup();
        c[4].solo = true;
        c[4].input = Input::Mono(0);
        assert!(e.sync(&c));
        assert_eq!(steady(&mut e, &[1.0, 0.0], 2), vec![1.0, 1.0]);
    }

    #[test]
    fn group_routing_and_order_rule() {
        let mut g = cfg(1, Kind::Group);
        g.vol = 20.0 * 0.5f32.log10();
        let mut t = track(2);
        t.parent = 1;
        let mut e = engine(vec![g, t, master(3)], 64);
        let o = steady(&mut e, &[1.0, 1.0], 2);
        assert!(close(o[0], 0.5), "{o:?}");
        // A group that comes later is not a parent: the track goes to the master directly.
        let mut g = cfg(2, Kind::Group);
        g.vol = -70.0;
        let mut t = track(1);
        t.parent = 2;
        let mut e = engine(vec![t, g, master(3)], 64);
        assert_eq!(e.b.strips[0].parent, None);
        assert_eq!(steady(&mut e, &[1.0, 1.0], 2), vec![1.0, 1.0]);
        // A parent id that names a track is ignored too.
        let mut t2 = track(2);
        t2.parent = 1;
        let e = engine(vec![track(1), t2, master(3)], 64);
        assert_eq!(e.b.strips[1].parent, None);
    }

    #[test]
    fn return_outputs() {
        let mk = |out: Out| {
            let mut t = track(1);
            t.out = Out::SendsOnly;
            t.sends = vec![0.0];
            let mut r = cfg(2, Kind::Return);
            r.out = out;
            r.out_ports = Ports { off: 0, n: 4 };
            let mut m = master(3);
            m.out_ports = Ports { off: 0, n: 4 };
            m.out = Out::Ext(Input::Stereo(1));
            vec![t, r, m]
        };
        let ins = [1.0, 0.5];
        let mut e = engine(mk(Out::Ext(Input::Mono(0))), 64);
        assert_eq!(steady(&mut e, &ins, 4), vec![0.75, 0.0, 0.0, 0.0]);
        let mut e = engine(mk(Out::Ext(Input::Stereo(0))), 64);
        assert_eq!(steady(&mut e, &ins, 4), vec![1.0, 0.5, 0.0, 0.0]);
        let mut e = engine(mk(Out::Ext(Input::None)), 64);
        assert_eq!(steady(&mut e, &ins, 4), vec![0.0; 4]);
        let mut e = engine(mk(Out::SendsOnly), 64);
        assert_eq!(steady(&mut e, &ins, 4), vec![0.0, 0.0, 1.0, 0.5]);
        let mut e = engine(mk(Out::Master), 64);
        assert_eq!(steady(&mut e, &ins, 4), vec![0.0, 0.0, 1.0, 0.5]);
        // An inactive return is silent; solo elsewhere does not mute it.
        let mut c = mk(Out::Master);
        c[1].active = false;
        let mut e = engine(c, 64);
        assert_eq!(steady(&mut e, &ins, 4), vec![0.0; 4]);
        let mut c = mk(Out::Master);
        c[0].solo = true;
        let mut e = engine(c, 64);
        assert_eq!(steady(&mut e, &ins, 4), vec![0.0, 0.0, 1.0, 0.5]);
    }

    #[test]
    fn master_ignores_active_and_solo() {
        let mut m = master(2);
        m.active = false;
        m.solo = true;
        let mut e = engine(vec![track(1), m], 64);
        assert!(!e.any_solo);
        assert_eq!(steady(&mut e, &[1.0, 0.5], 2), vec![1.0, 0.5]);
    }

    #[test]
    fn device_on_off_and_empty_slot() {
        let g = gain(2.0);
        let mut t = track(1);
        t.slots = vec![Slot::Empty, Slot::Dev(g.clone())];
        let mut e = engine(vec![t, master(2)], 64);
        assert_eq!(steady(&mut e, &[0.25, 0.25], 2), vec![0.5, 0.5]);
        g.set_on(false);
        assert_eq!(steady(&mut e, &[0.25, 0.25], 2), vec![0.25, 0.25]);
    }

    #[test]
    fn inactive_strip_stops_its_chain_after_fading() {
        let g = gain(1.0);
        let mut t = track(1);
        t.active = false;
        t.slots = vec![Slot::Dev(g.clone())];
        let mut e = engine(vec![t, master(2)], 64);
        run(&mut e, &[1.0, 1.0], 2, 64, &[]);
        assert_eq!(calls(&g), 0, "current gains are 0 after install: not alive");
    }

    fn rack(chains: Vec<Chain>) -> StripCfg {
        let mut t = track(1);
        t.slots = vec![Slot::Rack { enabled: true, chains }];
        t
    }
    fn chain(devs: Vec<DeviceRef>) -> Chain {
        Chain {
            vol: 0.0,
            pan: 0.0,
            active: true,
            devs: devs
                .into_iter()
                .map(|dev| RackSlot {
                    dev: Some(dev),
                    sidechain: None,
                })
                .collect(),
        }
    }

    #[test]
    fn rack_sum_and_inactive_chain_fade() {
        let g2 = gain(1.0);
        let cfgs = vec![rack(vec![chain(vec![gain(1.0)]), chain(vec![g2.clone()])]), master(2)];
        let mut e = engine(copies(&cfgs), 4);
        run(&mut e, &[0.5, 0.5], 2, 4, &[]);
        // Two identical chains: +6 dB (x2), no compensation.
        assert_eq!(run(&mut e, &[0.5, 0.5], 2, 4, &[])[0], vec![1.0; 4]);
        let mut c = copies(&cfgs);
        if let Slot::Rack { chains, .. } = &mut c[0].slots[0] {
            chains[1].active = false;
        }
        assert!(e.sync(&c));
        let before = calls(&g2);
        let o = run(&mut e, &[0.5, 0.5], 2, 4, &[]);
        assert_eq!(o[0], vec![1.0, 0.875, 0.75, 0.625]);
        assert_eq!(run(&mut e, &[0.5, 0.5], 2, 4, &[])[0], vec![0.5; 4]);
        assert_eq!(calls(&g2), before + 2, "an inactive chain still runs");
        // Chain volume and pan.
        if let Slot::Rack { chains, .. } = &mut c[0].slots[0] {
            chains[1].active = true;
            chains[1].vol = -70.0;
            chains[0].pan = 1.0;
        }
        assert!(e.sync(&c));
        let o = steady(&mut e, &[0.5, 0.5], 2);
        assert!(o[0].abs() < 1e-6 && close(o[1], 0.5), "{o:?}");
        // A disabled rack passes the signal through.
        if let Slot::Rack { enabled, .. } = &mut c[0].slots[0] {
            *enabled = false;
        }
        assert!(e.sync(&c));
        assert_eq!(steady(&mut e, &[0.5, 0.5], 2), vec![0.5, 0.5]);
        // A rack with no chains passes the signal through.
        let mut e = engine(vec![rack(vec![]), master(2)], 4);
        assert_eq!(steady(&mut e, &[0.5, 0.5], 2), vec![0.5, 0.5]);
    }

    #[test]
    fn meters_peak_and_lufs() {
        let mut t = track(1);
        t.vol = 20.0 * 0.5f32.log10();
        let meter = t.meter.clone();
        meter.lufs.set(3.0);
        let mut e = engine(vec![t, master(2)], 64);
        assert_eq!(meter.lufs.get(), f32::NEG_INFINITY, "install resets LUFS");
        run(&mut e, &[1.0, -0.8], 2, 64, &[]);
        meter.peak[0].swap(0.0);
        meter.peak[1].swap(0.0);
        run(&mut e, &[1.0, -0.8], 2, 64, &[]);
        assert!(close(meter.peak[0].get(), 0.5) && close(meter.peak[1].get(), 0.4));
    }

    /// Full-scale 1 kHz sine on L and R through a unity track. Expected, from the K-weighting
    /// formulas: 10·log10((0.5 + 0.5)·|H_shelf|²·|H_hp|²) − 0.691 at 1 kHz, which is ≈ 0.00 LUFS.
    #[test]
    fn lufs_of_full_scale_1k_sine() {
        use crate::dsp::lufs::{highpass_coefs, shelf_coefs};
        let w = 2.0 * std::f64::consts::PI * 1000.0 / SR;
        let mag2 = |c: [f64; 5]| {
            let z1 = (w.cos(), -w.sin());
            let z2 = ((2.0 * w).cos(), -(2.0 * w).sin());
            let (nr, ni) = (c[0] + c[1] * z1.0 + c[2] * z2.0, c[1] * z1.1 + c[2] * z2.1);
            let (dr, di) = (1.0 + c[3] * z1.0 + c[4] * z2.0, c[3] * z1.1 + c[4] * z2.1);
            (nr * nr + ni * ni) / (dr * dr + di * di)
        };
        let expected = 10.0 * (mag2(shelf_coefs(SR)) * mag2(highpass_coefs(SR))).log10() - 0.691;
        assert!(expected.abs() < 0.02, "{expected}");
        let t = track(1);
        let meter = t.meter.clone();
        let mut e = engine(vec![t, master(2)], 128);
        let n = 512;
        for b in 0..(4 * 48000 / n) {
            let x: Vec<f32> = (0..n).map(|k| (w * (b * n + k) as f64).sin() as f32).collect();
            run_bufs(&mut e, &[x.clone(), x], 2, n, &[]);
        }
        let v = meter.lufs.get() as f64;
        assert!((v - expected).abs() < 0.01, "measured {v}, expected {expected}");
    }

    /// One call of 1000 frames with max_block 128 equals the same audio fed in calls of 128
    /// frames exactly. With calls of another size the first fade-in lasts the first call's
    /// first sub-block instead (100 vs 128 frames); from frame 128 on both are equal.
    #[test]
    fn sub_blocking() {
        let mk = || {
            let mut t = track(1);
            t.slots = vec![Slot::Dev(gain(0.7))];
            engine(vec![t, master(2)], 128)
        };
        let sig: Vec<f32> = (0..1000).map(|k| (k as f32 * 0.01).sin()).collect();
        let whole = run_bufs(&mut mk(), &[sig.clone(), sig.clone()], 2, 1000, &[]);
        for size in [128usize, 100] {
            let mut e = mk();
            let mut got = [Vec::new(), Vec::new()];
            for c in sig.chunks(size) {
                let o = run_bufs(&mut e, &[c.to_vec(), c.to_vec()], 2, c.len(), &[]);
                got[0].extend_from_slice(&o[0]);
                got[1].extend_from_slice(&o[1]);
            }
            let from = if size == 128 { 0 } else { 128 };
            assert_eq!(got[0][from..], whole[0][from..], "size {size}");
            assert_eq!(got[1][from..], whole[1][from..], "size {size}");
        }
    }

    fn midi_setup(ch: u8) -> (Vec<StripCfg>, DeviceRef, DeviceRef, DeviceRef) {
        let (a, b, off) = (dev(Rec::default()), dev(Rec::default()), dev(Rec::default()));
        off.set_on(false);
        let mut t = track(1);
        t.midi = Some(ch);
        t.slots = vec![
            Slot::Dev(a.clone()),
            Slot::Dev(off.clone()),
            Slot::Rack {
                enabled: true,
                chains: vec![chain(vec![b.clone()])],
            },
        ];
        (vec![t, master(2)], a, b, off)
    }

    #[test]
    fn midi_track_filter_delivery_and_cap() {
        let (c, a, b, off) = midi_setup(2);
        let mut e = engine(c, 128);
        let ev = [[0x90, 60, 100], [0x91, 61, 100], [0xB1, 7, 3], [0x80, 60, 0]];
        // Audio input is replaced by silence; events only in the first sub-block.
        let o = run(&mut e, &[1.0, 1.0], 2, 300, &ev);
        assert!(o.iter().flatten().all(|&v| v == 0.0));
        let want = vec![vec![[0x91, 61, 100], [0xB1, 7, 3]]];
        assert_eq!(rec(&a), want);
        assert_eq!(rec(&b), want, "devices in rack chains get MIDI");
        assert!(rec(&off).is_empty(), "disabled devices get nothing");
        // All channels; at most 256 per block.
        let (c, a, _, _) = midi_setup(0);
        let mut e = engine(c, 128);
        let many: Vec<[u8; 3]> = (0..300).map(|k| [0xB0 | (k % 16) as u8, 1, (k % 128) as u8]).collect();
        run(&mut e, &[0.0, 0.0], 2, 128, &many);
        let r = rec(&a);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0], many[..256].to_vec());
    }

    #[test]
    fn midi_track_release_on_switch_off() {
        for ch in [0u8, 1] {
            let (c, a, b, _) = midi_setup(ch);
            let mut e = engine(copies(&c), 64);
            // Held: 60 and 62 on channel 0, 70 on channel 3; 64 pressed and released.
            let ev = [
                [0x90, 60, 100],
                [0x90, 62, 1],
                [0x93, 70, 90],
                [0x90, 64, 9],
                [0x90, 64, 0],
            ];
            run(&mut e, &[0.0, 0.0], 2, 64, &ev);
            let mut c2 = copies(&c);
            c2[0].active = false;
            assert!(e.sync(&c2));
            run(&mut e, &[0.0, 0.0], 2, 64, &[[0x90, 1, 1]]);
            run(&mut e, &[0.0, 0.0], 2, 64, &[]);
            let mut want: Vec<[u8; 3]> = (0..16u8).map(|c| [0xB0 | c, 64, 0]).collect();
            want.extend([[0x80, 60, 0], [0x80, 62, 0], [0x83, 70, 0]]);
            if ch == 1 {
                want.retain(|e| e[0] & 0x0F == 0);
            }
            let r = rec(&a);
            assert_eq!(r.len(), 2, "events, then the release list once");
            assert_eq!(r[1], want);
            assert_eq!(rec(&b).len(), 2);
            // Switching back on: nothing pending is replayed.
            assert!(e.sync(&c));
            run(&mut e, &[0.0, 0.0], 2, 64, &[]);
            assert_eq!(rec(&a).len(), 2);
            assert_eq!(e.b.strips[0].held, [0; 16]);
        }
    }

    #[test]
    fn sync_rejects_structural_mismatch() {
        let g = gain(1.0);
        let mut t = rack(vec![chain(vec![g.clone()])]);
        t.slots.push(Slot::Dev(g.clone()));
        t.sends = vec![0.0];
        let base = vec![t, cfg(5, Kind::Return), master(2)];
        let mut e = engine(copies(&base), 64);
        let check = |e: &mut Engine, f: &dyn Fn(&mut Vec<StripCfg>)| {
            let mut c = copies(&base);
            c[0].vol = -20.0;
            f(&mut c);
            assert!(!e.sync(&c));
            assert_eq!(e.b.strips[0].vol, 0.0, "nothing changed");
        };
        check(&mut e, &|c| {
            c.pop();
        });
        check(&mut e, &|c| c[0].id = 9);
        check(&mut e, &|c| c[0].kind = Kind::Group);
        check(&mut e, &|c| c[0].sends.push(0.0));
        check(&mut e, &|c| c[0].slots[1] = Slot::Empty);
        check(&mut e, &|c| c[0].slots[1] = Slot::Dev(gain(1.0)));
        check(&mut e, &|c| c[0].slots.push(Slot::Empty));
        check(&mut e, &|c| {
            if let Slot::Rack { chains, .. } = &mut c[0].slots[0] {
                chains.push(chain(vec![]));
            }
        });
        check(&mut e, &|c| {
            if let Slot::Rack { chains, .. } = &mut c[0].slots[0] {
                chains[0].devs.push(RackSlot {
                    dev: Some(g.clone()),
                    sidechain: None,
                });
            }
        });
        let mut c = copies(&base);
        c[0].vol = -20.0;
        assert!(e.sync(&c));
        assert_eq!(e.b.strips[0].vol, -20.0);
    }

    #[test]
    fn apply_map_rules() {
        let g = gain(1.0);
        let mut t = track(1);
        t.sends = vec![-70.0];
        t.slots = vec![
            Slot::Dev(g.clone()),
            Slot::Rack {
                enabled: true,
                chains: vec![],
            },
            Slot::Empty,
        ];
        let mut e = engine(vec![t, cfg(2, Kind::Return), master(3)], 64);
        let map = |target| Map {
            msg: [0xB0, 1],
            target,
            min: 0.0,
            max: 1.0,
        };
        let cc = 0xB0;
        let on = 0x90;
        let st = |e: &Engine| (e.b.strips[0].vol, e.b.strips[0].pan, e.b.strips[0].sends[0]);

        e.apply_map(&map(Target::Vol(1)), cc, 127);
        assert!(close(st(&e).0, 6.0));
        e.apply_map(&map(Target::Vol(1)), cc, 0);
        assert_eq!(st(&e).0, -70.0);
        e.apply_map(&map(Target::Vol(1)), on, 5);
        assert_eq!(st(&e).0, 0.0);
        e.apply_map(&map(Target::Vol(1)), on, 5);
        assert_eq!(st(&e).0, -70.0);
        // min > max inverts.
        e.apply_map(
            &Map {
                msg: [0xB0, 1],
                target: Target::Vol(1),
                min: 1.0,
                max: 0.0,
            },
            cc,
            127,
        );
        assert_eq!(st(&e).0, -70.0);

        e.apply_map(&map(Target::Pan(1)), cc, 0);
        assert_eq!(st(&e).1, -1.0);
        e.apply_map(&map(Target::Pan(1)), cc, 127);
        assert_eq!(st(&e).1, 1.0);
        e.apply_map(&map(Target::Pan(1)), on, 64);
        assert_eq!(st(&e).1, 0.0);

        e.apply_map(&map(Target::Send(1, 0)), cc, 127);
        assert!(st(&e).2.abs() < 1e-4, "max is 0 dB: {}", st(&e).2);
        e.apply_map(&map(Target::Send(1, 0)), on, 1);
        assert_eq!(st(&e).2, -70.0);
        e.apply_map(&map(Target::Send(1, 0)), on, 1);
        assert_eq!(st(&e).2, 0.0);
        e.apply_map(&map(Target::Send(1, 5)), cc, 0);

        e.apply_map(&map(Target::Active(1)), cc, 0);
        assert!(e.b.strips[0].active);
        e.apply_map(&map(Target::Active(1)), cc, 1);
        assert!(!e.b.strips[0].active);
        e.apply_map(&map(Target::Active(1)), on, 1);
        assert!(e.b.strips[0].active);
        e.apply_map(&map(Target::Active(3)), cc, 1);
        assert!(e.b.strips[2].active, "the Master has no activator");

        e.apply_map(&map(Target::Solo(1)), cc, 0);
        assert!(!e.any_solo);
        e.apply_map(&map(Target::Solo(1)), cc, 127);
        assert!(e.any_solo && e.b.strips[0].solo_audible);
        e.apply_map(&map(Target::Solo(1)), on, 1);
        assert!(!e.any_solo);
        e.apply_map(&map(Target::Solo(2)), on, 1);
        e.apply_map(&map(Target::Solo(3)), on, 1);
        assert!(!e.b.strips[1].solo && !e.b.strips[2].solo && !e.any_solo);

        e.apply_map(&map(Target::DevOn(1, 0)), cc, 0);
        assert!(g.is_on());
        e.apply_map(&map(Target::DevOn(1, 0)), cc, 1);
        assert!(!g.is_on());
        e.apply_map(&map(Target::DevOn(1, 1)), on, 1);
        assert!(matches!(e.b.strips[0].slots[1], RtSlot::Rack { enabled: false, .. }));
        e.apply_map(&map(Target::DevOn(1, 2)), on, 1);
        e.apply_map(&map(Target::DevOn(1, 9)), on, 1);
        e.apply_map(&map(Target::Vol(42)), cc, 1);
    }

    /// A program change has no value (its third byte is 0) and acts like a pressed key.
    #[test]
    fn program_change_presses_every_target() {
        let g = gain(1.0);
        let mut t = track(1);
        t.sends = vec![-70.0];
        t.slots = vec![Slot::Dev(g.clone())];
        let mut e = engine(vec![t, cfg(2, Kind::Return), master(3)], 64);
        e.b.strips[0].pan = 0.5;
        let mut press = |target| {
            let map = Map {
                msg: [0xC0, 0],
                target,
                min: 0.2,
                max: 0.8,
            };
            e.apply_map(&map, 0xC0, 0);
            let s = &e.b.strips[0];
            (s.vol, s.pan, s.sends[0], s.active, s.solo, g.is_on())
        };
        assert_eq!(press(Target::Vol(1)).0, DB_OFF);
        assert_eq!(press(Target::Vol(1)).0, 0.0);
        assert_eq!(press(Target::Pan(1)).1, 0.0);
        assert_eq!(press(Target::Send(1, 0)).2, 0.0);
        assert_eq!(press(Target::Send(1, 0)).2, DB_OFF);
        for on in [false, true] {
            assert_eq!(press(Target::Active(1)).3, on);
            assert_eq!(press(Target::Solo(1)).4, !on);
            assert_eq!(press(Target::DevOn(1, 0)).5, on);
        }
    }

    fn parked(e: &Engine, index: usize) -> bool {
        e.b.strips[index].meter.parked.load(Ordering::Relaxed)
    }

    #[test]
    fn parking_counts_frames_including_partial_blocks() {
        assert_eq!(park_limit(-1.0, true), 0);
        assert_eq!(park_limit(48000.0, false), u64::MAX);
        assert_eq!(SILENCE.to_bits(), 0x380637bd);
        for (sr, block, frames) in [
            (44100.0, 257, 1_323_000),
            (48000.0, 64, 1_440_000),
            (96000.125, 1024, 2_880_003),
        ] {
            let mut e = Engine::new(Arc::new(AtomicF32::default()));
            e.install(Engine::build(vec![track(1), master(2)], sr, block));
            e.process(&[], &mut [], frames - 1, &[]);
            assert_eq!(e.b.strips[0].silent_samples, frames as u64 - 1);
            assert!(!parked(&e, 0));
            e.process(&[&[f32::NAN], &[-SILENCE]], &mut [], 1, &[]);
            assert!(parked(&e, 0) && parked(&e, 1));
            e.process(&[&[0.0], &[-SILENCE.next_up()]], &mut [], 1, &[]);
            assert_eq!(e.b.strips[0].silent_samples, 0);
            assert!(!parked(&e, 0) && !parked(&e, 1));
        }
    }

    #[test]
    fn parked_rack_passes_quiet_audio_and_wakes_sample_exactly() {
        let make = |enabled| {
            let a = gain(0.5);
            let b = gain(0.25);
            let mut t = rack(vec![chain(vec![a.clone()])]);
            t.slots.push(Slot::Dev(b.clone()));
            let mut e = engine(vec![t, master(2)], 64);
            e.park.store(enabled, Ordering::Relaxed);
            e.process(&[], &mut [], 1_440_000, &[]);
            (e, a, b)
        };
        let (mut e, a, b) = make(true);
        let (mut reference, _, _) = make(false);
        assert!(parked(&e, 0));
        assert!(!parked(&reference, 0));
        let before = (calls(&a), calls(&b), a.busy_ns.load(Ordering::Relaxed));
        assert!(before.2 > 0 && b.busy_ns.load(Ordering::Relaxed) > 0);
        assert_eq!(run(&mut e, &[SILENCE], 1, 64, &[])[0], [SILENCE; 64]);
        run(&mut reference, &[SILENCE], 1, 64, &[]);
        assert_eq!(before, (calls(&a), calls(&b), a.busy_ns.load(Ordering::Relaxed)));
        assert_eq!(e.b.strips[0].meter.peak[0].get(), SILENCE);
        let mut signal = vec![vec![0.0; 64], vec![0.0; 64]];
        signal[0][0] = SILENCE;
        signal[1][63] = -0.75;
        let output = run_bufs(&mut e, &signal, 2, 64, &[]);
        assert_eq!(output, run_bufs(&mut reference, &signal, 2, 64, &[]));
        assert_eq!(output[1][63], -0.75 / 8.0);
        assert!(!parked(&e, 0));
        assert_eq!(calls(&a), before.0 + 1);
        assert_eq!(calls(&b), before.1 + 1);
    }

    #[test]
    fn parking_option_counts_while_off_and_timing_skips_disabled_devices() {
        let g = gain(1.0);
        let mut t = track(1);
        t.slots.push(Slot::Dev(g.clone()));
        let mut e = engine(vec![t, master(2)], 64);
        e.park.store(false, Ordering::Relaxed);
        e.b.strips[0].silent_samples = u64::MAX - 1;
        e.process(&[], &mut [], 640, &[]);
        assert!(!parked(&e, 0));
        assert_eq!(e.b.strips[0].silent_samples, u64::MAX);
        let first = g.busy_ns.load(Ordering::Relaxed);
        assert!(first > 0);
        e.process(&[], &mut [], 640, &[]);
        let second = g.busy_ns.load(Ordering::Relaxed);
        assert!(second > first);
        e.park.store(true, Ordering::Relaxed);
        e.process(&[], &mut [], 64, &[]);
        assert!(parked(&e, 0));
        assert_eq!(calls(&g), 20);
        e.park.store(false, Ordering::Relaxed);
        g.set_on(false);
        e.process(&[], &mut [], 64, &[]);
        assert!(!parked(&e, 0));
        assert_eq!(g.busy_ns.load(Ordering::Relaxed), second);
    }

    struct Tail(AtomicF32);
    impl Processor for Tail {
        fn prepare(&self, _: f64, _: usize) {}
        fn process(&self, _: &mut [f32], r: &mut [f32]) {
            r.fill(self.0.get());
            self.0.set(self.0.get() * 0.5);
        }
        fn state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn set_state(&self, _: &[u8]) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[test]
    fn generator_runs_after_inactivity_insertion_or_enable() {
        for case in ["off", "insert", "enable"] {
            let generator = dev(Tail(AtomicF32::new(0.5)));
            let mut cfgs = vec![track(1), master(2)];
            cfgs[0].active = case != "off";
            generator.set_on(case != "enable");
            if case != "insert" {
                cfgs[0].slots.push(Slot::Dev(generator.clone()));
            }
            let mut e = engine(copies(&cfgs), 64);
            e.process(&[], &mut [], 1_440_064, &[]);
            cfgs[0].active = true;
            generator.set_on(true);
            if case == "insert" {
                cfgs[0].slots.push(Slot::Dev(generator.clone()));
                e.install(Engine::build(cfgs, SR, 64));
            } else {
                assert!(e.sync(&cfgs));
            }
            e.process(&[], &mut [], 64, &[]);
            assert!(!parked(&e, 0), "{case}");
            assert_eq!(e.b.strips[0].silent_samples, 0);
            assert_eq!(generator.imp.as_any().downcast_ref::<Tail>().unwrap().0.get(), 0.25);
        }
    }

    #[test]
    fn parameter_edit_wakes_a_parked_rack() {
        let d = dev(crate::builtin::voice::VoiceCleaner::new());
        let mut e = engine(vec![rack(vec![chain(vec![d.clone()])]), master(2)], 64);
        e.b.strips[0].silent_samples = 1_440_000;
        e.process(&[], &mut [], 64, &[]);
        assert!(parked(&e, 0));
        d.imp.params()[0].set(5.);
        e.process(&[], &mut [], 64, &[]);
        assert!(!parked(&e, 0));
        assert!(d.busy_ns.load(Ordering::Relaxed) > 0);
    }

    #[test]
    fn tail_must_finish_before_the_quiet_interval_starts() {
        let mut t = track(1);
        t.slots.push(Slot::Dev(dev(Tail(AtomicF32::new(4.0 * SILENCE)))));
        let mut e = engine(vec![t, master(2)], 64);
        // Even sound in the very last block before parking restarts the clock.
        e.b.strips[0].silent_samples = 1_440_000 - 64;
        for _ in 0..2 {
            e.process(&[], &mut [], 64, &[]);
            assert!(!parked(&e, 0));
            assert_eq!(e.b.strips[0].silent_samples, 0);
        }
        e.process(&[], &mut [], 1_440_000 - 1, &[]);
        assert!(!parked(&e, 0));
        e.process(&[], &mut [], 1, &[]);
        assert!(parked(&e, 0));
    }

    #[test]
    fn midi_wakes_on_events_and_waits_for_release() {
        let g = gain(1.0);
        let mut t = track(1);
        t.midi = Some(2);
        t.slots.push(Slot::Dev(g.clone()));
        let mut e = engine(vec![t, master(2)], 64);
        e.b.strips[0].silent_samples = 1_440_000;
        e.process(&[], &mut [], 64, &[[0x90, 60, 90]]);
        assert!(parked(&e, 0));
        e.process(&[], &mut [], 64, &[[0xb1, 7, 42]]);
        assert!(!parked(&e, 0));
        assert_eq!(calls(&g), 1);
        e.process(&[], &mut [], 64, &[[0x91, 60, 90]]);
        e.process(&[], &mut [], 1_440_064, &[]);
        assert_eq!(e.b.strips[0].silent_samples, 0);
        e.process(&[], &mut [], 64, &[[0x81, 60, 0]]);
        e.process(&[], &mut [], 1_440_000, &[]);
        assert!(parked(&e, 0));
    }

    #[test]
    fn learning_in_a_parked_rack_wakes_the_strip() {
        use crate::builtin::gate::AdaptiveGate;
        let d = dev(AdaptiveGate::new());
        let gate = d.imp.as_any().downcast_ref::<AdaptiveGate>().unwrap();
        let mut e = engine(vec![rack(vec![chain(vec![d.clone()])]), master(2)], 64);
        e.b.strips[0].silent_samples = 1_440_000;
        e.process(&[], &mut [], 64, &[]);
        assert!(parked(&e, 0));
        gate.start_learn();
        e.process(&[], &mut [], 64, &[]);
        assert!(!parked(&e, 0));
        assert!(gate.learn_remaining_secs() < 3.0);
        assert_eq!(e.b.strips[0].silent_samples, 0);
    }

    #[test]
    fn parked_sidechain_delay_histories_advance_with_zeros() {
        let mut t = track(1);
        t.slots = vec![Slot::Dev(limiter()), listen(0)];
        let mut reader = track(2);
        reader.slots = vec![listen(1)];
        let mut e = engine(vec![t, reader, master(3)], 32);
        e.b.strips[0].silent_samples = 1_440_000;
        e.b.taps[0].pre.l.fill(0.75);
        e.b.taps[0].post.r.fill(0.75);
        run(&mut e, &[SILENCE, SILENCE], 2, 128, &[]);
        assert!(parked(&e, 0));
        for history in [&e.b.taps[0].pre, &e.b.taps[0].post] {
            assert!(!history.l.is_empty());
            assert!(history.l.iter().chain(&history.r).all(|&x| x == 0.0));
        }
        assert_eq!(run(&mut e, &[0.25], 2, 32, &[]), [[0.0; 32]; 2]);
    }

    #[test]
    fn cpu_load_is_smoothed() {
        let cpu = Arc::new(AtomicF32::new(0.0));
        let mut e = Engine::new(cpu.clone());
        e.install(Engine::build(vec![track(1), master(2)], SR, 64));
        run(&mut e, &[0.0, 0.0], 2, 64, &[]);
        let v = cpu.get();
        assert!(v > 0.0 && v < 0.05, "{v}");
    }
    #[test]
    fn out_of_range_map_does_not_silence_other_strips() {
        let mut e = engine(vec![track(1), track(2), master(3)], 64);
        steady(&mut e, &[0.25, 0.25], 2);
        let m = Map {
            msg: [0xB0, 7],
            target: Target::Vol(1),
            min: 100.0,
            max: 100.0,
        };
        e.apply_map(&m, 0xB0, 64);
        let o = steady(&mut e, &[0.25, 0.25], 2);
        assert!(o[0] >= 0.25 && o[1] >= 0.25, "{o:?}");
        assert!(
            e.b.strips[0].fader_lin.iter().all(|g| g.is_finite()),
            "{:?}",
            e.b.strips[0].fader_lin
        );
    }

    #[test]
    fn non_finite_levels_give_finite_gains() {
        let (nan, inf) = (f32::NAN, f32::INFINITY);
        let g = gain(1.0);
        let mk = |vol: f32, pan: f32, send: f32| {
            let mut c = chain(vec![g.clone()]);
            (c.vol, c.pan) = (vol, pan);
            let mut t = rack(vec![c]);
            (t.vol, t.pan, t.sends) = (vol, pan, vec![send]);
            vec![t, cfg(2, Kind::Return), master(3)]
        };
        let finite = |e: &Engine| {
            let s = &e.b.strips[0];
            let RtSlot::Rack { chains, .. } = &s.slots[0] else {
                unreachable!()
            };
            s.fader_lin
                .iter()
                .chain(&s.send_lin)
                .chain(&chains[0].gain_lin)
                .all(|g| g.is_finite() && *g <= db_to_lin(VOL_MAX))
        };
        let mut e = engine(mk(nan, nan, inf), 64);
        assert!(finite(&e));
        for (vol, pan, send) in [(inf, inf, nan), (-inf, -inf, -inf), (1e9, 0.0, 1e9)] {
            assert!(e.sync(&mk(vol, pan, send)));
            assert!(finite(&e), "{vol} {pan} {send}");
            let o = steady(&mut e, &[0.5, 0.5], 2);
            assert!(o.iter().all(|v| v.is_finite()), "{o:?}");
        }
        e.install(Engine::build(mk(inf, nan, inf), SR, 64));
        assert!(finite(&e));
    }

    #[test]
    fn release_list_reaches_the_track_channel_despite_notes_held_on_others() {
        let (c, a, _, _) = midi_setup(16);
        let mut e = engine(copies(&c), 64);
        let mut ev: Vec<[u8; 3]> = (0..128u8).map(|n| [0x90, n, 100]).collect();
        ev.extend((0..112u8).map(|n| [0x91, n, 100]));
        ev.push([0x9F, 60, 100]);
        run(&mut e, &[0.0, 0.0], 2, 64, &ev);
        assert_eq!(rec(&a), vec![vec![[0x9F, 60, 100]]]);
        let mut off = copies(&c);
        off[0].active = false;
        assert!(e.sync(&off));
        run(&mut e, &[0.0, 0.0], 2, 64, &[]);
        let r = rec(&a);
        assert_eq!(r.len(), 2);
        assert!(
            r[1].contains(&[0x8F, 60, 0]),
            "note 60 on channel 16 never released: {:?}",
            r[1]
        );
    }

    #[test]
    fn midi_channel_change_releases_notes_held_on_the_old_channel() {
        let (c, a, _, _) = midi_setup(1);
        let mut e = engine(copies(&c), 64);
        run(&mut e, &[0.0, 0.0], 2, 64, &[[0x90, 60, 100]]);
        let mut c2 = copies(&c);
        c2[0].midi = Some(2);
        assert!(e.sync(&c2));
        run(&mut e, &[0.0, 0.0], 2, 64, &[]);
        c2[0].active = false;
        assert!(e.sync(&c2));
        run(&mut e, &[0.0, 0.0], 2, 64, &[]);
        let all: Vec<[u8; 3]> = rec(&a).concat();
        assert!(
            all.contains(&[0x80, 60, 0]),
            "note 60 (channel 1) never released: {all:?}"
        );
        // A change whose new filter still covers a held note owes nothing for it; a rebuild
        // that changes the channel owes the same as a sync.
        let (c, _, _, _) = midi_setup(0);
        let mut e = engine(copies(&c), 64);
        run(&mut e, &[0.0, 0.0], 2, 64, &[[0x91, 5, 100], [0x92, 6, 100]]);
        let mut two = copies(&c);
        two[0].midi = Some(2);
        assert!(e.sync(&two));
        assert_eq!(e.b.strips[0].release[1..3], [0, 1 << 6]);
        assert_eq!(e.b.strips[0].held[1], 1 << 5);
        two[0].midi = Some(3);
        e.install(Engine::build(two, SR, 64));
        assert_eq!(e.b.strips[0].release[1], 1 << 5);
        assert_eq!(e.b.strips[0].held, [0; 16]);
    }

    #[test]
    fn release_list_longer_than_one_block_is_delivered_over_several() {
        let (c, a, _, _) = midi_setup(0);
        let mut e = engine(copies(&c), 64);
        // 384 held notes on channels 1 to 3, in two blocks under the cap.
        let notes = |ch: u8| (0..128u8).map(move |n| [0x90 | ch, n, 100]);
        run(
            &mut e,
            &[0.0, 0.0],
            2,
            64,
            &notes(0).chain(notes(1)).collect::<Vec<_>>(),
        );
        run(&mut e, &[0.0, 0.0], 2, 64, &notes(2).collect::<Vec<_>>());
        let mut off = copies(&c);
        off[0].active = false;
        assert!(e.sync(&off));
        for _ in 0..4 {
            run(&mut e, &[0.0, 0.0], 2, 64, &[]);
        }
        let r = rec(&a);
        assert!(r.iter().all(|l| l.len() <= MAX_EVENTS));
        let got: Vec<[u8; 3]> = r[2..].concat();
        let mut want: Vec<[u8; 3]> = (0..16u8).map(|c| [0xB0 | c, 64, 0]).collect();
        want.extend((0..3u8).flat_map(|c| (0..128u8).map(move |n| [0x80 | c, n, 0])));
        assert_eq!(got, want, "every held note released, each once");
    }

    #[test]
    fn rack_ramp_state_follows_the_rack_not_its_slot_index() {
        let r1 = Slot::Rack {
            enabled: true,
            chains: vec![chain(vec![gain(1.0)])],
        };
        let mut t = track(1);
        t.slots = vec![r1.clone()];
        let mut e = engine(vec![t, master(2)], 4);
        run(&mut e, &[0.5, 0.5], 2, 4, &[]);
        run(&mut e, &[0.5, 0.5], 2, 4, &[]);
        let mut muted = chain(vec![gain(1.0)]);
        muted.active = false;
        let mut t = track(1);
        t.slots = vec![
            Slot::Rack {
                enabled: true,
                chains: vec![muted],
            },
            r1.clone(),
        ];
        e.install(Engine::build(vec![t, master(2)], SR, 4));
        let o = run(&mut e, &[0.5, 0.5], 2, 4, &[]);
        assert_eq!(
            o[0],
            vec![0.0; 4],
            "a new rack whose only chain is off must stay silent"
        );
        // The moved rack keeps its own ramp state, and a new playing rack starts at its
        // gains: no dip.
        let mut t = track(1);
        t.slots = vec![
            Slot::Rack {
                enabled: true,
                chains: vec![chain(vec![gain(1.0)])],
            },
            r1,
        ];
        e.install(Engine::build(vec![t, master(2)], SR, 4));
        let o = run(&mut e, &[0.5, 0.5], 2, 4, &[]);
        assert_eq!(o[0], vec![0.5; 4]);
    }

    #[test]
    fn send_ramp_state_follows_the_return_when_returns_are_reordered() {
        let mk = |sends: Vec<f32>, swap: bool| {
            let mut t = track(1);
            t.out = Out::SendsOnly;
            t.sends = sends;
            let mut a = cfg(2, Kind::Return);
            a.out = Out::Ext(Input::Stereo(0));
            a.out_ports = Ports { off: 0, n: 4 };
            let mut b = cfg(3, Kind::Return);
            b.out = Out::Ext(Input::Stereo(1));
            b.out_ports = Ports { off: 0, n: 4 };
            let mut m = master(4);
            m.out = Out::Ext(Input::None);
            if swap { vec![t, b, a, m] } else { vec![t, a, b, m] }
        };
        let mut e = engine(mk(vec![0.0, DB_OFF], false), 4);
        run(&mut e, &[0.5, 0.5], 4, 4, &[]);
        run(&mut e, &[0.5, 0.5], 4, 4, &[]);
        e.install(Engine::build(mk(vec![DB_OFF, 0.0], true), SR, 4));
        let o = run(&mut e, &[0.5, 0.5], 4, 4, &[]);
        assert_eq!(o[2], vec![0.0; 4], "return B receives a send that is off");
        assert_eq!(o[0], vec![0.5; 4], "return A's send restarted its ramp");
    }

    #[test]
    fn inactive_master_still_runs_its_devices_from_the_first_block() {
        let g = gain(0.0);
        let mut m = master(2);
        m.active = false;
        m.slots = vec![Slot::Dev(g.clone())];
        let mut e = engine(vec![track(1), m], 64);
        let o = run(&mut e, &[1.0, 1.0], 2, 64, &[]);
        assert!(
            o.iter().flatten().all(|&v| v == 0.0),
            "dry signal past a muting Master device: {:?}",
            &o[0][..4]
        );
        assert_eq!(calls(&g), 1);
    }
}
