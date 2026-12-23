//! CLAP 1.2 module discovery, device lifecycle, processing and embedded editors.
use super::clap_abi::{self as abi, *};
use super::clap_host::{Data, audio_call};
use super::vst3::{AUDIO_RUNNING, DRAIN_WAIT, now_ms};
use super::{editor, host_thread};
use crate::device::{Loaded, Processor, sidechain_block};
use crate::model::Entry;
use libloading::Library;
use parking_lot::Mutex;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

pub use super::clap_host::{LATENCY_CHANGED, PLUGIN_EDITED};

thread_local! {
    // All factory access is on the one plugin thread. Modules stay resident
    // across device removal, including unload-when-off and undo.
    static MODULES: RefCell<HashMap<PathBuf, &'static Factory>> = RefCell::default();
}

fn module(path: &str) -> Result<&'static Factory, String> {
    // The loader hands out the library already loaded for a second path to
    // the same file (a link, the same store file in two plugin folders), and
    // its entry must not be initialised twice.
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    if let Some(factory) = MODULES.with_borrow(|m| m.get(&key).copied()) {
        return Ok(factory);
    }
    let c_path = CString::new(path).map_err(|_| "Bad path")?;
    #[cfg(target_os = "linux")]
    let file = Path::new(path);
    #[cfg(target_os = "macos")]
    let file = super::bundle::module_path(Path::new(path));
    if !file.is_file() {
        return Err(format!("Could not load {path}"));
    }
    // SAFETY: clap_entry is an exported object, not a function. Never run
    // unload hooks, including after a partially successful initialization.
    let factory = unsafe {
        let lib = ManuallyDrop::new(Library::new(file).map_err(|_| format!("Could not load {path}"))?);
        let entry = lib
            .get::<*const abi::Entry>(b"clap_entry\0")
            .map_err(|_| "Not a CLAP plugin")?;
        let entry = (*entry).as_ref().ok_or("Not a CLAP plugin")?;
        if entry.version[0] != 1 {
            return Err("Not a CLAP plugin".into());
        }
        if !entry.init.is_some_and(|init| init(c_path.as_ptr())) {
            return Err("The plugin would not start".into());
        }
        let get = entry.get_factory.ok_or("Plugin has no factory")?;
        get(c"clap.plugin-factory".as_ptr())
            .cast::<Factory>()
            .as_ref()
            .ok_or("Plugin has no factory")?
    };
    MODULES.with_borrow_mut(|m| m.insert(key, factory));
    Ok(factory)
}

fn descriptors(factory: &Factory) -> Vec<&Descriptor> {
    let (Some(count), Some(get)) = (factory.count, factory.descriptor) else {
        return vec![];
    };
    // SAFETY: descriptors are owned by the resident factory. Bound the work
    // even if a damaged module returns a negative count cast to unsigned.
    unsafe {
        (0..count(factory).min(65536))
            .filter_map(|i| get(factory, i).as_ref())
            .collect()
    }
}

fn text(s: *const c_char) -> String {
    if s.is_null() {
        return String::new();
    }
    // SAFETY: non-null descriptor strings are NUL-terminated by the module.
    unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
}

/// One catalogue row per descriptor. Scans invoke this inside the probe child.
pub fn probe(path: &str) -> Vec<Entry> {
    let path = path.to_owned();
    host_thread::call(move || {
        let Ok(factory) = module(&path) else { return vec![] };
        descriptors(factory)
            .into_iter()
            .map(|d| Entry {
                name: text(d.name),
                path: path.clone(),
                cid: text(d.id),
                vst3: false,
            })
            .collect()
    })
}

impl Plugin {
    /// The caller must pair each extension name with its exact ABI type.
    pub(super) unsafe fn extension<T>(&self, id: &CStr) -> Option<&T> {
        unsafe { (self.get_extension?)(self, id.as_ptr()).cast::<T>().as_ref() }
    }

