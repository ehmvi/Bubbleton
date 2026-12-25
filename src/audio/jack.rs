//! Audio and MIDI I/O through one JACK client named "Bubbleton" (PipeWire's libjack).
//! Specs: `linux-platform` sections 1 and 5 (how), `audio-devices`
//! (what the user sees: device lists, info record, failure texts, channel model).
//!
//! Model: a "device" is a JACK client name that owns physical ports. The main input device is
//! `AudioCfg::wasapi_in` ("" = no input), the main output device `AudioCfg::wasapi_out`
//! ("" = default: the first device with physical playback ports). Strips may name other devices
//! (`Strip::in_dev` / `out_dev`); those are any JACK client with matching ports (a device, a
//! virtual sink monitor, another program) and are served by extra port groups.
//!
//! The process callback locks the engine, hands it the planar port buffers in the flat order
//! described by [`Backend::ports`], and the MIDI received on the `midi_in` port.
//!
//! Port sets reach the callback without blocking it: the UI thread publishes a new immutable
//! [`RtPorts`] in a `pending` slot; the callback takes it with `try_lock` at the start of a cycle
//! and hands the previous set back in a `retired` slot, then stores the set's generation. A port
//! is unregistered only once the callback has reported a generation that no longer contains it.
use super::{CLIENT_NAME, Dev, Info, MAX_CH, MAX_EVENTS, channel_msg, denormals_off, make_info};
use crate::engine::{EngineHandle, Ports};
use crate::midi::Shared;
use crate::model::AudioCfg;
use crate::plugin::isolated;
use jack::{
    AsyncClient, AudioIn, AudioOut, Client, ClientOptions, ClientStatus, Control, Frames, MidiIn, NotificationHandler,
    Port, PortFlags, PortId, ProcessHandler, ProcessScope, Unowned,
};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Name of the short-lived client used for listing when no backend runs.
const QUERY_NAME: &str = "Bubbleton-query";
const AUDIO_TYPE: &str = "32 bit float mono audio";
const MIDI_TYPE: &str = "8 bit raw midi";

/// The reason [`Backend::start`] gives when no server is reachable.
pub const NO_SERVER: &str = "No audio server (PipeWire JACK) is running";

// ---------------------------------------------------------------------------------------------
// Pure helpers (tested without a server)

/// The client part of a JACK port name: everything before the first ':'. PipeWire port names may
/// contain more ':' after it ("Midi-Bridge:Steinberg UR22C: MIDI 1 (capture)").
fn client_of(port: &str) -> &str {
    port.split_once(':').map_or(port, |(c, _)| c)
}

/// Groups port names by client. Clients keep the order of their first port in `names`, ports
/// keep their order in `names`. The server's order is used rather than a name sort because it
/// follows the channel positions (FL, FR, FC, LFE...), which a name sort would scramble, and
/// numbered names (AUX0..AUX11) come in numeric order.
fn group_ports(names: &[String]) -> Vec<(&str, Vec<&str>)> {
    let mut out: Vec<(&str, Vec<&str>)> = Vec::new();
    for n in names {
        let c = client_of(n);
        match out.iter_mut().find(|(k, _)| *k == c) {
            Some((_, v)) => v.push(n),
            None => out.push((c, vec![n.as_str()])),
        }
    }
    out
}

/// Devices with their channel counts, `exclude`d client names left out.
fn dev_list(names: &[String], exclude: &[&str]) -> Vec<Dev> {
    group_ports(names)
        .into_iter()
        .filter(|(c, _)| !exclude.contains(c))
        .map(|(c, v)| Dev {
            name: c.to_string(),
            channels: v.len(),
        })
        .collect()
}

/// The ports of one device, in server order.
fn ports_of<'a>(names: &'a [String], dev: &str) -> Vec<&'a str> {
    names
        .iter()
        .map(String::as_str)
        .filter(|n| client_of(n) == dev)
        .collect()
}

/// The output device: the named one when it has playback ports, otherwise the first device
/// with playback ports, as the original falls back to the default output (audio-devices 2.5
/// item 1). `None` = no playback device at all.
fn pick_output<'a>(playback: &'a [String], wanted: &str) -> Option<&'a str> {
    let groups = group_ports(playback);
    groups
        .iter()
        .find(|(c, _)| !wanted.is_empty() && *c == wanted)
        .or(groups.first())
        .map(|(c, _)| *c)
}

/// Offset for a new group of `n` channels in one direction: after the highest channel in use.
/// Groups that stay keep their offsets, so a running engine never writes into another device's
/// channels before the UI rebuilds it; removed groups leave holes. `None` = no room: compact.
fn next_off(main_n: usize, kept: &[(usize, usize)], n: usize) -> Option<usize> {
    let end = kept.iter().map(|&(o, k)| o + k).max().unwrap_or(0).max(main_n);
    (end + n <= MAX_CH).then_some(end)
}

/// Offsets with no holes, groups in creation order after the main group.
fn compact(main_n: usize, sizes: &[usize]) -> Vec<usize> {
    let mut off = main_n;
    sizes
        .iter()
        .map(|&n| {
            let o = off;
            off += n;
            o
        })
        .collect()
}

/// Flat range of `dev`: the main group when `dev` is "" or the main device's name, otherwise
/// the extra group of that name and direction, otherwise nothing.
fn range_of(main: (&str, usize), groups: &[(&str, usize, usize)], dev: &str) -> Ports {
    if dev.is_empty() || dev == main.0 {
        return Ports { off: 0, n: main.1 };
    }
    groups
        .iter()
        .find(|(d, _, _)| *d == dev)
        .map_or(Ports { off: 0, n: 0 }, |&(_, off, n)| Ports { off, n })
}

// ---------------------------------------------------------------------------------------------
// Listing

/// The running backend's client, for listing without opening another one.
struct Live {
    ac: AsyncClient<Notif, Proc>,
}

static LIVE: Mutex<Option<Weak<Live>>> = Mutex::new(None);

/// Runs `f` with the running backend's client, or a short-lived one that never starts a server.
/// `None` when no server is reachable.
fn with_client<R>(f: impl FnOnce(&Client) -> R) -> Option<R> {
    let live = LIVE.lock().as_ref().and_then(Weak::upgrade);
    if let Some(l) = live {
        return Some(f(l.ac.as_client()));
    }
    let (c, _) = Client::new(QUERY_NAME, ClientOptions::NO_START_SERVER).ok()?;
    Some(f(&c))
}

fn audio_ports(c: &Client, flags: PortFlags) -> Vec<String> {
    c.ports(None, Some(AUDIO_TYPE), flags)
}

/// Flags of the ports that carry audio *into* Bubbleton (`is_input`): other clients' outputs.
fn dir_flag(is_input: bool) -> PortFlags {
    if is_input {
        PortFlags::IS_OUTPUT
    } else {
        PortFlags::IS_INPUT
    }
}

