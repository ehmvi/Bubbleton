//! VST3 hosting. Spec: `plugins-vst3`; Linux specifics in its section 2.16 and in
//! `linux-platform` section 2.
//!
//! Every non-realtime plugin call runs on the plugin thread (`host_thread::call`): loading,
//! state, prepare, unloading. `process` and `midi` run on the audio thread and only touch the
//! audio-side state behind `Shared::audio` and the preallocated host lists.
use super::editor::{self, WinId};
use super::host_thread;
use super::vst3_host::{
    ComponentHandler, EditQueue, EventList, Frame, HostApp, MAX_EVENTS, MemStream, ParamChanges, view_size,
};
use crate::device::{Loaded, Processor};
use crate::model::Entry;
use parking_lot::Mutex;
use std::any::Any;
use std::ffi::{CString, c_char, c_void};
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use vst3::Steinberg::Vst::BusDirections_::{kInput, kOutput};
use vst3::Steinberg::Vst::Event_::EventTypes_::{kNoteOffEvent, kNoteOnEvent};
use vst3::Steinberg::Vst::MediaTypes_::{kAudio, kEvent};
use vst3::Steinberg::Vst::ProcessContext_::StatesAndFlags_::{kTempoValid, kTimeSigValid};
use vst3::Steinberg::Vst::ProcessModes_::kRealtime;
use vst3::Steinberg::Vst::SymbolicSampleSizes_::kSample32;
use vst3::Steinberg::Vst::{
    AudioBusBuffers, AudioBusBuffers__type0, BusInfo, Event, Event__type0, IAudioProcessor, IAudioProcessorTrait,
    IComponent, IComponentHandler, IComponentTrait, IConnectionPoint, IConnectionPointTrait, IEditController,
    IEditControllerTrait, IEventList, IMidiMapping, IMidiMappingTrait, IParameterChanges, NoteOffEvent, NoteOnEvent,
    ProcessContext, ProcessData, ProcessSetup, SpeakerArr, SpeakerArrangement,
};
#[cfg(target_os = "macos")]
use vst3::Steinberg::kPlatformTypeNSView as EDITOR_PLATFORM;
#[cfg(target_os = "linux")]
use vst3::Steinberg::kPlatformTypeX11EmbedWindowID as EDITOR_PLATFORM;
use vst3::Steinberg::{
    FUnknown, IBStream, IPlugFrame, IPlugView, IPlugViewTrait, IPluginBaseTrait, IPluginFactory, IPluginFactory3,
    IPluginFactory3Trait, IPluginFactoryTrait, PClassInfo, TUID, ViewRect, kResultOk,
};
use vst3::{Class, ComPtr, ComWrapper, Interface};

/// Set when a plugin reports a parameter edit (IComponentHandler::performEdit). The
/// application re-collects plugin states and clears it (spec 2.12, "For other areas").
pub static PLUGIN_EDITED: AtomicBool = AtomicBool::new(false);

const CATEGORY: &[u8] = b"Audio Module Class";
/// MIDI mapping table: 16 channels x (128 CCs + aftertouch + pitch bend).
const MAP_CTRLS: usize = 130;
const NO_PARAM: u32 = u32::MAX;
/// MIDI-derived parameter changes per block.
const MAX_MIDI_PARAMS: usize = 256;
/// Choice: the format `load` activates the plugin with; `device::load` prepares it again with
/// the real rate and block size right after restoring the state.
const LOAD_SR: f64 = 48000.0;
const LOAD_BLOCK: usize = 1024;
/// Audio counts as running when `process` ran this recently; longer than the longest period
/// (8192 frames at 44.1 kHz is 186 ms).
pub(super) const AUDIO_RUNNING: Duration = Duration::from_millis(200);
/// Longest wait of `flush_edits` for the audio thread to take queued edits.
pub(super) const DRAIN_WAIT: Duration = Duration::from_millis(500);
/// Most audio buses a plugin may have per direction; more fail the load.
const MAX_BUSES: usize = 64;
/// Most channels per audio bus, the 64 speakers a VST3 speaker arrangement can name; more fail
/// the load.
const MAX_BUS_CHANNELS: usize = 64;

/// A bus or channel count the plugin reported: a negative count reads as 0, a count above
/// `max` is refused (`None`).
fn plugin_count(n: i32, max: usize) -> Option<usize> {
    let n = n.max(0) as usize;
    (n <= max).then_some(n)
}

/// Monotonic milliseconds, never 0. Realtime-safe (`clock_gettime` through the vDSO).
pub(super) fn now_ms() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000).max(1)
}

fn raw<I: Interface, C: Class>(w: &ComWrapper<C>) -> *mut I {
    w.as_com_ref::<I>().map_or(std::ptr::null_mut(), |r| r.as_ptr())
}

fn c_text(chars: &[c_char]) -> String {
    let bytes: Vec<u8> = chars.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// 32 upper-case hex digits, two per byte, in memory order.
fn cid_hex(cid: &TUID) -> String {
    cid.iter().map(|&b| format!("{:02X}", b as u8)).collect()
}

/// The same class id with bytes 0-3, 4-5 and 6-7 reversed: converts between the COM order
/// the Windows program stored and the plain order Linux plugins report (spec 2.16).
fn swap_com_order(cid: &str) -> Option<String> {
    if cid.len() != 32 || !cid.is_ascii() {
        return None;
    }
    let p: Vec<&str> = (0..16).map(|i| &cid[2 * i..2 * i + 2]).collect();
    let order = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    Some(order.iter().map(|&i| p[i]).collect())
}

/// The index of the class `cid` names among `classes`, or of the first class when `cid` is
/// empty. An exact match wins; only when there is none does the id in the other byte order
/// (spec 2.16) match, so a class whose plain id equals another's swapped id is never shadowed.
fn pick_class(classes: &[TUID], cid: &str) -> Option<usize> {
    if cid.is_empty() {
        return (!classes.is_empty()).then_some(0);
    }
    let hex: Vec<String> = classes.iter().map(cid_hex).collect();
    hex.iter().position(|h| h == cid).or_else(|| {
        let com = swap_com_order(cid)?;
        hex.iter().position(|h| *h == com)
    })
}

#[cfg(target_os = "macos")]
pub use super::bundle::module_path;

#[cfg(target_os = "linux")]
/// The module file of a bundle: `<bundle>/Contents/x86_64-linux/<stem>.so`, or `path` itself
/// when it is a plain file.
pub fn module_path(path: &Path) -> PathBuf {
    if !path.is_dir() {
        return path.to_path_buf();
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.join("Contents")
        .join(format!("{}-linux", std::env::consts::ARCH))
        .join(format!("{stem}.so"))
}

// ---------------------------------------------------------------------------------------------
// Modules

/// A loaded module: `dlopen` handle, `ModuleEntry` done, factory taken. Shared by every
/// instance and probe of the same loaded file, under whatever path; dropped (factory release,
/// `ModuleExit`, `dlclose`) on the plugin thread when the last user goes.
struct Module {
    handle: *mut c_void,
    // bundleEntry borrows the CFBundle for the module's lifetime.
    #[cfg(target_os = "macos")]
    _bundle: core_foundation::bundle::CFBundle,
    factory: ManuallyDrop<ComPtr<IPluginFactory>>,
    /// Given to `IPluginFactory3::setHostContext`.
    _context: ComWrapper<HostApp>,
}

// SAFETY: a `Module` is created, used and dropped on the plugin thread only; other threads
// only move the `Arc` around inside jobs for that thread.
unsafe impl Send for Module {}
unsafe impl Sync for Module {}

#[cfg(target_os = "linux")]
const ENTRY: &std::ffi::CStr = c"ModuleEntry";
#[cfg(target_os = "linux")]
const EXIT: &std::ffi::CStr = c"ModuleExit";
#[cfg(target_os = "macos")]
const ENTRY: &std::ffi::CStr = c"bundleEntry";
#[cfg(target_os = "macos")]
const EXIT: &std::ffi::CStr = c"bundleExit";

type EntryFn = unsafe extern "C" fn(*mut c_void) -> bool;
type ExitFn = unsafe extern "C" fn() -> bool;
type FactoryFn = unsafe extern "C" fn() -> *mut IPluginFactory;

unsafe fn sym(handle: *mut c_void, name: &std::ffi::CStr) -> *mut c_void {
    unsafe { libc::dlsym(handle, name.as_ptr()) }
}

impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: plugin thread; the factory is released exactly once, before the module exit.
        unsafe {
            ManuallyDrop::drop(&mut self.factory);
            // Registrations made through the factory context must not outlive the module.
            self._context.close();
            let exit = sym(self.handle, EXIT);
            if !exit.is_null() {
                let exit: ExitFn = std::mem::transmute(exit);
                exit();
            }
            libc::dlclose(self.handle);
        }
    }
}

/// The open modules, by the path each was opened under: one entry per path, several paths
/// may share a module.
static MODULES: Mutex<Vec<(PathBuf, Weak<Module>)>> = Mutex::new(Vec::new());