    fn channels(&self, input: bool) -> Result<Vec<usize>, String> {
        // SAFETY: query only after init, with one full output structure per call.
        unsafe {
            let Some(ports) = self.extension::<AudioPorts>(c"clap.audio-ports") else {
                return Ok(vec![]);
            };
            let (Some(count), Some(get)) = (ports.count, ports.get) else {
                return Ok(vec![]);
            };
            let n = count(self, input);
            if n > 64 {
                return Err("Too many audio ports".into());
            }
            (0..n)
                .map(|i| {
                    let mut info: PortInfo = std::mem::zeroed();
                    if !get(self, i, input, &mut info) {
                        return Ok(0);
                    }
                    if info.channel_count > 64 {
                        return Err("Too many audio channels".into());
                    }
                    Ok(info.channel_count as usize)
                })
                .collect()
        }
    }

    fn gui(&self) -> Option<&Gui> {
        // SAFETY: queried on the plugin thread after init.
        unsafe { self.extension(c"clap.gui") }
    }
}

// One flat list of channels, grouped by the counts in buffers. The pointer
// tables are allocated at prepare and refreshed without allocation per block.
#[derive(Default)]
struct Ports {
    counts: Vec<usize>,
    samples: Vec<Vec<f32>>,
    ptrs: Vec<*mut f32>,
    buffers: Vec<Buffer>,
}

impl Ports {
    fn new(counts: &[usize], block: usize) -> Self {
        let total = counts.iter().sum();
        Self {
            counts: counts.to_vec(),
            samples: (0..total).map(|_| vec![0.0; block]).collect(),
            ptrs: vec![ptr::null_mut(); total],
            buffers: counts.iter().map(|_| Buffer::default()).collect(),
        }
    }

    fn bind(&mut self, frames: usize, main: Option<(&[f32], &[f32])>, sc: Option<(&[f32], &[f32])>) {
        let mut samples = self.samples.iter_mut();
        let mut pointers = self.ptrs.as_mut_slice();
        for (port, buffer) in self.buffers.iter_mut().enumerate() {
            let input = match port {
                0 => main,
                1 => sc,
                _ => None,
            };
            // Split off a disjoint table before handing its address to C.
            // No later port reborrows the entries of an earlier one.
            let count = self.counts[port];
            let (table, rest) = pointers.split_at_mut(count);
            pointers = rest;
            for (channel, (ptr, storage)) in table.iter_mut().zip(&mut samples).enumerate() {
                let dst = &mut storage[..frames];
                match input {
                    Some((l, r)) if port == 0 && count == 1 => {
                        for i in 0..frames {
                            dst[i] = 0.5 * (l[i] + r[i]);
                        }
                    }
                    Some((l, r)) => dst.copy_from_slice(if channel == 0 { l } else { r }),
                    None => dst.fill(0.0),
                }
                *ptr = dst.as_mut_ptr();
            }
            *buffer = Buffer {
                channel_count: count as u32,
                data32: table.as_mut_ptr(),
                ..Buffer::default()
            };
        }
    }

    fn copy_main(&self, l: &mut [f32], r: &mut [f32]) {
        let Some(&count) = self.counts.first().filter(|&&n| n > 0) else {
            return;
        };
        let right = usize::from(count > 1);
        for (dst, src) in [(l, &self.samples[0]), (r, &self.samples[right])] {
            for (out, &x) in dst.iter_mut().zip(src) {
                *out = if x.is_finite() { x } else { 0.0 };
            }
        }
    }
}

// Only the audio thread touches this queue. A restart can span many blocks.
// Reserve a release for every key and pedal even after normal space runs out.
const MIDI_CAP: usize = 1024;
struct Pending {
    events: Vec<Event>,
    released: [u128; 16],
    controls: [u8; 16],
}

impl Pending {
    fn new() -> Self {
        Self {
            events: Vec::with_capacity(MIDI_CAP + 16 * (128 + 3)),
            released: [0; 16],
            controls: [0; 16],
        }
    }

    fn clear(&mut self) {
        self.events.clear();
        self.released.fill(0);
        self.controls.fill(0);
    }

    fn enqueue(&mut self, data: [u8; 3]) {
        if self.events.len() >= MIDI_CAP {
            let [status, key, value] = data;
            let ch = usize::from(status & 15);
            match (status >> 4, key, value) {
                (8, 0..=127, _) | (9, 0..=127, 0) => {
                    let bit = 1u128 << key;
                    if self.released[ch] & bit != 0 {
                        return;
                    }
                    self.released[ch] |= bit;
                }
                (11, 64, 0..=63) | (11, 120 | 123, _) => {
                    let bit = match key {
                        64 => 1,
                        120 => 2,
                        _ => 4,
                    };
                    if self.controls[ch] & bit != 0 {
                        return;
                    }
                    self.controls[ch] |= bit;
                }
                _ => return,
            }
        }
        self.events.push(event(data));
    }
}