/// Capture devices (`is_input`) or playback devices, in a stable order. Works with or without
/// a running [`Backend`]. Empty if no server is reachable.
pub fn devices(is_input: bool) -> Vec<Dev> {
    with_client(|c| {
        let names = audio_ports(c, dir_flag(is_input) | PortFlags::IS_PHYSICAL);
        dev_list(&names, &[CLIENT_NAME, c.name()])
    })
    .unwrap_or_default()
}

/// Every client that has audio ports in that direction (physical or not, our own client
/// excluded), for the strip "Audio From" / "Audio To" device lists.
pub fn all_sources(is_input: bool) -> Vec<Dev> {
    with_client(|c| {
        let names = audio_ports(c, dir_flag(is_input));
        dev_list(&names, &[CLIENT_NAME, c.name()])
    })
    .unwrap_or_default()
}

/// True when an audio server answers (a short-lived client opens). Never starts a server.
/// Polled about once a second while audio is down for want of a server.
pub fn server_reachable() -> bool {
    with_client(|_| ()).is_some()
}

/// Names of the MIDI inputs that can be ticked (physical MIDI capture ports), in a stable order.
pub fn midi_inputs() -> Vec<String> {
    let ports = with_client(|c| c.ports(None, Some(MIDI_TYPE), PortFlags::IS_OUTPUT | PortFlags::IS_PHYSICAL));
    let mut names: Vec<String> = ports.unwrap_or_default();
    crate::midi::clean_port_names(&mut names);
    names
}

// ---------------------------------------------------------------------------------------------
// Realtime side

/// One immutable port set as the callback sees it. `None` entries are holes (no port).
struct RtPorts {
    generation: u64,
    ins: Vec<Option<Port<Unowned>>>,
    outs: Vec<Option<Port<Unowned>>>,
}

#[derive(Default)]
struct Slots {
    /// Published by the UI thread, taken by the callback.
    pending: Option<Arc<RtPorts>>,
    /// Handed back by the callback so it never frees memory; emptied by the UI thread.
    retired: Option<Arc<RtPorts>>,
}

/// State shared by the backend, the callbacks and the reconnect thread.
struct Status {
    slots: Mutex<Slots>,
    /// Generation of the port set the callback uses.
    active_gen: AtomicU64,
    restart: AtomicBool,
    /// Frames of the last cycle, and number of cycles seen (for settling at start).
    frames: AtomicU32,
    cycles: AtomicU32,
    /// Rate reported in `Info`; 0 until known. A notification that differs asks a restart. The
    /// size may change at any time: the engine takes any, see [`Backend::follow_block`].
    sr: AtomicU32,
    /// Another client registered ports or itself (after settling); taken by `devices_changed`.
    changed: AtomicBool,
    /// Set when the [`Backend`] goes. Another thread may hold the client a moment longer: its
    /// callback must not run the engine beside the next backend.
    stopped: AtomicBool,
}

impl Status {
    fn new() -> Status {
        Status {
            slots: Mutex::new(Slots::default()),
            active_gen: AtomicU64::new(0),
            restart: AtomicBool::new(false),
            frames: AtomicU32::new(0),
            cycles: AtomicU32::new(0),
            sr: AtomicU32::new(0),
            changed: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        }
    }

    fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }
}

/// True when `port` (a full name) belongs to another client than `own`.
fn is_foreign(own: &str, port: &str) -> bool {
    client_of(port) != own
}

struct Proc {
    engine: EngineHandle,
    midi: Arc<Shared>,
    midi_port: Port<MidiIn>,
    st: Arc<Status>,
    cur: Arc<RtPorts>,
    /// Reused every cycle (empty between cycles); capacity `MAX_CH`.
    ins: Vec<&'static [f32]>,
    outs: Vec<&'static mut [f32]>,
    events: Vec<[u8; 3]>,
}