/// Plugin thread. Opens a module file, or returns the one already open.
fn open_module(path: &Path) -> Result<Arc<Module>, String> {
    let bin = &module_path(path);
    let mut list = MODULES.lock();
    list.retain(|(_, w)| w.strong_count() > 0);
    if let Some(m) = list.iter().find(|(p, _)| p == bin).and_then(|(_, w)| w.upgrade()) {
        return Ok(m);
    }
    let could_not = || format!("Could not load {}", bin.display());
    // Only a regular file (symlinks followed): dlopen on a FIFO or a device blocks in open().
    if !bin.is_file() {
        return Err(could_not());
    }
    #[cfg(target_os = "macos")]
    let bundle = super::bundle::open(path).ok_or_else(could_not)?;
    let cpath = CString::new(bin.as_os_str().as_encoded_bytes()).map_err(|_| could_not())?;
    // SAFETY: loading a plugin module runs its initialisers; that is what hosting means.
    let handle = unsafe { libc::dlopen(cpath.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return Err(could_not());
    }
    // The same file under another name (a symlink, a hard link, another spelling): dlopen
    // recognises it and hands back the loaded handle with one more reference. That handle has
    // its Module already, which must stay the only one, or its ModuleExit would run while the
    // other is still in use.
    if let Some(m) = list
        .iter()
        .filter_map(|(_, w)| w.upgrade())
        .find(|m| m.handle == handle)
    {
        // SAFETY: drops the reference this dlopen added; the module keeps its own.
        unsafe { libc::dlclose(handle) };
        list.push((bin.to_path_buf(), Arc::downgrade(&m)));
        return Ok(m);
    }
    // SAFETY: symbols with the VST3 module ABI; checked for null before use.
    unsafe {
        let entry = sym(handle, ENTRY);
        if entry.is_null() {
            libc::dlclose(handle);
            return Err("Not a VST3 plugin".into());
        }
        let entry: EntryFn = std::mem::transmute(entry);
        #[cfg(target_os = "linux")]
        let arg = handle;
        #[cfg(target_os = "macos")]
        let arg = {
            use core_foundation::base::TCFType;
            bundle.as_concrete_TypeRef().cast()
        };
        if !entry(arg) {
            // Choice: a refused ModuleEntry reads as a failed load.
            libc::dlclose(handle);
            return Err(could_not());
        }
        let exit_and_close = || {
            let exit = sym(handle, EXIT);
            if !exit.is_null() {
                let exit: ExitFn = std::mem::transmute(exit);
                exit();
            }
            libc::dlclose(handle);
        };
        let get = sym(handle, c"GetPluginFactory");
        if get.is_null() {
            exit_and_close();
            return Err("Not a VST3 plugin".into());
        }
        let get: FactoryFn = std::mem::transmute(get);
        let Some(factory) = ComPtr::from_raw(get()) else {
            exit_and_close();
            return Err("Plugin has no factory".into());
        };
        let context = HostApp::new();
        if let Some(f3) = factory.cast::<IPluginFactory3>() {
            f3.setHostContext(raw::<vst3::Steinberg::Vst::IHostApplication, _>(&context) as *mut FUnknown);
        }
        let m = Arc::new(Module {
            handle,
            #[cfg(target_os = "macos")]
            _bundle: bundle,
            factory: ManuallyDrop::new(factory),
            _context: context,
        });
        list.push((bin.to_path_buf(), Arc::downgrade(&m)));
        Ok(m)
    }
}

/// Plugin thread. The factory's "Audio Module Class" classes as (cid, name), in factory order.
fn audio_classes(factory: &ComPtr<IPluginFactory>) -> Vec<(TUID, String)> {
    let mut out = Vec::new();
    // SAFETY: plain factory queries with a zeroed out struct.
    unsafe {
        for i in 0..factory.countClasses().max(0) {
            let mut info: PClassInfo = std::mem::zeroed();
            if factory.getClassInfo(i, &mut info) != kResultOk {
                continue;
            }
            let cat: Vec<u8> = info
                .category
                .iter()
                .take_while(|&&c| c != 0)
                .map(|&c| c as u8)
                .collect();
            if cat == CATEGORY {
                out.push((info.cid, c_text(&info.name)));
            }
        }
    }
    out
}

/// Lists the audio effect / instrument classes of a bundle for the plugin scan: one `Entry`
/// per accepted class (`name` = class name, `path` = `path`, `cid`, `vst3: true`). Loads the
/// module, reads the factory and unloads it. An unloadable bundle gives an empty list.
pub fn probe(path: &str) -> Vec<Entry> {
    #[cfg(target_os = "macos")]
    if !super::bundle::preflight(Path::new(path)) {
        return Vec::new();
    }
    let path = path.to_string();
    host_thread::call(move || {
        let Ok(m) = open_module(Path::new(&path)) else {
            return Vec::new();
        };
        audio_classes(&m.factory)
            .into_iter()
            .map(|(cid, name)| Entry {
                name,
                path: path.clone(),
                cid: cid_hex(&cid),
                vst3: true,
            })
            .collect()
    })
}

// ---------------------------------------------------------------------------------------------
// The plugin

/// Audio-side state. Locked by the audio thread for `midi` and `process`, and by the plugin
/// thread around `prepare`, `setState` and unloading.
struct Audio {
    active: bool,
    max_block: usize,
    /// Channel count per audio bus, as the plugin reports after setBusArrangements.
    in_ch: Vec<usize>,
    out_ch: Vec<usize>,
    /// Scratch, `max_block` samples per channel, all buses in order.
    in_buf: Vec<f32>,
    out_buf: Vec<f32>,
    in_ptrs: Vec<*mut f32>,
    out_ptrs: Vec<*mut f32>,
    in_bus: Vec<AudioBusBuffers>,
    out_bus: Vec<AudioBusBuffers>,
    ctx: ProcessContext,
    midi_params: Vec<(u32, f64)>,
}

fn bus_buffers(ch: &[usize], ptrs: &mut [*mut f32]) -> Vec<AudioBusBuffers> {
    let mut k = 0;
    ch.iter()
        .map(|&n| {
            // SAFETY: `k + n <= ptrs.len()` since `ptrs` holds the sum of the counts.
            let first = unsafe { ptrs.as_mut_ptr().add(k) };
            k += n;
            AudioBusBuffers {
                numChannels: n as i32,
                silenceFlags: 0,
                __field0: AudioBusBuffers__type0 {
                    channelBuffers32: first,
                },
            }
        })
        .collect()
}

impl Audio {
    fn new(in_ch: Vec<usize>, out_ch: Vec<usize>) -> Audio {
        // SAFETY: ProcessContext is plain data; all-zero is a valid value.
        let mut ctx: ProcessContext = unsafe { std::mem::zeroed() };
        ctx.state = kTempoValid | kTimeSigValid;
        ctx.tempo = 120.0;
        ctx.timeSigNumerator = 4;
        ctx.timeSigDenominator = 4;
        Audio {
            active: false,
            max_block: 0,
            in_ch,
            out_ch,
            in_buf: Vec::new(),
            out_buf: Vec::new(),
            in_ptrs: Vec::new(),
            out_ptrs: Vec::new(),
            in_bus: Vec::new(),
            out_bus: Vec::new(),
            ctx,
            midi_params: Vec::with_capacity(MAX_MIDI_PARAMS),
        }
    }

    fn fill_inputs(&mut self, l: &[f32], r: &[f32], sc: Option<(&[f32], &[f32])>) {
        let mut channels = self.in_buf.chunks_exact_mut(self.max_block);
        for (bus, &count) in self.in_ch.iter().enumerate() {
            let input = match bus {
                0 => Some((l, r)),
                1 => sc,
                _ => None,
            };
            for (ch, buf) in channels.by_ref().take(count).enumerate() {
                let dst = &mut buf[..l.len()];
                match (ch, input) {
                    (0, Some((left, right))) if count == 1 => {
                        for ((d, x), y) in dst.iter_mut().zip(left).zip(right) {
                            *d = (x + y) * 0.5;
                        }
                    }
                    (0, Some((left, _))) => dst.copy_from_slice(left),
                    (1, Some((_, right))) => dst.copy_from_slice(right),
                    _ => dst.fill(0.0),
                }
            }
        }
    }

    /// Scratch buffers and bus descriptions for blocks of up to `mb` samples (spec 2.5 step 3).
    fn alloc(&mut self, mb: usize) {
        let n_in: usize = self.in_ch.iter().sum();
        let n_out: usize = self.out_ch.iter().sum();
        self.max_block = mb;
        self.in_buf = vec![0.0; n_in * mb];
        self.out_buf = vec![0.0; n_out * mb];
        let base = self.in_buf.as_mut_ptr();
        // SAFETY: offsets stay inside the buffers just allocated.
        self.in_ptrs = (0..n_in).map(|k| unsafe { base.add(k * mb) }).collect();
        let base = self.out_buf.as_mut_ptr();
        self.out_ptrs = (0..n_out).map(|k| unsafe { base.add(k * mb) }).collect();
        self.in_bus = bus_buffers(&self.in_ch, &mut self.in_ptrs);
        self.out_bus = bus_buffers(&self.out_ch, &mut self.out_ptrs);
    }
}

/// Everything one plugin instance owns. Lives behind an `Arc` so that plugin-thread jobs can
/// hold it; the last reference is always dropped on the plugin thread (see `Vst3::drop`).
/// Field order is the release order. Choice: the extra interface references (connection
/// points, processor, controller) go before the component, the reverse of spec 2.13 step 4,
/// because DPF plugins warn when the component is released first; nothing else differs.
struct Shared {
    /// Component and controller connection points, kept only when both exist.
    cps: Option<(ComPtr<IConnectionPoint>, ComPtr<IConnectionPoint>)>,
    processor: ComPtr<IAudioProcessor>,
    controller: Option<ComPtr<IEditController>>,
    component: ComPtr<IComponent>,
    /// Controller created from its own class (terminated separately).
    separate: bool,
    /// Class name: the editor window title.
    name: String,
    /// The open editor. Touched on the plugin thread only, and never locked while the plugin
    /// runs, so the view may call back from inside `attached`, `onSize` or `removed`.
    editor: Mutex<Option<Editor>>,
    /// Mirror of `editor.is_some()`, readable from any thread every frame.
    editor_open: AtomicBool,
    /// Parameter id per (channel * 130 + controller), `NO_PARAM` when unmapped. Read once at
    /// load on the plugin thread, so the audio thread never calls IMidiMapping.
    midi_map: Vec<u32>,
    edits: EditQueue,
    /// `now_ms()` at the end of the last `process` call, 0 before the first. Written by the audio
    /// thread, read by `flush_edits`.
    last_process: AtomicU64,
    changes: ComWrapper<ParamChanges>,
    /// Output list: accepts what the plugin reports and throws it away (see
    /// `ParamChanges::new_output`). The original passes null here (spec 2.6).
    out_changes: ComWrapper<ParamChanges>,
    events: ComWrapper<EventList>,
    _handler: ComWrapper<ComponentHandler>,
    _host: ComWrapper<HostApp>,
    audio: Mutex<Audio>,
    has_sidechain: bool,
    sc_on: AtomicBool,
    latency: AtomicUsize,
    _module: Arc<Module>,
}

// SAFETY: threading rule of this type. Non-realtime plugin calls (load, prepare, state,
// editor, drop) are made on the plugin thread only. `process` and `midi` are called on the
// audio thread only and use the processor pointer plus the audio-side buffers, which sit
// behind the `audio` mutex as `device.rs` requires; the raw pointers inside `Audio` point into
// buffers owned by that same `Audio`.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    /// Plugin thread. Spec 2.5.
    fn prepare(&self, sr: f64, mb: usize) {
        let mut a = self.audio.lock();
        // SAFETY: plain plugin calls on the plugin thread with valid arguments.
        unsafe {
            if a.active {
                self.processor.setProcessing(0);
                self.component.setActive(0);
                a.active = false;
            }
            let mut setup = ProcessSetup {
                processMode: kRealtime as i32,
                symbolicSampleSize: kSample32 as i32,
                maxSamplesPerBlock: mb as i32,
                sampleRate: sr,
            };
            self.processor.setupProcessing(&mut setup);
            a.alloc(mb);
            a.ctx.sampleRate = sr;
            self.component.setActive(1);
            self.processor.setProcessing(1);
            a.active = true;
            self.latency
                .store(self.processor.getLatencySamples() as usize, Ordering::Relaxed);
        }
    }

    /// Plugin thread. Hold the audio guard across the entire bus reconfiguration.
    fn activate_sidechain(&self, active: bool) {
        let a = self.audio.lock();
        if self.sc_on.load(Ordering::Relaxed) == active {
            return;
        }
        // SAFETY: bus 1 exists and no audio calls can overlap these component calls.
        unsafe {
            if a.active {
                self.processor.setProcessing(0);
                self.component.setActive(0);
            }
            self.component
                .activateBus(kAudio as i32, kInput as i32, 1, active.into());
            if a.active {
                self.component.setActive(1);
                self.processor.setProcessing(1);
            }
            self.sc_on.store(active, Ordering::Relaxed);
            self.latency
                .store(self.processor.getLatencySamples() as usize, Ordering::Relaxed);
        }
    }

    /// Plugin thread. Hands queued editor edits to the processor, so that `getState` sees them
    /// even when no audio runs (no audio server, or the device or its strip switched off). A
    /// one-sample block of silence into local buffers, not VST3's zero-sample flush call: DPF
    /// plugins (ZamComp, measured) ignore parameter changes in a call without samples. Without
    /// an active processor the edits stay queued for the next block.
    ///
    /// While audio runs (a `process` call within [`AUDIO_RUNNING`]) no extra block is made: it
    /// would cost a running synth a sample of its output and could take the note events of
    /// the callback in progress into a discarded block. The audio thread drains the queue at
    /// its next block, so this waits for that instead (at most [`DRAIN_WAIT`]).
    fn flush_edits(&self) {
        let give_up = Instant::now() + DRAIN_WAIT;
        loop {
            if self.edits.lock().is_empty() {
                // The block that took the edits may still run: wait for its end.
                drop(self.audio.lock());
                return;
            }
            let last = self.last_process.load(Ordering::Acquire);
            if last == 0 || now_ms().saturating_sub(last) > AUDIO_RUNNING.as_millis() as u64 {
                break;
            }
            if Instant::now() >= give_up {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut a = self.audio.lock();
        if !a.active || a.max_block == 0 || self.edits.lock().is_empty() {
            return;
        }
        let (mut l, mut r) = ([0.0f32; 1], [0.0f32; 1]);
        self.block(&mut a, &mut l, &mut r, None, true);
    }

    /// Plugin thread. Spec 2.12: `u32 LE len(component) ‖ component state ‖ controller state`.
    fn get_state(&self) -> Vec<u8> {
        self.flush_edits();
        let s1 = MemStream::new();
        let s2 = MemStream::new();
        // SAFETY: the streams outlive the calls.
        unsafe {
            self.component.getState(raw::<IBStream, _>(&s1));
            if let Some(c) = &self.controller {
                c.getState(raw::<IBStream, _>(&s2));
            }
        }
        let (comp, ctrl) = (s1.bytes(), s2.bytes());
        let mut out = Vec::with_capacity(4 + comp.len() + ctrl.len());
        out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        out.extend_from_slice(&comp);
        out.extend_from_slice(&ctrl);
        out
    }

    /// Plugin thread. Spec 2.4.
    fn set_state(&self, bytes: &[u8]) {
        if bytes.len() < 4 {
            return;
        }
        let len = (u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize).min(bytes.len() - 4);
        let (comp, ctrl) = bytes[4..].split_at(len);
        // SAFETY: each stream outlives its call.
        unsafe {
            {
                // Choice (spec 2.14 recommendation): the audio side waits while the component
                // state changes, since VST3 does not allow setState during process.
                let _a = self.audio.lock();
                // Edits made before this restore must not be applied on top of it.
                self.edits.lock().clear();
                let s = MemStream::from_bytes(comp.to_vec());
                self.component.setState(raw::<IBStream, _>(&s));
            }
            if let Some(c) = &self.controller {
                let s = MemStream::from_bytes(comp.to_vec());
                c.setComponentState(raw::<IBStream, _>(&s));
                if !ctrl.is_empty() {
                    let s = MemStream::from_bytes(ctrl.to_vec());
                    c.setState(raw::<IBStream, _>(&s));
                }
            }
        }
    }

    /// Audio thread, `a` locked. One block of at most `max_block` samples (spec 2.6).
    fn block(&self, a: &mut Audio, l: &mut [f32], r: &mut [f32], sc: Option<(&[f32], &[f32])>, first: bool) {
        let n = l.len();
        self.changes.clear();
        self.out_changes.clear();
        if first {
            if let Some(mut q) = self.edits.try_lock() {
                for &(id, v) in q.iter() {
                    self.changes.set(id, v);
                }
                q.clear();
            }
            for &(id, v) in a.midi_params.iter() {
                self.changes.set(id, v);
            }
            a.midi_params.clear();
        } else {
            self.events.clear();
        }

        a.fill_inputs(l, r, sc);
        let out0 = a.out_ch.first().copied().unwrap_or(0);
        if out0 >= 1 {
            a.out_ptrs[0] = l.as_mut_ptr();
        }
        if out0 >= 2 {
            a.out_ptrs[1] = r.as_mut_ptr();
        }

        let ptr_or_null = |v: &mut Vec<AudioBusBuffers>| {
            if v.is_empty() {
                std::ptr::null_mut()
            } else {
                v.as_mut_ptr()
            }
        };
        let mut data = ProcessData {
            processMode: kRealtime as i32,
            symbolicSampleSize: kSample32 as i32,
            numSamples: n as i32,
            numInputs: a.in_bus.len() as i32,
            numOutputs: a.out_bus.len() as i32,
            inputs: ptr_or_null(&mut a.in_bus),
            outputs: ptr_or_null(&mut a.out_bus),
            inputParameterChanges: raw::<IParameterChanges, _>(&self.changes),
            outputParameterChanges: raw::<IParameterChanges, _>(&self.out_changes),
            inputEvents: raw::<IEventList, _>(&self.events),
            outputEvents: std::ptr::null_mut(),
            processContext: &mut a.ctx,
        };
        // SAFETY: every pointer in `data` is valid for `n` samples during the call.
        unsafe {
            self.processor.process(&mut data);
        }
        self.events.clear();
        if out0 == 1 {
            r.copy_from_slice(l);
        }
        a.ctx.continousTimeSamples += n as i64;
    }

    /// Audio thread. Spec 2.7 and midi.md 2.8.
    fn midi(&self, msgs: &[[u8; 3]]) {
        let Some(mut a) = self.audio.try_lock() else { return };
        self.events.clear();
        a.midi_params.clear();
        for &[st, d1, d2] in msgs {
            if self.events.len() >= MAX_EVENTS || a.midi_params.len() >= MAX_MIDI_PARAMS {
                break;
            }
            let ch = (st & 0x0F) as usize;
            let param = match st & 0xF0 {
                0x90 if d2 > 0 => {
                    self.events.push(note_event(true, ch, d1, d2 as f32 / 127.0));
                    None
                }
                0x80 | 0x90 => {
                    self.events.push(note_event(false, ch, d1, 0.0));
                    None
                }
                0xB0 if d1 < 128 => Some((d1 as usize, d2 as f64 / 127.0)),
                0xD0 => Some((128, d1 as f64 / 127.0)),
                0xE0 => Some((129, (d1 as u32 | (d2 as u32) << 7) as f64 / 16383.0)),
                _ => None,
            };
            if let Some((ctrl, value)) = param {
                let id = self.midi_map.get(ch * MAP_CTRLS + ctrl).copied().unwrap_or(NO_PARAM);
                if id != NO_PARAM {
                    a.midi_params.push((id, value));
                }
            }
        }
    }
}

fn note_event(on: bool, ch: usize, pitch: u8, velocity: f32) -> Event {
    // SAFETY: Event is plain data; all-zero is a valid value.
    let mut e: Event = unsafe { std::mem::zeroed() };
    let (channel, pitch) = (ch as i16, pitch as i16);
    if on {
        e.r#type = kNoteOnEvent as u16;
        e.__field0 = Event__type0 {
            noteOn: NoteOnEvent {
                channel,
                pitch,
                tuning: 0.0,
                velocity,
                length: 0,
                noteId: -1,
            },
        };
    } else {
        e.r#type = kNoteOffEvent as u16;
        e.__field0 = Event__type0 {
            noteOff: NoteOffEvent {
                channel,
                pitch,
                velocity: 0.0,
                noteId: -1,
                tuning: 0.0,
            },
        };
    }
    e
}

/// An open editor: the plugin's view, our frame and the native window around it.
struct Editor {
    view: ComPtr<IPlugView>,
    frame: ComWrapper<Frame>,
    win: WinId,
    resizable: bool,
}

/// Window events of one editor, forwarded to its plugin on the plugin thread. Holds a weak
/// reference: the window must not keep an unloaded plugin alive.
struct EditorClient(Weak<Shared>);

impl editor::Client for EditorClient {
    fn on_close(&mut self) {
        if let Some(s) = self.0.upgrade() {
            s.close_editor_here();
        }
    }

    fn on_resize(&mut self, w: u32, h: u32) {
        if let Some(s) = self.0.upgrade() {
            s.editor_resized(w, h);
        }
    }
}

impl Shared {
    /// Plugin thread. Spec 2.10 with the native platform type.
    fn open_editor_here(self: &Arc<Self>) {
        let open = self.editor.lock().as_ref().map(|e| e.win);
        if let Some(win) = open {
            editor::raise(win);
            return;
        }
        let Some(ctl) = &self.controller else { return };
        // SAFETY: plugin thread; every pointer passed lives for the call, and the view and
        // frame are owned by ComPtr / ComWrapper so early returns release them.
        unsafe {
            let Some(view) = ComPtr::from_raw(ctl.createView(c"editor".as_ptr())) else {
                return;
            };
            if view.isPlatformTypeSupported(EDITOR_PLATFORM) != kResultOk {
                return;
            }
            let frame = Frame::new();
            view.setFrame(raw::<IPlugFrame, _>(&frame));
            let mut rect = ViewRect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            view.getSize(&mut rect);
            let (mut w, mut h) = view_size(&rect);
            if let Some((pw, ph)) = frame.take_pending() {
                (w, h) = (pw, ph);
            }
            // `editor::create` clamps each side to at least 50, as the original does.
            let resizable = view.canResize() == kResultOk;
            let client = Box::new(EditorClient(Arc::downgrade(self)));
            let win = match editor::create(&self.name, w, h, resizable, client) {
                Ok(win) => win,
                Err(_) => {
                    view.setFrame(std::ptr::null_mut());
                    frame.close();
                    return;
                }
            };
            frame.set_win(win);
            if view.attached(editor::parent(win), EDITOR_PLATFORM) != kResultOk {
                view.setFrame(std::ptr::null_mut());
                drop(view);
                frame.close();
                editor::destroy(win);
                return;
            }
            // A size the view asked for during `attached` was applied by the frame already.
            *self.editor.lock() = Some(Editor {
                view,
                frame,
                win,
                resizable,
            });
            self.editor_open.store(true, Ordering::Relaxed);
            editor::show(win);
        }
    }

    /// Plugin thread. Closes the editor if one is open: setFrame(null), removed, release the
    /// view, destroy the window; then the frame's leftover run-loop registrations go.
    fn close_editor_here(&self) {
        let Some(ed) = self.editor.lock().take() else { return };
        self.editor_open.store(false, Ordering::Relaxed);
        let Editor { view, frame, win, .. } = ed;
        // SAFETY: plugin thread; the view is alive until dropped below.
        unsafe {
            view.setFrame(std::ptr::null_mut());
            view.removed();
        }
        drop(view);
        editor::destroy(win);
        frame.close();
    }

    /// Plugin thread. The user resized the window: let the view correct the size when it
    /// can resize, then `onSize`.
    fn editor_resized(&self, w: u32, h: u32) {
        let Some((view, win, resizable)) = self
            .editor
            .lock()
            .as_ref()
            .map(|e| (e.view.clone(), e.win, e.resizable))
        else {
            return;
        };
        let mut rect = ViewRect {
            left: 0,
            top: 0,
            right: w as i32,
            bottom: h as i32,
        };
        // SAFETY: plugin thread; `view` holds a reference for the calls.
        unsafe {
            if resizable && view.checkSizeConstraint(&mut rect) == kResultOk {
                let (cw, ch) = view_size(&rect);
                if (cw, ch) != (w, h) {
                    editor::resize(win, cw, ch);
                }
            }
            view.onSize(&mut rect);
        }
    }
}

impl Drop for Shared {
    /// Plugin thread. Spec 2.13 steps 1 to 3 and component.terminate; the releases follow
    /// in field order.
    fn drop(&mut self) {
        // An editor still open is closed properly before the plugin is terminated, and the
        // run-loop registrations made through the host context go with it.
        self.close_editor_here();
        self._host.close();
        let mut a = self.audio.lock();
        // SAFETY: plugin thread; the objects are alive until the fields drop after this.
        unsafe {
            if a.active {
                self.processor.setProcessing(0);
                self.component.setActive(0);
                a.active = false;
            }
            if let Some((c, e)) = &self.cps {
                c.disconnect(e.as_ptr());
                e.disconnect(c.as_ptr());
            }
            if let Some(ctl) = &self.controller {
                ctl.setComponentHandler(std::ptr::null_mut());
                if self.separate {
                    ctl.terminate();
                }
            }
            self.component.terminate();
        }
    }
}

/// A loaded VST3 plugin, as the device's `Processor`.
pub struct Vst3 {
    s: ManuallyDrop<Arc<Shared>>,
}

impl Drop for Vst3 {
    fn drop(&mut self) {
        // SAFETY: `s` is not used after this.
        let s = unsafe { ManuallyDrop::take(&mut self.s) };
        host_thread::call(move || drop(s));
    }
}

impl Processor for Vst3 {
    fn prepare(&self, sr: f64, max_block: usize) {
        let s = Arc::clone(&self.s);
        host_thread::call(move || s.prepare(sr, max_block));
    }

    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        self.process_with_sidechain(l, r, None);
    }

    fn has_sidechain(&self) -> bool {
        self.s.has_sidechain
    }

    fn latency_samples(&self) -> usize {
        self.s.latency.load(Ordering::Relaxed)
    }

    /// Nothing to pass on.
    fn is_instrument(&self) -> bool {
        self.s.audio.lock().in_ch.first().is_none_or(|&n| n == 0)
    }

    fn set_sidechain_active(&self, active: bool) {
        if self.has_sidechain() && self.s.sc_on.load(Ordering::Relaxed) != active {
            let s = Arc::clone(&self.s);
            host_thread::call(move || s.activate_sidechain(active));
        }
    }

    fn process_with_sidechain(&self, l: &mut [f32], r: &mut [f32], sc: Option<(&[f32], &[f32])>) {
        // During a bus change or state restore, bypass instead of waiting on the host.
        let Some(mut a) = self.s.audio.try_lock() else { return };
        if !a.active || a.max_block == 0 {
            return;
        }
        let n = l.len().min(r.len());
        let mut done = 0;
        while done < n {
            let m = (n - done).min(a.max_block);
            let key = crate::device::sidechain_block(sc, done, m);
            self.s
                .block(&mut a, &mut l[done..done + m], &mut r[done..done + m], key, done == 0);
            done += m;
        }
        self.s.last_process.store(now_ms(), Ordering::Release);
    }

    fn midi(&self, events: &[[u8; 3]]) {
        self.s.midi(events);
    }

    fn state(&self) -> Vec<u8> {
        let s = Arc::clone(&self.s);
        host_thread::call(move || s.get_state())
    }

    fn set_state(&self, bytes: &[u8]) {
        let s = Arc::clone(&self.s);
        let bytes = bytes.to_vec();
        host_thread::call(move || s.set_state(&bytes));
    }

    /// Without a controller there is no view to open (spec 2.10 step 2).
    fn has_editor(&self) -> bool {
        self.s.controller.is_some()
    }

    fn open_editor(&self) {
        let s = Arc::clone(&self.s);
        host_thread::call(move || s.open_editor_here());
    }

    fn close_editor(&self) {
        let s = Arc::clone(&self.s);
        host_thread::call(move || s.close_editor_here());
    }

    fn is_busy(&self) -> bool {
        self.s._handler.edited.swap(false, Ordering::Acquire)
    }

    fn editor_open(&self) -> bool {
        self.s.editor_open.load(Ordering::Relaxed)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Loads a VST3 bundle (or a bare module file) and creates the class `cid` names, or the
/// first "Audio Module Class" when `cid` is empty. `cid` is 32 hex digits; a class id stored
/// by the Windows program (COM byte order) must match too. Runs on the plugin thread.
/// Error texts as in the spec section 2.15.
pub fn load(path: &str, cid: &str) -> Result<Loaded, String> {
    #[cfg(target_os = "macos")]
    if !Path::new(path).is_dir() {
        return Err(format!("Could not load {path}"));
    }
    let (path, cid) = (path.to_string(), cid.to_string());
    host_thread::call(move || load_here(&path, &cid))
}

/// Plugin thread. Spec 2.2 to 2.3, then an initial prepare.
fn load_here(path: &str, cid: &str) -> Result<Loaded, String> {
    let module = open_module(Path::new(path))?;
    let factory: &ComPtr<IPluginFactory> = &module.factory;
    let classes = audio_classes(factory);
    let ids: Vec<TUID> = classes.iter().map(|(c, _)| *c).collect();
    let Some((class_cid, name)) = pick_class(&ids, cid).map(|i| classes[i].clone()) else {
        return Err("No audio effect in this plugin".into());
    };

    let host = HostApp::new();
    let context = raw::<vst3::Steinberg::Vst::IHostApplication, _>(&host) as *mut FUnknown;
    // SAFETY: plugin thread; standard VST3 instantiation with valid pointers. Every returned
    // pointer is owned by a ComPtr, so early returns release what was created.
    unsafe {
        let mut obj: *mut c_void = std::ptr::null_mut();
        factory.createInstance(class_cid.as_ptr(), IComponent::IID.as_ptr() as *const c_char, &mut obj);
        let component = ComPtr::from_raw(obj as *mut IComponent).ok_or("Could not create plugin")?;
        if component.initialize(context) != kResultOk {
            return Err("Plugin failed to initialize".into());
        }
        // From here on an error terminates the initialised component before releasing it.
        let Some(processor) = component.cast::<IAudioProcessor>() else {
            component.terminate();
            return Err("Not an audio processor".into());
        };

        let (controller, separate, cps) = match component.cast::<IEditController>() {
            Some(c) => (Some(c), false, None),
            None => {
                let mut ctrl_cid: TUID = [0; 16];
                let mut ctl = None;
                if component.getControllerClassId(&mut ctrl_cid) == kResultOk {
                    let mut obj: *mut c_void = std::ptr::null_mut();
                    factory.createInstance(
                        ctrl_cid.as_ptr(),
                        IEditController::IID.as_ptr() as *const c_char,
                        &mut obj,
                    );
                    ctl = ComPtr::from_raw(obj as *mut IEditController);
                }
                // Choice: a separate controller that fails to initialise is released and the
                // plugin runs without one (no editor), as when it cannot be created.
                match ctl.filter(|c| c.initialize(context) == kResultOk) {
                    Some(c) => {
                        let cps = match (component.cast::<IConnectionPoint>(), c.cast::<IConnectionPoint>()) {
                            (Some(cc), Some(ce)) => {
                                cc.connect(ce.as_ptr());
                                ce.connect(cc.as_ptr());
                                Some((cc, ce))
                            }
                            _ => None,
                        };
                        (Some(c), true, cps)
                    }
                    None => (None, false, None),
                }
            }
        };

        let edits: EditQueue = Arc::new(Mutex::new(Vec::with_capacity(256)));
        let handler = ComponentHandler::new(edits.clone());
        let changes = ParamChanges::new();
        let events = EventList::new();
        if let Some(c) = &controller {
            c.setComponentHandler(raw::<IComponentHandler, _>(&handler));
            let s = MemStream::new();
            if component.getState(raw::<IBStream, _>(&s)) == kResultOk {
                s.rewind();
                c.setComponentState(raw::<IBStream, _>(&s));
            }
        }

        // Buses (spec 2.3 step 8).
        let (audio, input, output) = (kAudio as i32, kInput as i32, kOutput as i32);
        // Too many buses or channels fail the load, undone as `Shared::drop` would: a smaller
        // layout than the plugin reports would leave it writing past the buffers it is given.
        let abandon = || -> Result<Loaded, String> {
            host.close();
            if let Some((c, e)) = &cps {
                c.disconnect(e.as_ptr());
                e.disconnect(c.as_ptr());
            }
            if let Some(ctl) = &controller {
                ctl.setComponentHandler(std::ptr::null_mut());
                if separate {
                    ctl.terminate();
                }
            }
            component.terminate();
            Err("Plugin has too many audio buses or channels".into())
        };
        let (Some(n_in), Some(n_out)) = (
            plugin_count(component.getBusCount(audio, input), MAX_BUSES),
            plugin_count(component.getBusCount(audio, output), MAX_BUSES),
        ) else {
            return abandon();
        };
        // Within MAX_BUSES, so these fit the i32 of the VST3 calls.
        let (n_in, n_out) = (n_in as i32, n_out as i32);
        let arrangement = |dir, n| -> Vec<SpeakerArrangement> {
            (0..n)
                .map(|i| {
                    if i == 0 {
                        SpeakerArr::kStereo
                    } else {
                        let mut arr: SpeakerArrangement = 0;
                        processor.getBusArrangement(dir, i, &mut arr);
                        arr
                    }
                })
                .collect()
        };
        let mut in_arr = arrangement(input, n_in);
        let mut out_arr = arrangement(output, n_out);
        processor.setBusArrangements(in_arr.as_mut_ptr(), n_in, out_arr.as_mut_ptr(), n_out);
        if n_in > 0 {
            component.activateBus(audio, input, 0, 1);
        }
        if n_out > 0 {
            component.activateBus(audio, output, 0, 1);
        }
        if component.getBusCount(kEvent as i32, input) > 0 {
            component.activateBus(kEvent as i32, input, 0, 1);
        }
        // Every buffer, pointer array, bus description and the sidechain test derive from these
        // checked counts.
        let channels = |dir, n| -> Option<Vec<usize>> {
            (0..n)
                .map(|i| {
                    let mut info: BusInfo = std::mem::zeroed();
                    if component.getBusInfo(audio, dir, i, &mut info) == kResultOk {
                        plugin_count(info.channelCount, MAX_BUS_CHANNELS)
                    } else {
                        Some(0)
                    }
                })
                .collect()
        };
        let (Some(in_ch), Some(out_ch)) = (channels(input, n_in), channels(output, n_out)) else {
            return abandon();
        };

        // MIDI mapping table (spec 2.3 step 9), read here so the audio thread never asks.
        let mut midi_map = vec![NO_PARAM; 16 * MAP_CTRLS];
        if let Some(mm) = controller.as_ref().and_then(|c| c.cast::<IMidiMapping>()) {
            for ch in 0..16 {
                for ctrl in 0..MAP_CTRLS {
                    let mut id = 0u32;
                    if mm.getMidiControllerAssignment(0, ch as i16, ctrl as i16, &mut id) == kResultOk {
                        midi_map[ch * MAP_CTRLS + ctrl] = id;
                    }
                }
            }
        }

        let shared = Arc::new(Shared {
            component,
            processor,
            controller,
            cps,
            separate,
            name: name.clone(),
            editor: Mutex::new(None),
            editor_open: AtomicBool::new(false),
            midi_map,
            edits,
            last_process: AtomicU64::new(0),
            changes,
            out_changes: ParamChanges::new_output(),
            events,
            _handler: handler,
            _host: host,
            has_sidechain: in_ch.get(1).is_some_and(|&n| n > 0),
            sc_on: AtomicBool::new(false),
            latency: AtomicUsize::new(0),
            audio: Mutex::new(Audio::new(in_ch, out_ch)),
            _module: module.clone(),
        });
        // Active and processing as soon as the load returns, before any state (spec 2.3 step 10).
        shared.prepare(LOAD_SR, LOAD_BLOCK);
        Ok(Loaded {
            name,
            cid: cid_hex(&class_cid),
            imp: Box::new(Vst3 {
                s: ManuallyDrop::new(shared),
            }),
        })
    }
}

#[cfg(test)]
mod cid_tests {
    use super::*;

    #[test]
    fn sidechain_bus_mapping() {
        let mut a = Audio::new(vec![2, 3, 1], vec![]);
        a.alloc(1);
        a.fill_inputs(&[1.0], &[3.0], Some((&[4.0], &[6.0])));
        assert_eq!(a.in_buf, [1.0, 3.0, 4.0, 6.0, 0.0, 0.0]);
        a.fill_inputs(&[1.0], &[3.0], None);
        assert_eq!(a.in_buf, [1.0, 3.0, 0.0, 0.0, 0.0, 0.0]);
        assert!(a.in_bus.iter().all(|bus| bus.silenceFlags == 0));
        let mut a = Audio::new(vec![1, 1], vec![]);
        a.alloc(1);
        a.fill_inputs(&[1.0], &[3.0], Some((&[4.0], &[6.0])));
        assert_eq!(a.in_buf, [2.0, 5.0]);
    }

    #[test]
    fn vst3_cid_forms() {
        assert_eq!(
            swap_com_order("00112233445566778899AABBCCDDEEFF").unwrap(),
            "33221100554477668899AABBCCDDEEFF"
        );
        assert_eq!(swap_com_order("short"), None);
        let tuid: TUID = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, -1];
        assert_eq!(cid_hex(&tuid), "0102030405060708090A0B0C0D0E0FFF");
    }

    /// Bus and channel counts from a plugin: negative is 0, the limit is kept, above is refused.
    #[test]
    fn vst3_plugin_counts_bounded() {
        assert_eq!(plugin_count(-5, MAX_BUSES), Some(0));
        assert_eq!(plugin_count(i32::MIN, MAX_BUSES), Some(0));
        assert_eq!(plugin_count(2, MAX_BUS_CHANNELS), Some(2));
        assert_eq!(plugin_count(64, MAX_BUS_CHANNELS), Some(64));
        assert_eq!(plugin_count(65, MAX_BUS_CHANNELS), None);
        assert_eq!(plugin_count(i32::MAX, MAX_BUSES), None);
    }

    /// An exact class id wins over an earlier class matching in the other byte order.
    #[test]
    fn vst3_cid_exact_match_wins() {
        let plain: TUID = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let swapped: TUID = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
        let (p, s) = (cid_hex(&plain), cid_hex(&swapped));
        assert_eq!(pick_class(&[swapped, plain], &p), Some(1));
        assert_eq!(pick_class(&[plain, swapped], &s), Some(1));
        // With no exact match, the other byte order is taken.
        assert_eq!(pick_class(&[swapped], &p), Some(0));
        assert_eq!(pick_class(&[plain], "FF"), None);
        assert_eq!(pick_class(&[plain, swapped], ""), Some(0));
        assert_eq!(pick_class(&[], ""), None);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use vst3::Steinberg::Vst::ParameterInfo;

    fn fixture(rel: &str) -> String {
        format!("{}/fixtures/plugins/{rel}", env!("CARGO_MANIFEST_DIR"))
    }
    /// True, with a note, when `fixtures/plugins` is not there (as in the Nix build sandbox): the
    /// tests that load fixture plugins then skip themselves.
    fn no_fixtures() -> bool {
        let fx = fixture("");
        let missing = !Path::new(&fx).is_dir();
        if missing {
            eprintln!("skipped: {fx} is missing");
        }
        missing
    }
    fn zamcomp() -> String {
        fixture("zam-plugins/lib/vst3/ZamComp.vst3")
    }
    fn shared(l: &Loaded) -> &Shared {
        &l.imp.as_any().downcast_ref::<Vst3>().expect("a Vst3").s
    }
    fn sine(buf_l: &mut [f32], buf_r: &mut [f32], t0: usize) {
        for (i, (l, r)) in buf_l.iter_mut().zip(buf_r.iter_mut()).enumerate() {
            let v = 0.1 * ((t0 + i) as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48000.0).sin();
            *l = v;
            *r = v;
        }
    }

    #[test]
    fn vst3_module_path() {
        if no_fixtures() {
            return;
        }
        let p = module_path(Path::new(&zamcomp()));
        assert!(
            p.ends_with("ZamComp.vst3/Contents/x86_64-linux/ZamComp.so"),
            "{}",
            p.display()
        );
        assert!(p.is_file());
        assert_eq!(
            module_path(Path::new("/no/such/file.so")),
            PathBuf::from("/no/such/file.so")
        );
    }

    #[test]
    fn vst3_probe() {
        if no_fixtures() {
            return;
        }
        let e = probe(&zamcomp());
        assert_eq!(e.len(), 1, "{e:?}");
        assert_eq!(e[0].name, "ZamComp");
        assert_eq!(e[0].cid.len(), 32);
        assert!(
            e[0].cid
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
        );
        assert!(e[0].vst3);
        assert_eq!(e[0].path, zamcomp());
        assert!(probe("/no/such/bundle.vst3").is_empty());
        assert!(probe(env!("CARGO_MANIFEST_DIR")).is_empty());
        assert!(probe(&format!("{}/Cargo.toml", env!("CARGO_MANIFEST_DIR"))).is_empty());
    }

    #[test]
    fn vst3_load_errors() {
        let e = load("/no/such/Foo.vst3", "").err().unwrap();
        assert_eq!(e, "Could not load /no/such/Foo.vst3");
        // A bundle whose module is a FIFO is refused at once instead of blocking in dlopen.
        let d = std::env::temp_dir().join(format!("bubbleton-vst3-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let m = d.join("Pipe.vst3/Contents/x86_64-linux/Pipe.so");
        std::fs::create_dir_all(m.parent().unwrap()).unwrap();
        let c = CString::new(m.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
        let b = d.join("Pipe.vst3").to_string_lossy().into_owned();
        assert_eq!(load(&b, "").err().unwrap(), format!("Could not load {}", m.display()));
        assert!(probe(&b).is_empty());
        let _ = std::fs::remove_dir_all(&d);
        // A shared object without the VST3 entry points.
        let libc_path = "/run/current-system/sw/lib/libm.so.6";
        if Path::new(libc_path).exists() {
            assert_eq!(load(libc_path, "").err().unwrap(), "Not a VST3 plugin");
        }
    }

    #[test]
    fn vst3_load_by_cid() {
        if no_fixtures() {
            return;
        }
        let cid = probe(&zamcomp())[0].cid.clone();
        let a = load(&zamcomp(), "").unwrap();
        assert_eq!(a.name, "ZamComp");
        assert_eq!(a.cid, cid);
        let b = load(&zamcomp(), &cid).unwrap();
        assert_eq!(b.cid, cid);
        let win = swap_com_order(&cid).unwrap();
        let c = load(&zamcomp(), &win).unwrap();
        assert_eq!(c.cid, cid);
        let e = load(&zamcomp(), "0123456789ABCDEF0123456789ABCDEF").err().unwrap();
        assert_eq!(e, "No audio effect in this plugin");
    }

    fn run(dev: &dyn Processor, blocks: usize, t0: &mut usize, input: bool) -> (bool, f32) {
        let mut l = vec![0.0f32; 256];
        let mut r = vec![0.0f32; 256];
        let mut finite = true;
        let mut peak = 0.0f32;
        for _ in 0..blocks {
            if input {
                sine(&mut l, &mut r, *t0);
            } else {
                l.fill(0.0);
                r.fill(0.0);
            }
            dev.process(&mut l, &mut r);
            *t0 += 256;
            finite &= l.iter().chain(&r).all(|x| x.is_finite());
            peak = l.iter().chain(&r).fold(peak, |p, x| p.max(x.abs()));
        }
        (finite, peak)
    }

    #[test]
    fn vst3_aux_bus_can_be_toggled_while_processing() {
        if no_fixtures() {
            return;
        }
        let a = load(&fixture("zam-plugins/lib/vst3/ZamCompX2.vst3"), "").unwrap();
        let s = shared(&a);
        assert!(a.imp.has_sidechain(), "input channels {:?}", s.audio.lock().in_ch);
        a.imp.prepare(48000.0, 32);
        for active in [true, true, false] {
            a.imp.set_sidechain_active(active);
            assert_eq!(s.sc_on.load(Ordering::Relaxed), active);
            assert!(s.audio.lock().active);
            let mut l = [0.1; 64];
            let mut r = [0.1; 64];
            let key = [0.2; 64];
            a.imp
                .process_with_sidechain(&mut l, &mut r, active.then_some((&key, &key)));
            assert!(l.iter().chain(&r).all(|x| x.is_finite()));
        }
    }

    #[test]
    fn vst3_process_sine() {
        if no_fixtures() {
            return;
        }
        let a = load(&zamcomp(), "").unwrap();
        a.imp.prepare(48000.0, 256);
        let mut t = 0;
        let (finite, peak) = run(&*a.imp, 100, &mut t, true);
        assert!(finite);
        assert!(peak > 0.001, "peak {peak}");
        // Larger blocks than prepared are processed in pieces.
        let mut l = vec![0.05f32; 1000];
        let mut r = vec![0.05f32; 1000];
        a.imp.process(&mut l, &mut r);
        assert!(l.iter().chain(&r).all(|x| x.is_finite()));
    }

    /// First parameter of the controller that is not read-only, with its normalized value.
    fn first_param(s: &Shared) -> (u32, f64) {
        let c = s.controller.as_ref().expect("controller");
        unsafe {
            for i in 0..c.getParameterCount() {
                let mut info: ParameterInfo = std::mem::zeroed();
                c.getParameterInfo(i, &mut info);
                if info.flags & 1 != 0 && info.flags & (2 | 0x10 | 0x8000) == 0 {
                    // kCanAutomate, not kIsReadOnly, kIsHidden or kIsProgramChange
                    return (info.id, c.getParamNormalized(info.id));
                }
            }
        }
        panic!("no parameter");
    }

    #[test]
    fn vst3_state_round_trip() {
        if no_fixtures() {
            return;
        }
        let a = load(&zamcomp(), "").unwrap();
        a.imp.prepare(48000.0, 256);
        let before = a.imp.state();
        assert!(before.len() >= 4);
        let (id, v) = first_param(shared(&a));
        let nv = if v > 0.5 { 0.1 } else { 0.9 };
        // As an editor would: tell the controller and queue the edit for the processor.
        unsafe { shared(&a).controller.as_ref().unwrap().setParamNormalized(id, nv) };
        shared(&a).edits.lock().push((id, nv));
        let mut t = 0;
        run(&*a.imp, 2, &mut t, true);
        let after = a.imp.state();
        assert_ne!(before, after, "the edit changed the state");

        let b = load(&zamcomp(), "").unwrap();
        b.imp.set_state(&after);
        b.imp.prepare(48000.0, 256);
        assert_eq!(b.imp.state(), after);
        let got = unsafe { shared(&b).controller.as_ref().unwrap().getParamNormalized(id) };
        assert!((got - nv).abs() < 1e-3, "{got} vs {nv}");
        // Short or empty state bytes are ignored.
        b.imp.set_state(&[1, 2]);
        b.imp.set_state(&[]);
    }

    /// Component part of a state from `get_state`.
    fn comp_part(st: &[u8]) -> &[u8] {
        let n = u32::from_le_bytes([st[0], st[1], st[2], st[3]]) as usize;
        &st[4..4 + n]
    }

    /// An editor edit made while no audio is processed reaches the saved state (review
    /// finding 3), and a restore drops edits queued before it.
    #[test]
    fn vst3_edit_without_processing_is_saved() {
        if no_fixtures() {
            return;
        }
        use vst3::Steinberg::Vst::IComponentHandlerTrait as _;
        let a = load(&zamcomp(), "").unwrap();
        a.imp.prepare(48000.0, 256);
        let s = shared(&a);
        let before = a.imp.state();
        let (id, v) = first_param(s);
        let nv = if v > 0.5 { 0.1 } else { 0.9 };
        unsafe {
            s.controller.as_ref().unwrap().setParamNormalized(id, nv);
            s._handler
                .as_com_ref::<IComponentHandler>()
                .unwrap()
                .performEdit(id, nv);
        }
        let after = a.imp.state();
        assert!(s.edits.lock().is_empty(), "flushed by the state call");
        assert_ne!(comp_part(&before), comp_part(&after), "the processor got the edit");

        let b = load(&zamcomp(), "").unwrap();
        b.imp.prepare(48000.0, 256);
        let sb = shared(&b);
        // A stale edit queued before the restore is dropped by it.
        unsafe {
            sb._handler
                .as_com_ref::<IComponentHandler>()
                .unwrap()
                .performEdit(id, v)
        };
        b.imp.set_state(&after);
        assert!(sb.edits.lock().is_empty());
        assert_eq!(comp_part(&b.imp.state()), comp_part(&after));
        let got = unsafe { sb.controller.as_ref().unwrap().getParamNormalized(id) };
        assert!((got - nv).abs() < 1e-3, "{got} vs {nv}");
    }

    /// While another thread processes audio, `state()` makes no block of its own (the plugin
    /// sees only the 256-sample blocks of that thread, counted by its continuous time), and the
    /// edit still reaches the saved state.
    #[test]
    fn vst3_edit_while_processing_adds_no_block() {
        use vst3::Steinberg::Vst::IComponentHandlerTrait as _;
        if no_fixtures() {
            return;
        }
        let a = load(&zamcomp(), "").unwrap();
        a.imp.prepare(48000.0, 256);
        let s = shared(&a);
        let (id, v) = first_param(s);
        let time = || s.audio.lock().ctx.continousTimeSamples;
        let start = time();
        let mut prev = a.imp.state();
        let stop = AtomicBool::new(false);
        std::thread::scope(|sc| {
            let dev: &dyn Processor = &*a.imp;
            let stop = &stop;
            sc.spawn(move || {
                let mut t = 0;
                while !stop.load(Ordering::Relaxed) {
                    run(dev, 1, &mut t, true);
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            });
            // Stops the audio thread also when an assertion fails, so the scope can end.
            struct StopOnDrop<'a>(&'a AtomicBool);
            impl Drop for StopOnDrop<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Relaxed);
                }
            }
            let _stop = StopOnDrop(stop);
            while s.last_process.load(Ordering::Acquire) == 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            for k in 0..4 {
                let nv = if (v > 0.5) == (k % 2 == 0) { 0.1 } else { 0.9 };
                unsafe {
                    s.controller.as_ref().unwrap().setParamNormalized(id, nv);
                    s._handler
                        .as_com_ref::<IComponentHandler>()
                        .unwrap()
                        .performEdit(id, nv);
                }
                let after = a.imp.state();
                assert!(s.edits.lock().is_empty(), "taken by the audio thread");
                assert_eq!((time() - start) % 256, 0, "an extra block was processed");
                assert_ne!(comp_part(&prev), comp_part(&after), "the processor got edit {k}");
                prev = after;
            }
        });
        assert!(time() > start);
    }

    #[test]
    fn vst3_load_drop_repeatedly() {
        if no_fixtures() {
            return;
        }
        for _ in 0..20 {
            let a = load(&zamcomp(), "").unwrap();
            a.imp.prepare(48000.0, 128);
            drop(a);
        }
        let a = load(&zamcomp(), "").unwrap();
        let b = load(&zamcomp(), "").unwrap();
        a.imp.prepare(48000.0, 256);
        b.imp.prepare(48000.0, 256);
        let mut t = 0;
        assert!(run(&*a.imp, 4, &mut t, true).0);
        assert!(run(&*b.imp, 4, &mut t, true).0);
        drop(a);
        assert!(run(&*b.imp, 4, &mut t, true).0);
    }

    #[test]
    fn vst3_other_fixtures_load() {
        let dir = fixture("dragonfly-reverb/lib/vst3");
        let Ok(rd) = std::fs::read_dir(&dir) else { return };
        for e in rd.flatten() {
            let p = e.path().to_string_lossy().into_owned();
            let entries = probe(&p);
            assert_eq!(entries.len(), 1, "{p}");
            let a = load(&p, &entries[0].cid).unwrap();
            a.imp.prepare(48000.0, 256);
            let mut t = 0;
            let (finite, _) = run(&*a.imp, 20, &mut t, true);
            assert!(finite, "{p}");
            let st = a.imp.state();
            a.imp.set_state(&st);
        }
    }

    #[test]
    fn vst3_dexed_notes() {
        if no_fixtures() {
            return;
        }
        let p = fixture("dexed/lib/vst3/Dexed.vst3");
        let a = load(&p, "").unwrap();
        a.imp.prepare(48000.0, 256);
        let mut t = 0;
        let (_, silent) = run(&*a.imp, 10, &mut t, false);
        assert!(silent < 1e-6, "silent before the note: {silent}");
        a.imp.midi(&[[0x90, 60, 100]]);
        let (finite, on) = run(&*a.imp, 40, &mut t, false);
        assert!(finite);
        assert!(on > 0.001, "note on gives sound: {on}");
        a.imp.midi(&[[0x80, 60, 0]]);
        run(&*a.imp, 400, &mut t, false);
        let (_, tail) = run(&*a.imp, 10, &mut t, false);
        assert!(tail < on * 0.1, "decays after note off: {tail} vs {on}");
    }

    #[test]
    fn vst3_editor_edits_reach_the_processor() {
        if no_fixtures() {
            return;
        }
        use vst3::Steinberg::Vst::IComponentHandlerTrait as _;
        let a = load(&zamcomp(), "").unwrap();
        let s = shared(&a);
        assert!(a.imp.has_editor());
        // The controller holds our handler; an editor edit arrives through it.
        PLUGIN_EDITED.store(false, Ordering::SeqCst);
        unsafe {
            s._handler
                .as_com_ref::<IComponentHandler>()
                .unwrap()
                .performEdit(3, 0.25)
        };
        assert_eq!(s.edits.lock().as_slice(), &[(3, 0.25)]);
        assert!(PLUGIN_EDITED.load(Ordering::SeqCst));
        a.imp.prepare(48000.0, 256);
        let mut t = 0;
        run(&*a.imp, 1, &mut t, true);
        assert!(s.edits.lock().is_empty(), "drained by the next block");
    }

    #[test]
    fn vst3_editor_without_display_does_nothing() {
        if no_fixtures() {
            return;
        }
        if std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) {
            return; // only meaningful without an X server; never opens a window on a desktop
        }
        let a = load(&zamcomp(), "").unwrap();
        a.imp.open_editor();
        assert!(!a.imp.editor_open());
        a.imp.close_editor();
        let mut t = 0;
        a.imp.prepare(48000.0, 256);
        assert!(run(&*a.imp, 2, &mut t, true).0);
    }

    // ---- editor tests under a private X server (see `private_x`) ----

    use std::sync::atomic::AtomicU64;
    use std::time::{Duration, Instant};
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt as _, EventMask, MapState, Window};

    /// The editor tests open windows: they run only when the caller says the display is a
    /// private one (`BUBBLETON_PRIVATE_X=1`), never on a real desktop by accident.
    fn private_x() -> bool {
        let ok = std::env::var("BUBBLETON_PRIVATE_X").as_deref() == Ok("1")
            && std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty());
        if !ok {
            eprintln!("skipped: needs BUBBLETON_PRIVATE_X=1 and DISPLAY of a private X server");
        }
        ok
    }

    fn wait_for(secs: f32, mut f: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs_f32(secs);
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        f()
    }

    fn atom(c: &impl x11rb::connection::Connection, name: &[u8]) -> u32 {
        c.intern_atom(false, name).unwrap().reply().unwrap().atom
    }

    fn title(c: &impl x11rb::connection::Connection, w: Window) -> Option<String> {
        let (net, utf8) = (atom(c, b"_NET_WM_NAME"), atom(c, b"UTF8_STRING"));
        let r = c.get_property(false, w, net, utf8, 0, 1024).ok()?.reply().ok()?;
        Some(String::from_utf8_lossy(&r.value).into_owned())
    }

    fn exists(c: &impl x11rb::connection::Connection, w: Window) -> bool {
        c.get_window_attributes(w).ok().and_then(|r| r.reply().ok()).is_some()
    }

    fn mapped_with_child(c: &impl x11rb::connection::Connection, w: Window) -> bool {
        let viewable = c
            .get_window_attributes(w)
            .ok()
            .and_then(|r| r.reply().ok())
            .is_some_and(|a| a.map_state == MapState::VIEWABLE);
        let child = c
            .query_tree(w)
            .ok()
            .and_then(|r| r.reply().ok())
            .is_some_and(|t| !t.children.is_empty());
        viewable && child
    }

    fn top_level_named(c: &impl x11rb::connection::Connection, name: &str) -> usize {
        let root = c.setup().roots[0].root;
        let tree = c.query_tree(root).unwrap().reply().unwrap();
        tree.children
            .iter()
            .filter(|&&w| title(c, w).as_deref() == Some(name))
            .count()
    }

    fn editor_win(s: &Shared) -> Option<(WinId, Window)> {
        let win = s.editor.lock().as_ref().map(|e| e.win)?;
        Some((win, editor::xid(win)))
    }

    /// Registrations and callbacks over the three run loops a plugin can reach.
    fn run_loop_use(s: &Shared, frame: Option<&ComWrapper<Frame>>) -> (usize, u64) {
        let loops = [
            Some(&s._host.run_loop),
            Some(&s._module._context.run_loop),
            frame.map(|f| &f.run_loop),
        ];
        loops
            .iter()
            .flatten()
            .fold((0, 0), |(n, f), rl| (n + rl.len(), f + rl.fired()))
    }

    fn editor_scenario(rel: &str, expect_run_loop: bool) {
        if !private_x() || no_fixtures() {
            return;
        }
        // A bare Xvfb has no window manager; the window-manager atoms JUCE needs come from
        // `editor::warm_up` when the plugin thread starts, as in the app.
        let l = load(&fixture(rel), "").unwrap();
        let name = l.name.clone();
        let dev: Arc<dyn Processor> = Arc::from(l.imp);
        dev.prepare(48000.0, 256);
        assert!(dev.has_editor());
        let (c, _) = x11rb::connect(None).expect("private X server");
        let (protocols, delete) = (atom(&c, b"WM_PROTOCOLS"), atom(&c, b"WM_DELETE_WINDOW"));

        // Audio processed on another thread the whole time.
        let stop = Arc::new(AtomicBool::new(false));
        let blocks = Arc::new(AtomicU64::new(0));
        let audio = {
            let (dev, stop, blocks) = (dev.clone(), stop.clone(), blocks.clone());
            std::thread::spawn(move || {
                let (mut l, mut r, mut t) = (vec![0.0f32; 256], vec![0.0f32; 256], 0);
                while !stop.load(Ordering::Relaxed) {
                    sine(&mut l, &mut r, t);
                    dev.process(&mut l, &mut r);
                    assert!(l.iter().chain(&r).all(|x| x.is_finite()));
                    t += 256;
                    blocks.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
        };
        let s: &Shared = &dev.as_any().downcast_ref::<Vst3>().unwrap().s;

        dev.open_editor();
        assert!(dev.editor_open(), "{name}: editor opened");
        let (win, xid) = editor_win(s).unwrap();
        assert!(
            wait_for(5.0, || mapped_with_child(&c, xid)),
            "{name}: mapped, with the plugin's child window"
        );
        assert_eq!(title(&c, xid).as_deref(), Some(name.as_str()));
        let s_arc = Arc::clone(&dev.as_any().downcast_ref::<Vst3>().unwrap().s);
        let (vw, vh) = host_thread::call(move || {
            let ed = s_arc.editor.lock();
            let mut r = ViewRect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            unsafe { ed.as_ref().unwrap().view.getSize(&mut r) };
            (((r.right - r.left).max(50)) as u16, ((r.bottom - r.top).max(50)) as u16)
        });
        let g = c.get_geometry(xid).unwrap().reply().unwrap();
        assert_eq!((g.width, g.height), (vw, vh), "{name}: window of the view's size");

        dev.open_editor();
        assert_eq!(
            editor_win(s).unwrap().0,
            win,
            "{name}: a second open raises the same window"
        );
        assert_eq!(top_level_named(&c, &name), 1, "{name}: one window");

        let frame = s.editor.lock().as_ref().unwrap().frame.clone();
        std::thread::sleep(Duration::from_secs(2));
        let (regs, fired) = run_loop_use(s, Some(&frame));
        eprintln!(
            "{name}: run-loop registrations {regs}, callbacks {fired}, frame {}",
            frame.run_loop.len()
        );
        if expect_run_loop {
            assert!(regs > 0 && fired > 0, "{name}: an fd or timer was registered and ran");
        }

        // Close button.
        let ev = ClientMessageEvent::new(32, xid, protocols, [delete, 0, 0, 0, 0]);
        c.send_event(false, xid, EventMask::NO_EVENT, ev).unwrap();
        c.flush().unwrap();
        assert!(
            wait_for(3.0, || !dev.editor_open()),
            "{name}: WM_DELETE_WINDOW closes the editor"
        );
        assert!(wait_for(3.0, || !exists(&c, xid)), "{name}: window gone");
        assert_eq!(frame.run_loop.len(), 0, "{name}: registrations of the view gone");
        let b = blocks.load(Ordering::Relaxed);
        assert!(
            wait_for(2.0, || blocks.load(Ordering::Relaxed) > b + 5),
            "{name}: audio still processes"
        );

        // Open, close, open again.
        dev.open_editor();
        let (_, xid2) = editor_win(s).unwrap();
        assert!(wait_for(5.0, || mapped_with_child(&c, xid2)), "{name}: reopened");
        dev.close_editor();
        assert!(!dev.editor_open());
        assert!(wait_for(3.0, || !exists(&c, xid2)));
        dev.open_editor();
        let (_, xid3) = editor_win(s).unwrap();
        assert!(
            wait_for(5.0, || mapped_with_child(&c, xid3)),
            "{name}: opened a third time"
        );
        std::thread::sleep(Duration::from_millis(500));

        // Drop with the editor open.
        stop.store(true, Ordering::Relaxed);
        audio.join().expect("audio thread");
        drop(dev);
        assert!(
            wait_for(3.0, || !exists(&c, xid3)),
            "{name}: dropping closes the window"
        );
    }

    /// `editor::hide_all` / `show_all` (main window hidden to the tray and shown again) with a
    /// real plugin editor.
    #[test]
    #[ignore = "needs a private X server, see private_x"]
    fn vst3_editor_hides_with_main_window() {
        use x11rb::protocol::xproto::ConfigureWindowAux;
        if !private_x() || no_fixtures() {
            return;
        }
        let dev = load(&zamcomp(), "").unwrap().imp;
        dev.prepare(48000.0, 256);
        let s: &Shared = &dev.as_any().downcast_ref::<Vst3>().unwrap().s;
        let (c, screen) = x11rb::connect(None).expect("private X server");
        let root = c.setup().roots[screen].root;
        let viewable = |w: Window| {
            c.get_window_attributes(w)
                .ok()
                .and_then(|r| r.reply().ok())
                .is_some_and(|a| a.map_state == MapState::VIEWABLE)
        };
        let pos = |w: Window| {
            c.translate_coordinates(w, root, 0, 0)
                .unwrap()
                .reply()
                .map(|t| (t.dst_x, t.dst_y))
                .unwrap()
        };
        // Waits until every job posted so far has run on the plugin thread.
        let sync = || host_thread::call(|| ());

        dev.open_editor();
        let (_, xid) = editor_win(s).unwrap();
        assert!(wait_for(5.0, || mapped_with_child(&c, xid)));
        // Moved away from the corner, so "the same position" means something.
        c.configure_window(xid, &ConfigureWindowAux::new().x(123).y(77))
            .unwrap();
        c.flush().unwrap();
        assert!(wait_for(3.0, || pos(xid) == (123, 77)));

        editor::hide_all();
        sync();
        assert!(wait_for(3.0, || !viewable(xid)), "unmapped");
        assert!(dev.editor_open(), "the editor itself stays open");
        editor::hide_all();
        sync();
        editor::show_all();
        sync();
        assert!(wait_for(3.0, || viewable(xid)), "mapped again");
        assert_eq!(pos(xid), (123, 77));
        assert!(mapped_with_child(&c, xid));
        editor::show_all();
        sync();
        assert!(viewable(xid));

        // Closed while hidden: stays closed.
        editor::hide_all();
        sync();
        dev.close_editor();
        editor::show_all();
        sync();
        assert!(!dev.editor_open());
        assert!(wait_for(3.0, || !exists(&c, xid)));

        // Opened while hidden: mapped by its own show; show_all leaves it alone.
        editor::hide_all();
        sync();
        dev.open_editor();
        let (_, x2) = editor_win(s).unwrap();
        assert!(
            wait_for(5.0, || mapped_with_child(&c, x2)),
            "opened while hidden: shown"
        );
        editor::show_all();
        sync();
        assert!(viewable(x2));
        dev.close_editor();
    }

    #[test]
    #[ignore = "needs a private X server, see private_x"]
    fn vst3_editor_zamcomp() {
        editor_scenario("zam-plugins/lib/vst3/ZamComp.vst3", false);
    }

    #[test]
    #[ignore = "needs a private X server, see private_x"]
    fn vst3_editor_dragonfly() {
        editor_scenario("dragonfly-reverb/lib/vst3/DragonflyRoomReverb.vst3", false);
    }

    #[test]
    #[ignore = "needs a private X server, see private_x"]
    fn vst3_editor_dexed() {
        editor_scenario("dexed/lib/vst3/Dexed.vst3", true);
    }

    /// The same bundle reached through a symlink is the one module already open.
    #[test]
    fn vst3_module_shared_across_paths() {
        if no_fixtures() {
            return;
        }
        let d = std::env::temp_dir().join(format!("bubbleton-vst3-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let link = d.join("ZamComp.vst3");
        std::os::unix::fs::symlink(zamcomp(), &link).unwrap();
        let real = zamcomp();
        let same = host_thread::call(move || {
            let a = open_module(Path::new(&real)).unwrap();
            let b = open_module(&link).unwrap();
            Arc::ptr_eq(&a, &b)
        });
        let _ = std::fs::remove_dir_all(&d);
        assert!(
            same,
            "one dlopen handle must be one Module (one ModuleEntry/ModuleExit)"
        );
    }
}