fn event(data: [u8; 3]) -> Event {
    let [status, key, velocity] = data;
    if matches!(status >> 4, 8 | 9) {
        Event {
            note: Note {
                header: Header {
                    size: size_of::<Note>() as u32,
                    kind: u16::from(status >> 4 == 8 || velocity == 0),
                    ..Header::default()
                },
                note_id: -1,
                port: 0,
                channel: (status & 15).into(),
                key: key.into(),
                velocity: f64::from(velocity) / 127.0,
            },
        }
    } else {
        Event {
            midi: Midi {
                header: Header {
                    size: size_of::<Midi>() as u32,
                    kind: 10,
                    ..Header::default()
                },
                port: 0,
                data,
            },
        }
    }
}

// SAFETY: ctx borrows the event vector for the synchronous process/flush
// call. Both union variants start with Header at offset zero.
unsafe extern "C" fn event_count(list: *const InputEvents) -> u32 {
    unsafe { &*(*list).ctx.cast::<Vec<Event>>() }.len() as u32
}
unsafe extern "C" fn event_at(list: *const InputEvents, index: u32) -> *const Header {
    let events = unsafe { &*(*list).ctx.cast::<Vec<Event>>() };
    events
        .get(index as usize)
        .map_or(ptr::null(), |e| ptr::from_ref(e).cast())
}
unsafe extern "C" fn push(_: *const OutputEvents, header: *const Header) -> bool {
    if let Some(h) = unsafe { header.as_ref() }
        && h.space_id == 0
        && matches!(h.kind, 5 | 7)
    {
        PLUGIN_EDITED.store(true, Relaxed);
    }
    true
}

fn input_events(events: &Vec<Event>) -> InputEvents {
    InputEvents {
        ctx: ptr::from_ref(events).cast(),
        size: event_count,
        get: event_at,
    }
}
const OUTPUT: OutputEvents = OutputEvents {
    ctx: ptr::null(),
    try_push: push,
};

#[derive(Default)]
struct Audio {
    rate: f64,
    block: usize,
    active: bool,
    processing: bool,
    time: i64,
    inputs: Ports,
    outputs: Ports,
}

impl Audio {
    fn stop(&mut self, p: &Plugin) {
        // SAFETY: exclusive access excludes process, including during restart.
        unsafe {
            if self.processing
                && let Some(stop) = p.stop
            {
                audio_call(|| stop(p));
            }
            if self.active
                && let Some(deactivate) = p.deactivate
            {
                deactivate(p);
            }
        }
        self.processing = false;
        self.active = false;
    }

    fn prepare(&mut self, p: &Plugin, rate: f64, block: usize) {
        self.stop(p);
        self.rate = rate;
        self.block = block;
        if block == 0 || block > i32::MAX as usize || !rate.is_finite() || rate <= 0.0 {
            return;
        }
        // An invalid session block size must not force a multi-gigabyte allocation.
        let (Ok(ins), Ok(outs)) = (p.channels(true), p.channels(false)) else {
            return;
        };
        let total: usize = ins.iter().chain(&outs).sum();
        if total.saturating_mul(block) > 64 * 1024 * 1024 {
            return;
        }
        self.inputs = Ports::new(&ins, block);
        self.outputs = Ports::new(&outs, block);
        // SAFETY: all buffers and the block limits agree.
        self.active = unsafe { p.activate.is_some_and(|activate| activate(p, rate, 1, block as u32)) };
    }