/// Empties a slice list and gives it back with the lifetime it is stored with.
fn recycle_in(mut v: Vec<&[f32]>) -> Vec<&'static [f32]> {
    v.clear();
    let mut v = std::mem::ManuallyDrop::new(v);
    // SAFETY: the vector is empty, so it holds no reference; `&[f32]` has the same layout for
    // every lifetime, and the allocation is handed over unchanged.
    unsafe { Vec::from_raw_parts(v.as_mut_ptr().cast::<&'static [f32]>(), 0, v.capacity()) }
}

fn recycle_out(mut v: Vec<&mut [f32]>) -> Vec<&'static mut [f32]> {
    v.clear();
    let mut v = std::mem::ManuallyDrop::new(v);
    // SAFETY: as in `recycle_in`.
    unsafe { Vec::from_raw_parts(v.as_mut_ptr().cast::<&'static mut [f32]>(), 0, v.capacity()) }
}

impl ProcessHandler for Proc {
    fn process(&mut self, client: &Client, ps: &ProcessScope) -> Control {
        denormals_off();
        if let Some(mut s) = self.st.slots.try_lock()
            && s.retired.is_none()
            && let Some(new) = s.pending.take()
        {
            let old = std::mem::replace(&mut self.cur, new);
            s.retired = Some(old);
            self.st.active_gen.store(self.cur.generation, Ordering::Release);
        }
        let n = ps.n_frames();
        let frames = n as usize;
        self.st.frames.store(n, Ordering::Relaxed);
        self.st.cycles.fetch_add(1, Ordering::Relaxed);
        if self.st.stopped.load(Ordering::Acquire) {
            for p in self.cur.outs.iter().flatten() {
                // SAFETY: as below.
                let b = unsafe { p.buffer(n) };
                if !b.is_null() {
                    unsafe { std::slice::from_raw_parts_mut(b as *mut f32, frames) }.fill(0.0);
                }
            }
            return Control::Continue;
        }

        // Covariance turns the stored `'static` lists into lists of this cycle's lifetime.
        let mut ins: Vec<&[f32]> = std::mem::take(&mut self.ins);
        let mut outs: Vec<&mut [f32]> = std::mem::take(&mut self.outs);
        for p in self.cur.ins.iter() {
            if ins.len() == ins.capacity() {
                break;
            }
            // SAFETY: JACK's buffer for this cycle holds `frames` samples and stays valid until
            // the callback returns; the port is ours and not unregistered while in `cur`.
            let s: &[f32] = match p.as_ref().map(|p| unsafe { p.buffer(n) }) {
                Some(b) if !b.is_null() => unsafe { std::slice::from_raw_parts(b as *const f32, frames) },
                _ => &[],
            };
            ins.push(s);
        }
        for p in self.cur.outs.iter() {
            if outs.len() == outs.capacity() {
                break;
            }
            // SAFETY: as above; every output port has its own buffer, so the slices don't alias.
            let s: &mut [f32] = match p.as_ref().map(|p| unsafe { p.buffer(n) }) {
                Some(b) if !b.is_null() => unsafe { std::slice::from_raw_parts_mut(b as *mut f32, frames) },
                _ => &mut [],
            };
            outs.push(s);
        }

        self.events.clear();
        for ev in self.midi_port.iter(ps) {
            if let Some(msg) = channel_msg(ev.bytes)
                && self.midi.from_audio(msg)
                && self.events.len() < MAX_EVENTS
            {
                self.events.push(msg);
            }
        }

        // `process` clears every output first, so ports the engine does not write are silent.
        isolated::callback_begin(ps.frames_since_cycle_start(), frames, client.sample_rate() as f64);
        self.engine.engine.lock().process(&ins, &mut outs, frames, &self.events);
        isolated::callback_end();

        self.ins = recycle_in(ins);
        self.outs = recycle_out(outs);
        Control::Continue
    }
}

struct Notif {
    st: Arc<Status>,
    /// Wakes the reconnect thread; never blocks.
    wake: crossbeam_channel::Sender<()>,
}

impl NotificationHandler for Notif {
    unsafe fn shutdown(&mut self, _: ClientStatus, _: &str) {
        self.st.restart.store(true, Ordering::Relaxed);
    }

    fn sample_rate(&mut self, _: &Client, srate: Frames) -> Control {
        fence(Ordering::SeqCst);
        let known = self.st.sr.load(Ordering::Relaxed);
        if known != 0 && known != srate {
            self.st.restart.store(true, Ordering::Relaxed);
        }
        Control::Continue
    }

    // Bubbleton's own registrations (its ports, `set_extra` groups) are ignored: they neither need
    // reconnecting nor change the device lists.
    fn client_registration(&mut self, c: &Client, name: &str, is_registered: bool) {
        if is_registered && name != c.name() {
            let _ = self.wake.try_send(());
        }
    }

    fn port_registration(&mut self, c: &Client, id: PortId, is_registered: bool) {
        if !is_registered {
            return;
        }
        // A port gone before we look is treated as foreign: one spare wake costs nothing.
        let foreign = c
            .port_by_id(id)
            .and_then(|p| p.name().ok())
            .is_none_or(|n| is_foreign(c.name(), &n));
        if foreign {
            let _ = self.wake.try_send(());
        }
    }
}

/// Connections we want, redone by a helper thread when ports appear (connecting is not allowed
/// inside a notification callback). The thread ends when the client goes (its channel closes).
/// After connecting it raises `Status::changed`, so the UI can retry `set_extra` for devices
/// that had no group.
fn spawn_reconnector(
    live: Weak<Live>,
    st: Arc<Status>,
    links: Arc<Mutex<Vec<(String, String)>>>,
    rx: crossbeam_channel::Receiver<()>,
) {
    let _ = std::thread::Builder::new()
        .name("bubbleton-jack-links".into())
        .spawn(move || {
            while rx.recv().is_ok() {
                // Devices register their ports in a burst: connect once after it.
                std::thread::sleep(Duration::from_millis(100));
                while rx.try_recv().is_ok() {}
                let Some(live) = live.upgrade() else { break };
                if st.stopped.load(Ordering::Acquire) {
                    break;
                }
                let links = links.lock().clone();
                let c = live.ac.as_client();
                for (a, b) in &links {
                    if c.port_by_name(a).is_some() && c.port_by_name(b).is_some() {
                        let _ = c.connect_ports_by_name(a, b);
                    }
                }
                st.changed.store(true, Ordering::Release);
            }
        });
}

// ---------------------------------------------------------------------------------------------
// Backend

/// Ports of one device in one direction, with the connections that feed them.
struct Group {
    serials: Vec<u32>,
    dev: String,
    is_input: bool,
    off: usize,
    ports: Vec<Port<Unowned>>,
    /// (source, destination) full port names.
    links: Vec<(String, String)>,
}

type Extra = (String, bool, Vec<u32>);

fn register_group(
    client: &Client,
    id: u32,
    dev: &str,
    is_input: bool,
    theirs: Vec<String>,
    serials: Vec<u32>,
) -> Option<Group> {
    let mut ports = Vec::new();
    let mut links = Vec::new();
    for (k, their) in theirs.iter().enumerate() {
        let short = format!("x{id}_{}_{}", if is_input { "in" } else { "out" }, k + 1);
        let reg = if is_input {
            client
                .register_port(&short, AudioIn::default())
                .map(|p| p.clone_unowned())
        } else {
            client
                .register_port(&short, AudioOut::default())
                .map(|p| p.clone_unowned())
        };
        let Ok(p) = reg else { break };
        let mine = port_name(&p);
        let link = if is_input {
            (their.clone(), mine)
        } else {
            (mine, their.clone())
        };
        if client.connect_ports_by_name(&link.0, &link.1).is_err() && !serials.is_empty() {
            let _ = client.unregister_port(p);
            break;
        }
        links.push(link);
        ports.push(p);
    }
    if !serials.is_empty() && ports.len() != serials.len() {
        for p in ports {
            let _ = client.unregister_port(p);
        }
        return None;
    }
    if ports.is_empty() {
        return None;
    }
    Some(Group {
        serials,
        dev: dev.to_string(),
        is_input,
        off: 0,
        ports,
        links,
    })
}

enum PortJob {
    Open(u32, Extra),
    Release(Group),
}

/// JACK registration and links can wait for the server. Keep that work off
/// the frame thread and only hand back fully resolved stereo groups.
struct ProgramPorts {
    tx: crossbeam_channel::Sender<PortJob>,
    rx: crossbeam_channel::Receiver<(Extra, Option<Group>)>,
    pending: Vec<Extra>,
}

impl ProgramPorts {
    fn start(live: &Arc<Live>, st: Arc<Status>) -> Self {
        let live = Arc::downgrade(live);
        let (tx, jobs) = crossbeam_channel::unbounded();
        let (result, rx) = crossbeam_channel::unbounded();
        let _ = std::thread::Builder::new()
            .name("bubbleton-jack-devices".into())
            .spawn(move || {
                for job in jobs {
                    let Some(l) = live.upgrade() else { break };
                    if st.stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let c = l.ac.as_client();
                    match job {
                        PortJob::Release(g) => {
                            for port in g.ports {
                                let _ = c.unregister_port(port);
                            }
                        }
                        PortJob::Open(id, key) => {
                            let names: Option<Vec<_>> = key.2.iter().map(|&s| foreign_port(c, s, key.1)).collect();
                            let group =
                                names.and_then(|theirs| register_group(c, id, &key.0, key.1, theirs, key.2.clone()));
                            let ready = group.is_some();
                            if result.send((key, group)).is_err() {
                                break;
                            }
                            // Missing ports retry on the next registration notification.
                            if ready {
                                st.changed.store(true, Ordering::Release);
                            }
                        }
                    }
                }
            });
        Self {
            tx,
            rx,
            pending: vec![],
        }
    }
}

fn foreign_port(c: &Client, serial: u32, input: bool) -> Option<String> {
    let p = c.port_by_id(serial)?;
    let name = p.name().ok()?;
    (is_foreign(c.name(), &name) && p.flags().ok()?.contains(dir_flag(input))).then_some(name)
}

pub struct Backend {
    // Declared first so it drops first: the callback stops before the ports below go.
    live: Arc<Live>,
    info: Info,
    max_block: usize,
    st: Arc<Status>,
    main_in: Group,
    main_out: Group,
    extra: Vec<Group>,
    program_ports: Option<ProgramPorts>,
    next_id: u32,
    /// Removed groups whose ports wait for the callback to stop using them, with the
    /// generation from which they are unused.
    graveyard: Vec<(u64, Group)>,
    generation: u64,
    midi_port: Port<Unowned>,
    midi_names: Vec<String>,
    midi_open: usize,
    links: Arc<Mutex<Vec<(String, String)>>>,
}

/// Asks the server to run our node at `sr` Hz, through PipeWire's `jack_set_sample_rate`
/// extension (not part of the JACK API; JACK2 has no way to change the rate). PipeWire applies
/// it as `node.force-rate` on our own node, as `PIPEWIRE_QUANTUM` would, without touching the
/// process environment. Returns false where the extension is missing.
fn request_rate(client: &Client, sr: u32) -> bool {
    type SetRate = unsafe extern "C" fn(*mut jack::jack_sys::jack_client_t, u32) -> libc::c_int;
    // The library jack-sys already loaded: dlopen only takes another reference to it.
    // SAFETY: libjack's initialisers already ran when it was first loaded.
    let Ok(lib) = (unsafe { libloading::Library::new("libjack.so.0") }) else {
        return false;
    };
    // SAFETY: PipeWire's libjack exports `int jack_set_sample_rate(jack_client_t*, jack_nframes_t)`.
    let Ok(f) = (unsafe { lib.get::<SetRate>(b"jack_set_sample_rate\0") }) else {
        return false;
    };
    // SAFETY: `client.raw()` is a live client for the duration of the call.
    unsafe { f(client.raw(), sr) == 0 }
}

fn port_name(p: &Port<Unowned>) -> String {
    p.name().unwrap_or_default()
}

impl Backend {
    /// Opens the client, applies sample rate and buffer size as far as the server allows,
    /// registers and connects the main ports and the MIDI port, and starts processing.
    /// The error text is the reason only; the caller shows "Audio device error: {reason}".
    pub fn start(cfg: &AudioCfg, engine: EngineHandle, midi: Arc<Shared>) -> Result<Backend, String> {
        let (client, _) =
            Client::new(CLIENT_NAME, ClientOptions::NO_START_SERVER).map_err(|_| NO_SERVER.to_string())?;

        let playback = audio_ports(&client, PortFlags::IS_INPUT | PortFlags::IS_PHYSICAL);
        let out_dev = pick_output(&playback, &cfg.wasapi_out)
            .ok_or("No output device")?
            .to_string();
        let out_targets: Vec<String> = ports_of(&playback, &out_dev).into_iter().map(String::from).collect();
        // A missing input device is not fatal (audio-devices 2.5 item 3): no input channels.
        let capture = audio_ports(&client, PortFlags::IS_OUTPUT | PortFlags::IS_PHYSICAL);
        let in_sources: Vec<String> = if cfg.wasapi_in.is_empty() {
            Vec::new()
        } else {
            ports_of(&capture, &cfg.wasapi_in)
                .into_iter()
                .map(String::from)
                .collect()
        };
        let in_sources = &in_sources[..in_sources.len().min(MAX_CH)];
        let out_targets = &out_targets[..out_targets.len().min(MAX_CH)];

        // Both requests apply to our own node only (PipeWire: node.force-quantum / node.force-rate),
        // never to the process environment. The server may refuse or round; the actual values
        // are read back below.
        if cfg.block != 0 {
            let _ = client.set_buffer_size(cfg.block as Frames);
        }
        if cfg.sr != 0 {
            let _ = request_rate(&client, cfg.sr);
        }

        let reg_err = |name: &str| format!("Could not register port '{name}'");
        let mut ins = Vec::new();
        for k in 1..=in_sources.len() {
            let name = format!("in_{k}");
            let p = client
                .register_port(&name, AudioIn::default())
                .map_err(|_| reg_err(&name))?;
            ins.push(p.clone_unowned());
        }
        let mut outs = Vec::new();
        for k in 1..=out_targets.len() {
            let name = format!("out_{k}");
            let p = client
                .register_port(&name, AudioOut::default())
                .map_err(|_| reg_err(&name))?;
            outs.push(p.clone_unowned());
        }
        let midi_port = client
            .register_port("midi_in", MidiIn::default())
            .map_err(|_| reg_err("midi_in"))?;
        let midi_unowned = midi_port.clone_unowned();

        let st = Arc::new(Status::new());
        let first = Arc::new(RtPorts {
            generation: 0,
            ins: ins.iter().map(|p| Some(p.clone_unowned())).collect(),
            outs: outs.iter().map(|p| Some(p.clone_unowned())).collect(),
        });
        let proc_ = Proc {
            engine,
            midi,
            midi_port,
            st: st.clone(),
            cur: first,
            ins: Vec::with_capacity(MAX_CH),
            outs: Vec::with_capacity(MAX_CH),
            events: Vec::with_capacity(MAX_EVENTS),
        };
        let (wake, rx) = crossbeam_channel::bounded(1);
        let notif = Notif { st: st.clone(), wake };
        let ac = client
            .activate_async(notif, proc_)
            .map_err(|_| "Could not start the audio client".to_string())?;
        let live = Arc::new(Live { ac });

        let main_in = Group {
            serials: vec![],
            dev: cfg.wasapi_in.clone(),
            is_input: true,
            off: 0,
            links: in_sources
                .iter()
                .zip(&ins)
                .map(|(s, p)| (s.clone(), port_name(p)))
                .collect(),
            ports: ins,
        };
        let main_out = Group {
            serials: vec![],
            dev: out_dev.clone(),
            is_input: false,
            off: 0,
            links: outs
                .iter()
                .zip(out_targets)
                .map(|(p, d)| (port_name(p), d.clone()))
                .collect(),
            ports: outs,
        };
        let c = live.ac.as_client();
        for (a, b) in main_in.links.iter().chain(&main_out.links) {
            let _ = c.connect_ports_by_name(a, b);
        }

        // Wait for the quantum and a requested rate to settle (they apply a few cycles later; a
        // refused rate costs the 500 ms), so that `Info` and the change detection start from
        // what is really running.
        let t0 = Instant::now();
        let mut last = (0, 0);
        while t0.elapsed() < Duration::from_millis(500) {
            std::thread::sleep(Duration::from_millis(10));
            let (f, n) = (st.frames.load(Ordering::Relaxed), st.cycles.load(Ordering::Relaxed));
            let rate_ok = cfg.sr == 0 || c.sample_rate() == cfg.sr;
            if n >= 3 && rate_ok && f == c.buffer_size() && f == last.0 && n > last.1 {
                break;
            }
            if n != last.1 {
                last = (f, n);
            }
        }
        let sr = c.sample_rate();
        let seen = st.frames.load(Ordering::Relaxed);
        let block = if seen != 0 { seen } else { c.buffer_size() } as usize;
        st.sr.store(sr, Ordering::Relaxed);
        // A change notified before this store found 0 and was ignored: look once more. With the
        // fence in the handler, either it sees the store or this sees the change.
        fence(Ordering::SeqCst);
        if c.sample_rate() != sr {
            st.restart.store(true, Ordering::Relaxed);
        }
        let info = make_info(sr, block, main_in.ports.len(), main_out.ports.len(), &out_dev);

        let links = Arc::new(Mutex::new(Vec::new()));
        *LIVE.lock() = Some(Arc::downgrade(&live));
        spawn_reconnector(Arc::downgrade(&live), st.clone(), links.clone(), rx);

        let b = Backend {
            live,
            info,
            max_block: block,
            st,
            main_in,
            main_out,
            extra: Vec::new(),
            program_ports: None,
            next_id: 1,
            graveyard: Vec::new(),
            generation: 0,
            midi_port: midi_unowned,
            midi_names: Vec::new(),
            midi_open: 0,
            links,
        };
        b.publish_links();
        Ok(b)
    }

    pub fn info(&self) -> &Info {
        &self.info
    }

    /// The size this backend started with. Devices and the engine are prepared for it, and
    /// longer callbacks are cut into pieces of it.
    pub fn max_block(&self) -> usize {
        self.max_block
    }

    /// Brings `info` up to the size the server runs at now. Another program can force one at any
    /// time and let go of it later. Our own request stays on our node, so it holds again then.
    /// True when the size changed since the last call.
    pub fn follow_block(&mut self) -> bool {
        let block = self.st.frames.load(Ordering::Relaxed) as usize;
        if block == 0 || block == self.info.block {
            return false;
        }
        let i = &self.info;
        self.info = make_info(i.sr as u32, block, i.in_ch, i.out_ch, &i.out_name);
        true
    }

    /// Match this exact client against PipeWire before using port serials.
    pub(crate) fn client_name(&self) -> &str {
        self.client().name()
    }

    fn client(&self) -> &Client {
        self.live.ac.as_client()
    }

    /// Both directions of our devices are omitted, including their monitors.
    pub(crate) fn strip_sources(&self, input: bool, view: &super::programs::View) -> Vec<Dev> {
        let c = self.client();
        let mut exclude = vec![CLIENT_NAME.to_owned(), c.name().to_owned()];
        for ((_, dir), serials) in &view.ports {
            if let Some(name) = serials
                .iter()
                .find_map(|s| foreign_port(c, *s, *dir == super::programs::Dir::Play))
            {
                exclude.push(client_of(&name).to_owned());
            }
        }
        dev_list(
            &audio_ports(c, dir_flag(input)),
            &exclude.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    }

    /// Hands the reconnect thread the full list of connections we want.
    fn publish_links(&self) {
        let ours = port_name(&self.midi_port);
        let mut v: Vec<(String, String)> = Vec::new();
        for g in [&self.main_in, &self.main_out].into_iter().chain(&self.extra) {
            // The serial worker owns these links. Retrying them by an old
            // description could connect a different device after a rename.
            if g.serials.is_empty() {
                v.extend(g.links.iter().cloned());
            }
        }
        v.extend(self.midi_names.iter().map(|n| (n.clone(), ours.clone())));
        *self.links.lock() = v;
    }

    /// Builds the port set for the current groups and hands it to the callback; waits briefly
    /// until the callback uses it, then frees what the callback handed back and unregisters the
    /// ports of removed groups that are no longer in use.
    fn publish_ports(&mut self, wait: bool) {
        self.generation += 1;
        let mut ins: Vec<Option<Port<Unowned>>> = self.main_in.ports.iter().map(|p| Some(p.clone_unowned())).collect();
        let mut outs: Vec<Option<Port<Unowned>>> =
            self.main_out.ports.iter().map(|p| Some(p.clone_unowned())).collect();
        for g in &self.extra {
            let v = if g.is_input { &mut ins } else { &mut outs };
            if v.len() < g.off + g.ports.len() {
                v.resize_with(g.off + g.ports.len(), || None);
            }
            for (k, p) in g.ports.iter().enumerate() {
                v[g.off + k] = Some(p.clone_unowned());
            }
        }
        let set = Arc::new(RtPorts {
            generation: self.generation,
            ins,
            outs,
        });
        let stale = {
            let mut s = self.st.slots.lock();
            let r = s.retired.take();
            // A set the callback never took is simply replaced.
            s.pending = Some(set);
            r
        };
        drop(stale);
        let t0 = Instant::now();
        while wait
            && self.st.active_gen.load(Ordering::Acquire) < self.generation
            && t0.elapsed() < Duration::from_millis(250)
            && !self.st.restart.load(Ordering::Relaxed)
        {
            std::thread::sleep(Duration::from_millis(2));
        }
        self.collect();
    }

    /// Frees the set the callback handed back and unregisters ports it no longer uses.
    fn collect(&mut self) {
        let stale = self.st.slots.lock().retired.take();
        drop(stale);
        let active = self.st.active_gen.load(Ordering::Acquire);
        let (done, wait): (Vec<_>, Vec<_>) = std::mem::take(&mut self.graveyard)
            .into_iter()
            .partition(|(g, _)| *g <= active);
        self.graveyard = wait;
        for (_, g) in done {
            if !g.serials.is_empty()
                && let Some(worker) = &self.program_ports
            {
                let _ = worker.tx.send(PortJob::Release(g));
                continue;
            }
            for p in g.ports {
                let _ = self.client().unregister_port(p);
            }
        }
    }

    /// Registers and connects the ports of a new group, or `None` when the device has no ports
    /// in that direction (or there is no room).
    fn make_group(&mut self, dev: &str, is_input: bool) -> Option<Group> {
        let names = audio_ports(self.client(), dir_flag(is_input));
        let own = self.client().name().to_string();
        if dev == own {
            return None;
        }
        let theirs: Vec<String> = ports_of(&names, dev).into_iter().map(String::from).collect();
        if theirs.is_empty() {
            return None;
        }
        let off = self.group_offset(is_input, theirs.len())?;
        let id = self.next_id;
        self.next_id += 1;
        let mut g = register_group(self.client(), id, dev, is_input, theirs, vec![])?;
        g.off = off;
        Some(g)
    }

    fn group_offset(&mut self, is_input: bool, n_ports: usize) -> Option<usize> {
        let main_n = if is_input {
            self.main_in.ports.len()
        } else {
            self.main_out.ports.len()
        };
        let kept: Vec<(usize, usize)> = self
            .extra
            .iter()
            .filter(|g| g.is_input == is_input)
            .map(|g| (g.off, g.ports.len()))
            .collect();
        let off = match next_off(main_n, &kept, n_ports) {
            Some(o) => o,
            None => {
                // Out of room: close the holes. Strips of moved groups play from/to the wrong
                // channels until the UI rebuilds the engine with the new `ports()`.
                let sizes: Vec<usize> = kept.iter().map(|&(_, n)| n).collect();
                let offs = compact(main_n, &sizes);
                for (g, o) in self.extra.iter_mut().filter(|g| g.is_input == is_input).zip(offs) {
                    g.off = o;
                }
                let kept: Vec<(usize, usize)> = self
                    .extra
                    .iter()
                    .filter(|g| g.is_input == is_input)
                    .map(|g| (g.off, g.ports.len()))
                    .collect();
                next_off(main_n, &kept, n_ports)?
            }
        };
        Some(off)
    }

    /// Makes the set of extra port groups equal to `wanted` (`(device name, is_input)`, without
    /// the main devices and without ""): registers and connects missing groups, removes the
    /// others, keeps existing ones. A device that does not exist gets no group.
    pub fn set_extra(&mut self, wanted: &[(String, bool)]) {
        self.set_extra_ports(&wanted.iter().map(|(d, i)| (d.clone(), *i, vec![])).collect::<Vec<_>>());
    }

    /// Non-empty serials come only from the worker after it matched this JACK
    /// client on the same server. Never resolve a strip device by description.
    pub(crate) fn set_extra_ports(&mut self, wanted: &[Extra]) {
        self.collect();
        let is_main = |dev: &str, is_input: bool, b: &Backend| {
            dev.is_empty()
                || dev
                    == if is_input {
                        b.main_in.dev.as_str()
                    } else {
                        b.main_out.dev.as_str()
                    }
        };
        let (keep, gone): (Vec<Group>, Vec<Group>) = std::mem::take(&mut self.extra).into_iter().partition(|g| {
            wanted
                .iter()
                .any(|(d, i, s)| *d == g.dev && *i == g.is_input && *s == g.serials)
                && !is_main(&g.dev, g.is_input, self)
        });
        self.extra = keep;
        let mut changed = !gone.is_empty();
        let mut wait = gone.iter().any(|g| g.serials.is_empty());
        // The worker may finish after a rename, deletion, or another device
        // taking this one's place. Only adopt a still-wanted exact match.
        while let Some((key, group)) = self.program_ports.as_ref().and_then(|w| w.rx.try_recv().ok()) {
            if let Some(worker) = &mut self.program_ports {
                worker.pending.retain(|k| k != &key);
            }
            let Some(mut g) = group else { continue };
            if wanted.contains(&key)
                && let Some(off) = self.group_offset(g.is_input, g.ports.len())
            {
                g.off = off;
                self.extra.push(g);
                changed = true;
            } else if let Some(worker) = &self.program_ports {
                let _ = worker.tx.send(PortJob::Release(g));
            }
        }
        for (dev, is_input, serials) in wanted {
            if is_main(dev, *is_input, self) || self.extra.iter().any(|g| g.dev == *dev && g.is_input == *is_input) {
                continue;
            }
            if !serials.is_empty() {
                // Registering and then discarding an oversized group would
                // keep waking us for another attempt on every graph change.
                let main = if *is_input { &self.main_in } else { &self.main_out };
                let used = main.ports.len()
                    + self
                        .extra
                        .iter()
                        .filter(|g| g.is_input == *is_input)
                        .map(|g| g.ports.len())
                        .sum::<usize>();
                if used + serials.len() > MAX_CH {
                    continue;
                }
                let key = (dev.clone(), *is_input, serials.clone());
                let worker = self
                    .program_ports
                    .get_or_insert_with(|| ProgramPorts::start(&self.live, self.st.clone()));
                if !worker.pending.contains(&key) && worker.tx.send(PortJob::Open(self.next_id, key.clone())).is_ok() {
                    self.next_id += 1;
                    worker.pending.push(key);
                }
            } else if let Some(g) = self.make_group(dev, *is_input) {
                wait = true;
                self.extra.push(g);
                changed = true;
            }
        }
        if changed {
            // Removed groups are unused from the generation published now.
            let generation = self.generation + 1;
            self.graveyard.extend(gone.into_iter().map(|g| (generation, g)));
            for (_, g) in &self.graveyard {
                if !g.serials.is_empty() {
                    continue;
                }
                for p in &g.ports {
                    let _ = self.client().disconnect(p);
                }
            }
            self.publish_ports(wait);
            self.publish_links();
        }
    }

    /// Flat channel range of a device as the engine sees it. `dev == ""` is the main device.
    /// A device without a group (unknown, not connected) gives `Ports { off: 0, n: 0 }`.
    pub fn ports(&self, dev: &str, is_input: bool) -> Ports {
        let main = if is_input { &self.main_in } else { &self.main_out };
        let groups: Vec<(&str, usize, usize)> = self
            .extra
            .iter()
            .filter(|g| g.is_input == is_input)
            .map(|g| (g.dev.as_str(), g.off, g.ports.len()))
            .collect();
        range_of((&main.dev, main.ports.len()), &groups, dev)
    }

    /// True once the server has gone away, or its sample rate changed, so the caller should
    /// drop this backend and start a new one. Polled every UI frame.
    pub fn restart_wanted(&self) -> bool {
        self.st.restart.load(Ordering::Relaxed)
    }

    /// Release retired program ports once the callback has picked up its new
    /// set, without making the UI wait for a cycle.
    pub(crate) fn collect_program_ports(&mut self) {
        if !self.graveyard.is_empty() {
            self.collect();
        }
    }

    /// True once since the last call when another client registered itself or ports (a device
    /// plugged in, a program started), counted after a 100 ms settling time. The UI then calls
    /// [`Backend::set_extra`] again so strip devices that were missing get their group.
    /// Bubbleton's own port registrations do not set it.
    pub fn devices_changed(&self) -> bool {
        self.st.take_changed()
    }

    /// Connects exactly the named MIDI inputs to our `midi_in` port. Returns one text per
    /// failure: "<name> (not connected)" when the port does not exist, "<name> (in use?)" when
    /// connecting fails.
    pub fn set_midi_inputs(&mut self, names: &[String]) -> Vec<String> {
        let ours = port_name(&self.midi_port);
        let c = self.live.ac.as_client();
        for src in self.midi_port.get_connections().unwrap_or_default() {
            if !names.contains(&src) {
                let _ = c.disconnect_ports_by_name(&src, &ours);
            }
        }
        let mut errors = Vec::new();
        let mut open = 0;
        for n in names {
            if c.port_by_name(n).is_none() {
                errors.push(format!("{n} (not connected)"));
                continue;
            }
            match c.connect_ports_by_name(n, &ours) {
                Ok(()) | Err(jack::Error::PortAlreadyConnected(..)) => open += 1,
                Err(_) => errors.push(format!("{n} (in use?)")),
            }
        }
        self.midi_open = open;
        // Ticked inputs that are absent now are connected when they appear.
        self.midi_names = names.to_vec();
        self.publish_links();
        errors
    }

    /// Number of MIDI inputs connected by the last `set_midi_inputs`.
    pub fn midi_open(&self) -> usize {
        self.midi_open
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.st.stopped.store(true, Ordering::Release);
        {
            let mut l = LIVE.lock();
            if l.as_ref()
                .is_some_and(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(&self.live)))
            {
                *l = None;
            }
        }
        // The reconnect thread or a listing may still hold the client a moment. Let it
        // close before the next backend registers a client of the same name.
        let t0 = Instant::now();
        while Arc::strong_count(&self.live) > 1 && t0.elapsed() < Duration::from_millis(200) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    /// Port names as pipewire-jack shows them on this machine (linux-platform §1).
    fn capture() -> Vec<String> {
        s(&[
            "Steinberg UR22C 0:capture_AUX0",
            "Steinberg UR22C 0:capture_AUX1",
            "Steinberg UR22C 0:capture_AUX2",
            "Steinberg UR22C 0:capture_AUX3",
            "Built-in Audio Analog Stereo:capture_FL",
            "Built-in Audio Analog Stereo:capture_FR",
        ])
    }

    #[test]
    fn client_part_is_before_first_colon() {
        assert_eq!(
            client_of("Midi-Bridge:Steinberg UR22C: MIDI 1 (capture)"),
            "Midi-Bridge"
        );
        assert_eq!(
            client_of("Steinberg UR22C Stereo Line (output):playback_FL"),
            "Steinberg UR22C Stereo Line (output)"
        );
        assert_eq!(client_of("noport"), "noport");
    }

    #[test]
    fn grouping_keeps_server_order() {
        let mut names = capture();
        // A port of the first client listed late still joins its group, after its siblings.
        names.push("Steinberg UR22C 0:capture_AUX10".into());
        let g = group_ports(&names);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].0, "Steinberg UR22C 0");
        assert_eq!(g[0].1.last(), Some(&"Steinberg UR22C 0:capture_AUX10"));
        assert_eq!(
            g[1].1,
            vec![
                "Built-in Audio Analog Stereo:capture_FL",
                "Built-in Audio Analog Stereo:capture_FR"
            ]
        );
        let d = dev_list(&names, &["Bubbleton"]);
        assert_eq!(
            d,
            vec![
                Dev {
                    name: "Steinberg UR22C 0".into(),
                    channels: 5
                },
                Dev {
                    name: "Built-in Audio Analog Stereo".into(),
                    channels: 2
                }
            ]
        );
        assert_eq!(ports_of(&names, "Built-in Audio Analog Stereo").len(), 2);
        assert!(ports_of(&names, "Steinberg").is_empty());
    }

    #[test]
    fn own_client_and_monitors() {
        let names = s(&[
            "Bubbleton:out_1",
            "Steinberg UR22C Stereo Line (output):monitor_FL",
            "Steinberg UR22C Stereo Line (output):monitor_FR",
            "Midi-Bridge:Steinberg UR22C: MIDI 1 (capture)",
        ]);
        let d = dev_list(&names, &["Bubbleton"]);
        assert_eq!(
            d[0],
            Dev {
                name: "Steinberg UR22C Stereo Line (output)".into(),
                channels: 2
            }
        );
        assert_eq!(d[1].name, "Midi-Bridge");
        assert_eq!(d.len(), 2);
    }

    #[test]
    fn offsets_keep_existing_groups_and_compact_when_full() {
        // Main has 4 channels; groups of 2 then 2 go after it.
        assert_eq!(next_off(4, &[], 2), Some(4));
        assert_eq!(next_off(4, &[(4, 2)], 2), Some(6));
        // The first group went away: the second keeps 6, a new one goes after it.
        assert_eq!(next_off(4, &[(6, 2)], 3), Some(8));
        // Empty again: back to right after main.
        assert_eq!(next_off(0, &[], 2), Some(0));
        assert_eq!(next_off(4, &[(MAX_CH - 2, 2)], 1), None);
        assert_eq!(compact(4, &[2, 3, 1]), vec![4, 6, 9]);
    }

    #[test]
    fn ranges() {
        let groups = [("Built-in Audio Analog Stereo", 4, 2), ("Firefox", 6, 2)];
        let main = ("Steinberg UR22C 0", 4);
        assert_eq!(range_of(main, &groups, ""), Ports { off: 0, n: 4 });
        assert_eq!(range_of(main, &groups, "Steinberg UR22C 0"), Ports { off: 0, n: 4 });
        assert_eq!(range_of(main, &groups, "Firefox"), Ports { off: 6, n: 2 });
        assert_eq!(range_of(main, &groups, "Nope"), Ports { off: 0, n: 0 });
        // No input device: main is empty but "" still names it.
        assert_eq!(range_of(("", 0), &[], ""), Ports { off: 0, n: 0 });
    }

    #[test]
    fn recycled_vectors_keep_capacity() {
        let v: Vec<&'static [f32]> = Vec::with_capacity(8);
        let buf = [0.0f32; 4];
        let mut w: Vec<&[f32]> = v;
        w.push(&buf);
        let v = recycle_in(w);
        assert!(v.is_empty() && v.capacity() == 8);
    }

    // ----- Server tests: run explicitly (`--ignored --test-threads=1`). They only ever output
    // silence (empty engine) and connect only what `start` connects.

    fn test_cfg() -> AudioCfg {
        // sr 0 and block 0: leave the running graph's rate and quantum alone.
        AudioCfg {
            asio: false,
            asio_driver: String::new(),
            wasapi_in: String::new(),
            wasapi_out: String::new(),
            sr: 0,
            block: 0,
        }
    }

    fn other_client_ports(pattern: &str) -> Vec<String> {
        let (c, _) = Client::new("Bubbleton-test", ClientOptions::NO_START_SERVER).expect("server");
        c.ports(Some(pattern), None, PortFlags::empty())
    }

    fn connections(name: &str) -> Vec<String> {
        let (c, _) = Client::new("Bubbleton-test", ClientOptions::NO_START_SERVER).expect("server");
        c.port_by_name(name)
            .and_then(|p| p.get_connections().ok())
            .unwrap_or_default()
    }

    #[test]
    #[ignore]
    fn server_lists() {
        let a = devices(true);
        let b = devices(true);
        assert_eq!(a, b, "order must be stable");
        eprintln!("capture devices: {a:?}");
        eprintln!("playback devices: {:?}", devices(false));
        eprintln!("all sources (in): {:?}", all_sources(true));
        eprintln!("all sources (out): {:?}", all_sources(false));
        eprintln!("midi inputs: {:?}", midi_inputs());
        assert!(!devices(false).is_empty());
    }

    #[test]
    #[ignore]
    fn server_backend_lifecycle() {
        let caps = devices(true);
        let mut cfg = test_cfg();
        if let Some(d) = caps.first() {
            cfg.wasapi_in = d.name.clone();
        }
        let b = Backend::start(&cfg, EngineHandle::new(), Shared::new());
        let mut b = b.expect("backend starts");
        let info = b.info().clone();
        eprintln!("info: {info:?}");
        let out = devices(false)
            .into_iter()
            .find(|d| d.name == info.out_name)
            .expect("output device listed");
        assert_eq!(info.out_ch, out.channels);
        assert_eq!(info.in_ch, caps.first().map_or(0, |d| d.channels));
        assert!(info.sr > 0.0 && info.block > 0);
        assert!(info.rates.contains(&(info.sr as u32)) && info.blocks.contains(&info.block));

        // Our ports exist and are connected as designed (listing goes through our client now).
        let ours = other_client_ports("^Bubbleton:");
        eprintln!("our ports: {ours:?}");
        assert!(ours.contains(&"Bubbleton:midi_in".to_string()));
        let (c, _) = Client::new("Bubbleton-test", ClientOptions::NO_START_SERVER).unwrap();
        let playback = audio_ports(&c, PortFlags::IS_INPUT | PortFlags::IS_PHYSICAL);
        let targets = ports_of(&playback, &info.out_name);
        for (k, t) in targets.iter().enumerate() {
            let conns = connections(&format!("Bubbleton:out_{}", k + 1));
            assert_eq!(conns, vec![t.to_string()], "out_{}", k + 1);
        }
        if let Some(d) = caps.first() {
            let capture = audio_ports(&c, PortFlags::IS_OUTPUT | PortFlags::IS_PHYSICAL);
            for (k, s) in ports_of(&capture, &d.name).iter().enumerate() {
                assert_eq!(connections(&format!("Bubbleton:in_{}", k + 1)), vec![s.to_string()]);
            }
        }
        drop(c);
        assert_eq!(b.ports("", false), Ports { off: 0, n: info.out_ch });
        assert_eq!(b.ports(&info.out_name, false), Ports { off: 0, n: info.out_ch });

        // Extra input group from a monitor (any non-main source).
        let src = all_sources(true)
            .into_iter()
            .find(|d| Some(&d.name) != caps.first().map(|c| &c.name));
        if let Some(src) = src {
            b.set_extra(&[(src.name.clone(), true)]);
            let r = b.ports(&src.name, true);
            eprintln!("extra {} -> {r:?}", src.name);
            assert_eq!(
                r,
                Ports {
                    off: info.in_ch,
                    n: src.channels
                }
            );
            assert_eq!(connections("Bubbleton:x1_in_1").len(), 1);
            // Same set again: nothing changes.
            b.set_extra(&[(src.name.clone(), true)]);
            assert_eq!(b.ports(&src.name, true), r);
            // Removing it unregisters its ports.
            b.set_extra(&[]);
            assert_eq!(b.ports(&src.name, true), Ports { off: 0, n: 0 });
            std::thread::sleep(Duration::from_millis(200));
            b.set_extra(&[]);
            assert!(other_client_ports("^Bubbleton:x1_").is_empty(), "extra ports removed");
        }
        // Unknown device: no group.
        b.set_extra(&[("No Such Device".into(), true)]);
        assert_eq!(b.ports("No Such Device", true), Ports { off: 0, n: 0 });

        let midi = midi_inputs();
        let mut names = midi.clone();
        names.push("Nope:nothing".into());
        let errs = b.set_midi_inputs(&names);
        eprintln!("midi errors: {errs:?}");
        assert!(errs.contains(&"Nope:nothing (not connected)".to_string()));
        assert_eq!(b.midi_open(), midi.len());
        b.set_midi_inputs(&[]);
        assert_eq!(b.midi_open(), 0);

        std::thread::sleep(Duration::from_secs(2));
        assert!(!b.restart_wanted());
        drop(b);
        std::thread::sleep(Duration::from_millis(300));
        assert!(other_client_ports("^Bubbleton:").is_empty(), "ports gone after drop");
    }

    #[test]
    #[ignore]
    fn server_missing_output_falls_back() {
        let mut cfg = test_cfg();
        cfg.wasapi_out = "No Such Device".into();
        let mut b = Backend::start(&cfg, EngineHandle::new(), Shared::new()).expect("falls back");
        let first = devices(false).into_iter().next().expect("a playback device");
        assert_eq!(b.info().out_name, first.name);
        assert_eq!(
            b.ports("", false),
            Ports {
                off: 0,
                n: first.channels
            }
        );
        // Bubbleton's own registrations (start, an extra group) do not count as a device change.
        if let Some(src) = all_sources(true).into_iter().next() {
            b.set_extra(&[(src.name, true)]);
        }
        std::thread::sleep(Duration::from_millis(300));
        assert!(!b.devices_changed());
    }

    #[test]
    fn output_choice_falls_back_to_first() {
        let pb = s(&[
            "Steinberg UR22C Stereo Line (output):playback_FL",
            "Steinberg UR22C Stereo Line (output):playback_FR",
            "Built-in Audio Analog Stereo:playback_FL",
            "Built-in Audio Analog Stereo:playback_FR",
        ]);
        assert_eq!(
            pick_output(&pb, "Built-in Audio Analog Stereo"),
            Some("Built-in Audio Analog Stereo")
        );
        assert_eq!(pick_output(&pb, ""), Some("Steinberg UR22C Stereo Line (output)"));
        assert_eq!(
            pick_output(&pb, "Unplugged Interface"),
            Some("Steinberg UR22C Stereo Line (output)")
        );
        assert_eq!(pick_output(&[], "Built-in Audio Analog Stereo"), None);
        assert_eq!(pick_output(&[], ""), None);
    }

    #[test]
    fn changed_flag_is_taken_once_and_own_ports_ignored() {
        let st = Status::new();
        assert!(!st.take_changed());
        st.changed.store(true, Ordering::Release);
        assert!(st.take_changed());
        assert!(!st.take_changed());
        assert!(!is_foreign("Bubbleton", "Bubbleton:x3_in_1"));
        assert!(!is_foreign("Bubbleton", "Bubbleton:midi_in"));
        assert!(is_foreign("Bubbleton", "Midi-Bridge:Steinberg UR22C: MIDI 1 (capture)"));
        assert!(is_foreign("Bubbleton", "Bubbleton Input 1:monitor_FL"));
    }
}