    /// False when the plugin could not process this block.
    fn run(
        &mut self,
        p: &Plugin,
        l: &mut [f32],
        r: &mut [f32],
        sc: Option<(&[f32], &[f32])>,
        events: &mut Vec<Event>,
    ) -> bool {
        let Some(process) = p.process else { return false };
        // SAFETY: the audio guard serializes start and process with prepare,
        // flush and stop. All borrowed data outlives each process call.
        if !self.processing {
            self.processing = unsafe { p.start.is_some_and(|start| start(p)) };
            if !self.processing {
                return false;
            }
        }
        let mut off = 0;
        let len = l.len().min(r.len());
        while off < len {
            let n = (len - off).min(self.block);
            let (l, r) = (&mut l[off..off + n], &mut r[off..off + n]);
            self.inputs.bind(n, Some((l, r)), sidechain_block(sc, off, n));
            self.outputs.bind(n, None, None);
            let input = input_events(events);
            let block = Process {
                steady_time: self.time,
                frames_count: n as u32,
                transport: ptr::null(),
                inputs: self.inputs.buffers.as_ptr(),
                outputs: self.outputs.buffers.as_mut_ptr(),
                input_count: self.inputs.buffers.len() as u32,
                output_count: self.outputs.buffers.len() as u32,
                in_events: &input,
                out_events: &OUTPUT,
            };
            let status = unsafe { process(p, &block) };
            self.time = self.time.saturating_add(n as i64);
            events.clear();
            if status == 0 {
                l.fill(0.0);
                r.fill(0.0);
            } else {
                self.outputs.copy_main(l, r);
            }
            off += n;
        }
        true
    }
}

// SAFETY: stream contexts and their backing storage are borrowed for one
// synchronous state call. A plugin may read or write in arbitrary chunks.
unsafe extern "C" fn read(s: *const InputStream, dst: *mut c_void, n: u64) -> i64 {
    let remaining = unsafe { &mut *(*s).ctx.cast::<&[u8]>() };
    let n = remaining.len().min(n as usize);
    if n == 0 {
        return 0;
    }
    if dst.is_null() {
        return -1;
    }
    unsafe { ptr::copy_nonoverlapping(remaining.as_ptr(), dst.cast(), n) };
    *remaining = &remaining[n..];
    n as i64
}

unsafe extern "C" fn write(s: *const OutputStream, src: *const c_void, n: u64) -> i64 {
    let buffer = unsafe { &mut *(*s).ctx.cast::<Vec<u8>>() };
    if n == 0 {
        return 0;
    }
    if src.is_null() || buffer.try_reserve(n as usize).is_err() {
        return -1;
    }
    buffer.extend_from_slice(unsafe { std::slice::from_raw_parts(src.cast(), n as usize) });
    n as i64
}

struct Shared {
    plugin: P,
    _host: Box<Host>,
    data: Box<Data>,
    name: String,
    audio: Mutex<Audio>,
    pending: Mutex<Pending>,
    active: AtomicBool,
    /// `now_ms()` after the last process call, 0 before the first.
    last_process: AtomicU64,
    latency: AtomicU32,
    sidechain: AtomicBool,
    routed: AtomicBool,
    has_editor: bool,
    instrument: bool,
    service: AtomicU64,
}

// SAFETY: only the plugin thread accesses lifecycle, state and GUI functions.
// The realtime entry points borrow their buffers under the audio guard. The
// host and callback data outlive the plugin and its run-loop registrations.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    fn p(&self) -> &Plugin {
        // SAFETY: non-null at creation, destroyed only at the end of Drop.
        unsafe { &*self.plugin }
    }

    fn prepare(&self, rate: f64, block: usize) {
        let mut a = self.audio.lock();
        a.prepare(self.p(), rate, block);
        self.active.store(a.active, Relaxed);
        self.refresh_latency(a.active);
        self.sidechain
            .store(a.inputs.counts.get(1).is_some_and(|&n| n > 0), Relaxed);
    }

    fn refresh_latency(&self, active: bool) {
        // CLAP permits this query only on the plugin thread after activation.
        let samples = if active {
            unsafe {
                self.p()
                    .extension::<Latency>(c"clap.latency")
                    .and_then(|l| l.get)
                    .map_or(0, |get| get(self.plugin))
            }
        } else {
            0
        };
        if self.latency.swap(samples, Relaxed) != samples {
            LATENCY_CHANGED.store(true, Release);
        }
    }

    fn service(&self) {
        if self.data.callback.swap(false, Acquire)
            && let Some(call) = self.p().on_main_thread
        {
            // SAFETY: the service timer only runs on the plugin thread.
            unsafe { call(self.plugin) };
        }
        if self.data.restart.swap(false, Acquire) {
            let (rate, block) = {
                let a = self.audio.lock();
                (a.rate, a.block)
            };
            if block != 0 {
                self.prepare(rate, block);
                self.data.wake.store(true, Relaxed);
            }
        }
        if self.data.latency_changed.swap(false, Acquire) {
            // Only this thread activates, so the flag is exact here without the audio guard.
            self.refresh_latency(self.active.load(Relaxed));
        }
        let size = self.data.resize.swap(0, Relaxed);
        if size != 0 {
            editor::resize(self.data.window.load(Relaxed), (size >> 32) as u32, size as u32);
        }
        if self.data.close.swap(false, Relaxed) {
            self.close_editor();
        }
        self.flush(false);
    }

    fn audio_running(&self) -> bool {
        let last = self.last_process.load(Acquire);
        last != 0 && now_ms().saturating_sub(last) <= AUDIO_RUNNING.as_millis() as u64
    }

    /// Plugin thread. While audio runs, the next process call carries the
    /// changes: taking the audio guard here would make that block miss its
    /// plugin. `wait` (before a state snapshot) waits for that block instead.
    fn flush(&self, wait: bool) {
        if !self.data.flush.load(Acquire) {
            return;
        }
        if self.active.load(Relaxed) && self.audio_running() {
            if !wait {
                return;
            }
            let give_up = Instant::now() + DRAIN_WAIT;
            while self.data.flush.load(Acquire) && self.audio_running() {
                if Instant::now() >= give_up {
                    return;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if !self.data.flush.load(Acquire) {
                // The block that took the request may still run: wait for its end.
                drop(self.audio.lock());
                return;
            }
        }
        let audio = self.audio.lock();
        if !self.data.flush.swap(false, Acquire) {
            return;
        }
        // SAFETY: CLAP excludes concurrent process and flush. An active
        // plugin is flushed in the audio role while no audio runs.
        unsafe {
            if let Some(flush) = self.p().extension::<Params>(c"clap.params").and_then(|ext| ext.flush) {
                let call = || flush(self.plugin, &input_events(&Vec::new()), &OUTPUT);
                if audio.active {
                    audio_call(call);
                } else {
                    call();
                }
            }
        }
    }

    fn save(&self) -> Vec<u8> {
        self.flush(true);
        let mut bytes = vec![];
        let stream = OutputStream {
            ctx: ptr::from_mut(&mut bytes).cast(),
            write,
        };
        // SAFETY: the stream is borrowed only for this call on the plugin thread.
        unsafe {
            if let Some(save) = self.p().extension::<State>(c"clap.state").and_then(|s| s.save)
                && save(self.plugin, &stream)
            {
                return bytes;
            }
        }
        vec![]
    }

    fn restore(&self, mut bytes: &[u8]) {
        let stream = InputStream {
            ctx: ptr::from_mut(&mut bytes).cast(),
            read,
        };
        // SAFETY: the borrowed input remains live throughout load.
        unsafe {
            if let Some(load) = self.p().extension::<State>(c"clap.state").and_then(|s| s.load) {
                load(self.plugin, &stream);
            }
        }
    }

    fn open_editor(self: &Arc<Self>) {
        let win = self.data.window.load(Relaxed);
        if win != 0 {
            return editor::raise(win);
        }
        let Some(gui) = self.p().gui() else { return };
        #[cfg(target_os = "linux")]
        let api = c"x11".as_ptr();
        #[cfg(target_os = "macos")]
        let api = c"cocoa".as_ptr();
        let p = self.plugin;
        // SAFETY: the client is weak. Close detaches the plugin before the
        // native parent can be destroyed, including failed attachments.
        unsafe {
            if !gui.supported.is_some_and(|f| f(p, api, false)) || !gui.create.is_some_and(|f| f(p, api, false)) {
                return;
            }
            let (mut w, mut h) = (400, 300);
            if !gui.get_size.is_some_and(|f| f(p, &mut w, &mut h)) || w == 0 || h == 0 {
                (w, h) = (400, 300);
            }
            let resizable = gui.can_resize.is_some_and(|f| f(p));
            let client = Box::new(Client(Arc::downgrade(self), resizable));
            let Ok(win) = editor::create(&self.name, w, h, resizable, client) else {
                self.destroy_gui(gui);
                return;
            };
            self.data.window.store(win, Relaxed);
            let parent = Window {
                api,
                parent: editor::parent(win),
            };
            if !gui.set_parent.is_some_and(|f| f(p, &parent)) || !gui.show.is_some_and(|f| f(p)) {
                return self.close_editor();
            }
            editor::show(win);
        }
    }

    fn destroy_gui(&self, gui: &Gui) {
        // SAFETY: called once per successful GUI creation.
        unsafe {
            if let Some(hide) = gui.hide {
                hide(self.plugin);
            }
            if let Some(destroy) = gui.destroy {
                destroy(self.plugin);
            }
        }
        self.data.close.store(false, Relaxed);
    }

    fn close_editor(&self) {
        let win = self.data.window.swap(0, Relaxed);
        self.data.resize.store(0, Relaxed);
        if win == 0 {
            return;
        }
        if let Some(gui) = self.p().gui() {
            self.destroy_gui(gui);
        }
        editor::destroy(win);
    }
}

struct Client(Weak<Shared>, bool);

impl editor::Client for Client {
    fn on_close(&mut self) {
        if let Some(s) = self.0.upgrade() {
            s.close_editor();
        }
    }

    fn on_resize(&mut self, mut w: u32, mut h: u32) {
        let Some(s) = self.0.upgrade().filter(|_| self.1) else {
            return;
        };
        let Some(gui) = s.p().gui() else { return };
        // SAFETY: the plugin and its editor still exist on this thread.
        unsafe {
            if let Some(adjust) = gui.adjust_size
                && !adjust(s.plugin, &mut w, &mut h)
            {
                return;
            }
            if gui.set_size.is_some_and(|set| set(s.plugin, w, h)) {
                editor::resize(s.data.window.load(Relaxed), w, h);
            }
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let token = self.service.load(Relaxed);
        if token != 0 {
            host_thread::remove(token);
        }
        self.close_editor();
        self.audio.lock().stop(self.p());
        if let Some(destroy) = self.p().destroy {
            // SAFETY: this is the last owner, on the plugin thread.
            unsafe { destroy(self.plugin) };
        }
    }
}

struct Clap(ManuallyDrop<Arc<Shared>>);

impl Drop for Clap {
    fn drop(&mut self) {
        // SAFETY: transfer the sole strong device reference exactly once.
        let s = unsafe { ManuallyDrop::take(&mut self.0) };
        host_thread::call(move || drop(s));
    }
}

impl Processor for Clap {
    fn prepare(&self, rate: f64, block: usize) {
        let s = Arc::clone(&self.0);
        host_thread::call(move || s.prepare(rate, block));
    }

    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        self.process_with_sidechain(l, r, None);
    }

    fn process_with_sidechain(&self, l: &mut [f32], r: &mut [f32], sc: Option<(&[f32], &[f32])>) {
        let s = &self.0;
        let Some(mut pending) = s.pending.try_lock() else {
            return;
        };
        // Only a restart or teardown holds the guard now. Bypass that block as
        // the VST hosts do, keep its events and stay awake to deliver them.
        let Some(mut a) = s.audio.try_lock() else {
            s.data.wake.store(true, Relaxed);
            return;
        };
        if a.active {
            let sc = sc.filter(|_| s.routed.load(Relaxed));
            let asked = s.data.flush.swap(false, Acquire);
            let ran = audio_call(|| a.run(s.p(), l, r, sc, &mut pending.events));
            if ran {
                s.last_process.store(now_ms(), Release);
            } else if asked {
                s.data.flush.store(true, Release);
            }
        }
        // An inactive plugin or one that cannot start would only get them late.
        pending.clear();
    }

    fn midi(&self, msgs: &[[u8; 3]]) {
        if let Some(mut pending) = self.0.pending.try_lock() {
            for &msg in msgs {
                pending.enqueue(msg);
            }
        }
    }

    fn has_sidechain(&self) -> bool {
        self.0.sidechain.load(Relaxed)
    }
    fn set_sidechain_active(&self, active: bool) {
        self.0.routed.store(active, Relaxed);
    }

    fn latency_samples(&self) -> usize {
        self.0.latency.load(Relaxed) as usize
    }

    fn state(&self) -> Vec<u8> {
        let s = Arc::clone(&self.0);
        host_thread::call(move || s.save())
    }

    fn set_state(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let s = Arc::clone(&self.0);
        let bytes = bytes.to_owned();
        host_thread::call(move || s.restore(&bytes));
    }

    fn has_editor(&self) -> bool {
        self.0.has_editor
    }
    fn is_instrument(&self) -> bool {
        self.0.instrument
    }
    fn is_busy(&self) -> bool {
        self.0.data.wake.swap(false, Acquire)
    }

    fn editor_open(&self) -> bool {
        self.0.data.window.load(Relaxed) != 0
    }
    fn open_editor(&self) {
        let s = Arc::clone(&self.0);
        host_thread::call(move || s.open_editor());
    }
    fn close_editor(&self) {
        let s = Arc::clone(&self.0);
        host_thread::call(move || s.close_editor());
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Whether the descriptor lists the feature "instrument".
fn is_instrument(d: &Descriptor) -> bool {
    if d.features.is_null() {
        return false;
    }
    // SAFETY: a null-terminated array of C strings, bounded against a missing end.
    (0..64)
        .map(|i| unsafe { *d.features.add(i) })
        .take_while(|f| !f.is_null())
        .any(|f| text(f) == "instrument")
}

/// Instantiate the requested descriptor, falling back to the first for old
/// sessions and files dragged in without an id.
pub fn load(path: &str, cid: &str) -> Result<Loaded, String> {
    let (path, cid) = (path.to_owned(), cid.to_owned());
    host_thread::call(move || load_here(&path, &cid))
}

fn load_here(path: &str, cid: &str) -> Result<Loaded, String> {
    let factory = module(path)?;
    let descriptors = descriptors(factory);
    let desc = descriptors
        .iter()
        .find(|d| text(d.id) == cid)
        .or_else(|| descriptors.first())
        .ok_or("The file has no plugins")?;
    let data = Box::<Data>::default();
    let host = Box::new(data.host());
    let create = factory.create.ok_or("The plugin would not open")?;
    let name = text(desc.name);
    let cid = text(desc.id);
    // SAFETY: factory and descriptor stay resident. The boxed host and data
    // are moved into Shared immediately after successful initialization.
    let plugin = unsafe { create(factory, &*host, if desc.id.is_null() { c"".as_ptr() } else { desc.id }) };
    let p = unsafe { plugin.as_ref() }.ok_or("The plugin would not open")?;
    #[cfg(target_os = "linux")]
    data.watches.plugin.store(plugin.cast_mut(), Relaxed);
    if !unsafe { p.init.is_some_and(|init| init(plugin)) } {
        if let Some(destroy) = p.destroy {
            unsafe { destroy(plugin) };
        }
        return Err("The plugin would not start".into());
    }
    let s = Arc::new(Shared {
        plugin,
        _host: host,
        data,
        name: name.clone(),
        audio: Mutex::default(),
        pending: Mutex::new(Pending::new()),
        active: AtomicBool::new(false),
        last_process: AtomicU64::new(0),
        latency: AtomicU32::new(0),
        sidechain: AtomicBool::new(false),
        routed: AtomicBool::new(false),
        has_editor: p.gui().is_some(),
        instrument: is_instrument(desc),
        service: AtomicU64::new(0),
    });
    let weak = Arc::downgrade(&s);
    let token = host_thread::add_timer(
        20,
        Box::new(move || {
            if let Some(shared) = weak.upgrade() {
                shared.service();
            }
        }),
    );
    s.service.store(token, Relaxed);
    Ok(Loaded {
        name,
        cid,
        imp: Box::new(Clap(ManuallyDrop::new(s))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_queue_reserves_every_release() {
        let mut pending = Pending::new();
        let capacity = pending.events.capacity();
        for _ in 0..MIDI_CAP {
            pending.enqueue([0x90, 60, 127]);
        }
        for _ in 0..2 {
            for ch in 0..16 {
                for key in 0..128 {
                    pending.enqueue([if ch % 2 == 0 { 0x80 | ch } else { 0x90 | ch }, key, 0]);
                }
                for cc in [64, 120, 123] {
                    pending.enqueue([0xb0 | ch, cc, 0]);
                }
            }
        }
        assert_eq!(pending.events.len(), MIDI_CAP + 16 * 131);
        assert_eq!(pending.events.capacity(), capacity);
    }
}
