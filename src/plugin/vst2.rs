//! VST2 hosting. Spec: `plugins-vst2-scan` sections 2.1 to 2.8 and 3.7.
//!
//! Every non-realtime plugin call (open, prepare, state, editor, close) runs on the plugin
//! thread through `host_thread::call`. `process` and `midi` run on the audio thread and touch
//! only the preallocated buffers behind `Vst2::audio`.
use super::vst2_abi::*;
use super::{editor, host_thread};
use crate::device::{Loaded, Processor};
use parking_lot::Mutex;
use std::any::Any;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};

/// Set when a plugin reports a parameter change (`audioMasterAutomate`). The app polls it to
/// save the session later (plugins-vst2-scan section 5) and clears it after saving.
pub static PLUGIN_EDITED: AtomicBool = AtomicBool::new(false);

/// Rate and block size the host callback reports, shared by all plugins as in the original.
/// They follow the last `prepare`. Initial values are a choice (the model's default config).
static RATE_BITS: AtomicU64 = AtomicU64::new(48000.0f64.to_bits());
static BLOCK: AtomicUsize = AtomicUsize::new(128);

/// Most MIDI messages handed to the plugin per block.
const MAX_EVENTS: usize = 256;
/// Vendor and product name the host reports to plugins.
const HOST_NAME: &CStr = c"Bubbleton";
/// Largest chunk saved or restored, in bytes: the VST3 host's stream limit. A plugin's
/// effGetChunk length is not trusted beyond it.
const MAX_STATE: usize = 256 << 20;
/// Most parameters saved or restored. `numParams` comes from the plugin, and each one costs a
/// plugin call and 4 bytes of state; real plugins have a few thousand at most.
const MAX_PARAMS: usize = 1 << 20;
/// Most buffers allocated per direction. `numInputs` and `numOutputs` come from the plugin; one
/// reporting more is never processed (see `usable_channels`).
const MAX_CHANNELS: usize = 128;

/// The effGetChunk length as a byte count, or `None` when it is not in `1..=MAX_STATE`.
fn chunk_len(len: isize) -> Option<usize> {
    usize::try_from(len).ok().filter(|n| (1..=MAX_STATE).contains(n))
}

/// The plugin's `numParams`, negative as 0, capped at `MAX_PARAMS`.
fn param_count(n: i32) -> usize {
    usize::try_from(n).unwrap_or(0).min(MAX_PARAMS)
}

/// `AEffect::user`, the one field the host owns, as an atomic: the host writes it on the
/// plugin thread while `host_callback` may read it on any thread.
///
/// # Safety
/// `eff` must point to a live effect.
unsafe fn user_slot<'a>(eff: *mut AEffect) -> &'a AtomicPtr<c_void> {
    // SAFETY: `eff` is live, and `user` is a pointer-sized, pointer-aligned field of the
    // `#[repr(C)]` AEffect (`AtomicPtr` has the size and alignment of a pointer). The VST2 ABI
    // reserves it for the host, so the plugin never touches it, and the host reaches it only
    // through this function once the entry point has returned the effect. Every concurrent
    // access is therefore atomic, which is what `AtomicPtr::from_ptr` requires.
    unsafe { AtomicPtr::from_ptr(&raw mut (*eff).user) }
}
// `AtomicPtr::from_ptr` needs its own alignment, which some platforms make larger.
const _: () = assert!(align_of::<AtomicPtr<c_void>>() == align_of::<*mut c_void>());

/// Host callback. May be called from any thread, also during the entry point while `effect`
/// is still NULL, so it uses no per-instance data except `effect.user` (the instance's
/// [`Shared`], owned by the host). Off the plugin thread it takes no lock and allocates
/// nothing: the audio thread may call it.
unsafe extern "C" fn host_callback(
    effect: *mut AEffect,
    opcode: i32,
    index: i32,
    value: isize,
    ptr: *mut c_void,
    _opt: f32,
) -> isize {
    match opcode {
        AM_AUTOMATE => {
            PLUGIN_EDITED.store(true, Ordering::Relaxed);
            if !effect.is_null() {
                // SAFETY: the same reserved host slot used by AM_SIZE_WINDOW below.
                let shared = unsafe { user_slot(effect) }.load(Ordering::Acquire).cast::<Shared>();
                if let Some(s) = unsafe { shared.as_ref() } {
                    s.edited.store(true, Ordering::Release);
                }
            }
            0
        }
        AM_VERSION => 2400,
        AM_SIZE_WINDOW => {
            if effect.is_null() {
                return 0;
            }
            // SAFETY: a non-NULL effect passed back to us is the plugin's own live AEffect.
            let shared = unsafe { user_slot(effect) }.load(Ordering::Acquire) as *const Shared;
            if shared.is_null() {
                return 1;
            }
            // SAFETY: a non-NULL `user` is the instance's `Shared` (`Vst2::new`), which lives
            // as long as the effect.
            let shared = unsafe { &*shared };
            let (w, h) = (index.clamp(1, 32767) as u64, value.clamp(1, 32767) as u64);
            // Any thread may ask, the audio thread too (from inside processReplacing): only
            // record the size, with one atomic store. The plugin thread resizes the window,
            // now if this is it, else at the editor's next idle tick (20 ms).
            shared.resize.store(w << 32 | h, Ordering::Release);
            if host_thread::is_plugin_thread() {
                shared.apply_resize();
            }
            1
        }
        AM_GET_SAMPLE_RATE => f64::from_bits(RATE_BITS.load(Ordering::Relaxed)) as i64 as isize,
        AM_GET_BLOCK_SIZE => BLOCK.load(Ordering::Relaxed) as isize,
        AM_GET_VENDOR_STRING | AM_GET_PRODUCT_STRING => {
            if !ptr.is_null() {
                // SAFETY: the plugin passes a string buffer (64 bytes by convention).
                unsafe {
                    ptr::copy_nonoverlapping(
                        HOST_NAME.as_ptr(),
                        ptr as *mut std::ffi::c_char,
                        HOST_NAME.count_bytes() + 1,
                    )
                };
            }
            1
        }
        AM_GET_VENDOR_VERSION => 1,
        AM_CAN_DO => {
            if ptr.is_null() {
                return 0;
            }
            // SAFETY: the plugin passes a NUL-terminated string.
            let s = unsafe { CStr::from_ptr(ptr as *const std::ffi::c_char) };
            (s.to_bytes() == b"sizeWindow") as isize
        }
        AM_GET_LANGUAGE => LANG_ENGLISH,
        _ => 0,
    }
}

/// Audio-side state, locked by the audio thread for each block and by `prepare`.
struct Audio {
    active: bool,
    block: usize,
    ins: Vec<Vec<f32>>,
    outs: Vec<Vec<f32>>,
    in_ptrs: Vec<*mut f32>,
    out_ptrs: Vec<*mut f32>,
    queue: [[u8; 3]; MAX_EVENTS],
    queue_len: usize,
    /// Preallocated `effProcessEvents` block; its pointers point into `midi`.
    events: Box<Events>,
}

#[repr(C)]
struct Events {
    list: VstEventsN<MAX_EVENTS>,
    midi: [VstMidiEvent; MAX_EVENTS],
}

impl Events {
    fn new() -> Box<Events> {
        let mut e = Box::new(Events {
            list: VstEventsN {
                num_events: 0,
                reserved: 0,
                events: [ptr::null_mut(); MAX_EVENTS],
            },
            midi: [VstMidiEvent::default(); MAX_EVENTS],
        });
        // The box never moves, so these pointers stay valid for its life.
        for i in 0..MAX_EVENTS {
            e.list.events[i] = &mut e.midi[i] as *mut VstMidiEvent as *mut VstEvent;
        }
        e
    }
}

/// A loaded VST2 plugin.
pub struct Vst2 {
    eff: *mut AEffect,
    /// Flags read after the entry point.
    flags: i32,
    /// Taken and unloaded on the plugin thread in `Drop`, after `effClose`.
    lib: Option<libloading::Library>,
    audio: Mutex<Audio>,
    has_sidechain: AtomicBool,
    latency: AtomicUsize,
    /// Display name from effGetEffectName (the editor window's title).
    name: String,
    /// The open editor, if any. Only touched on the plugin thread, never held across a
    /// plugin or window call.
    editor: Mutex<Option<EditorState>>,
    /// Mirrors `editor.is_some()` for cheap reads from the UI thread.
    editor_open: AtomicBool,
    /// What the host callback may touch; `AEffect::user` points at it.
    shared: Arc<Shared>,
}

struct EditorState {
    win: editor::WinId,
    timer: host_thread::Token,
}

/// Host-owned state of one instance that `host_callback` reaches through `AEffect::user`.
/// `Vst2::new` points `user` at it; it is freed with the `Vst2`, after effClose.
#[derive(Default)]
struct Shared {
    edited: AtomicBool,
    /// The open editor's window, from before effEditOpen to after effEditClose. Only locked on
    /// the plugin thread.
    win: Mutex<Option<editor::WinId>>,
    /// The latest audioMasterSizeWindow request as `w << 32 | h`, 0 when none is pending.
    /// Stored from any thread; applied on the plugin thread.
    resize: AtomicU64,
}

impl Shared {
    /// Plugin thread. Resizes the open editor to the pending request, if both exist.
    fn apply_resize(&self) {
        let win = *self.win.lock();
        let Some(win) = win else { return };
        let r = self.resize.swap(0, Ordering::Acquire);
        if r != 0 {
            editor::resize(win, (r >> 32) as u32, r as u32);
        }
    }
}

/// Window events of one VST2 editor. Lives no longer than the editor, which is closed before
/// the `Vst2` is dropped, so `dev` stays valid.
struct EditorClient {
    dev: *const Vst2,
}

impl editor::Client for EditorClient {
    fn on_close(&mut self) {
        // SAFETY: see the struct docs; we are on the plugin thread.
        unsafe { (*self.dev).close_editor_now() }
    }
}

// SAFETY: `Vst2` holds raw pointers into the plugin and into its own buffers. The rule that
// makes sharing sound: non-realtime plugin calls (dispatcher outside processing, get/set
// parameter, unload) happen only on the plugin thread (`host_thread::call`); `process` and
// `midi` (processReplacing, effProcessEvents) happen only on the audio thread; the buffers and
// pointer arrays sit behind `audio`'s mutex, as `device.rs` requires.
unsafe impl Send for Vst2 {}
unsafe impl Sync for Vst2 {}

/// A `*mut AEffect` moved into a plugin-thread job.
#[derive(Clone, Copy)]
struct EffPtr(*mut AEffect);
// SAFETY: only dereferenced on the plugin thread, while the effect is alive.
unsafe impl Send for EffPtr {}

impl Vst2 {
    /// Wraps an effect whose entry point has run; dispatches nothing.
    fn new(eff: *mut AEffect, flags: i32, lib: Option<libloading::Library>) -> Vst2 {
        let shared = Arc::new(Shared::default());
        // SAFETY: the effect is live; `shared` outlives it (see `Shared`).
        unsafe { user_slot(eff) }.store(Arc::as_ptr(&shared) as *mut c_void, Ordering::Release);
        Vst2 {
            eff,
            flags,
            lib,
            has_sidechain: AtomicBool::new(false),
            latency: AtomicUsize::new(0),
            audio: Mutex::new(Audio {
                active: false,
                block: 0,
                ins: Vec::new(),
                outs: Vec::new(),
                in_ptrs: Vec::new(),
                out_ptrs: Vec::new(),
                queue: [[0; 3]; MAX_EVENTS],
                queue_len: 0,
                events: Events::new(),
            }),
            name: String::new(),
            editor: Mutex::new(None),
            editor_open: AtomicBool::new(false),
            shared,
        }
    }

    fn dispatch(&self, opcode: i32, index: i32, value: isize, ptr: *mut c_void, opt: f32) -> isize {
        // SAFETY: `eff` is the live effect for the whole life of `self`.
        unsafe { dispatch(self.eff, opcode, index, value, ptr, opt) }
    }

    /// Runs `f` on the plugin thread and waits for it.
    fn on_plugin<R: Send + 'static>(&self, f: impl FnOnce(&Vst2) -> R + Send + 'static) -> R {
        let addr = self as *const Vst2 as usize;
        // SAFETY: `call` blocks until `f` has run, so `self` outlives the use.
        host_thread::call(move || f(unsafe { &*(addr as *const Vst2) }))
    }

    /// Plugin thread. Spec 2.2.
    fn prepare_now(&self, sr: f64, max_block: usize) {
        RATE_BITS.store(sr.to_bits(), Ordering::Relaxed);
        BLOCK.store(max_block, Ordering::Relaxed);
        let mut a = self.audio.lock();
        if a.active {
            self.dispatch(EFF_STOP_PROCESS, 0, 0, ptr::null_mut(), 0.0);
            self.dispatch(EFF_MAINS_CHANGED, 0, 0, ptr::null_mut(), 0.0);
        }
        self.dispatch(EFF_SET_SAMPLE_RATE, 0, 0, ptr::null_mut(), sr as f32);
        self.dispatch(EFF_SET_BLOCK_SIZE, 0, max_block as isize, ptr::null_mut(), 0.0);
        self.dispatch(EFF_MAINS_CHANGED, 0, 1, ptr::null_mut(), 0.0);
        self.dispatch(EFF_START_PROCESS, 0, 0, ptr::null_mut(), 0.0);
        // Read only now: a plugin may change its channel counts on any of the calls above,
        // resume above all. Processing is excluded by the audio guard until `a` is released.
        // SAFETY: the effect is live.
        let (ni, no) = unsafe { channel_counts(self.eff) };
        let (ni, no) = (channel_count(ni), channel_count(no));
        let a = &mut *a;
        a.block = max_block;
        a.ins = vec![vec![0.0; max_block]; ni];
        a.outs = vec![vec![0.0; max_block]; no];
        a.in_ptrs = a.ins.iter_mut().map(|b| b.as_mut_ptr()).collect();
        a.out_ptrs = a.outs.iter_mut().map(|b| b.as_mut_ptr()).collect();
        a.active = true;
        self.has_sidechain.store(ni > 2, Ordering::Relaxed);
        // SAFETY: the live effect is prepared and processing is excluded by the audio guard.
        let delay = unsafe { (*self.eff).initial_delay };
        self.latency.store(delay.max(0) as usize, Ordering::Relaxed);
    }

    /// Plugin thread. Spec 2.6, save.
    fn state_now(&self) -> Vec<u8> {
        if self.flags & FLAG_PROGRAM_CHUNKS != 0 {
            let mut data: *mut c_void = ptr::null_mut();
            let len = self.dispatch(EFF_GET_CHUNK, 0, 0, &mut data as *mut *mut c_void as *mut c_void, 0.0);
            // A length out of range is a broken answer, not a chunk: the parameter list below
            // still saves something the restore path understands.
            if let Some(len) = chunk_len(len)
                && !data.is_null()
            {
                let mut v = Vec::new();
                if v.try_reserve_exact(len + 1).is_ok() {
                    v.push(b'C');
                    // SAFETY: the plugin returned `len` readable bytes at `data`; `len` is at
                    // most MAX_STATE, so the slice is a valid size.
                    v.extend_from_slice(unsafe { std::slice::from_raw_parts(data as *const u8, len) });
                    return v;
                }
            }
        }
        // SAFETY: plain reads of the live effect.
        let (n, get) = unsafe { (param_count((*self.eff).num_params), (*self.eff).get_parameter) };
        let mut v = Vec::with_capacity(1 + 4 * n);
        v.push(b'P');
        for i in 0..n as i32 {
            // SAFETY: index below numParams.
            let x = get.map_or(0.0, |g| unsafe { g(self.eff, i) });
            v.extend_from_slice(&x.to_le_bytes());
        }
        v
    }

    /// Plugin thread. Spec 2.6, restore.
    fn set_state_now(&self, bytes: &[u8]) {
        match bytes.first() {
            Some(b'P') => {
                // SAFETY: plain reads of the live effect.
                let (n, set) = unsafe { (param_count((*self.eff).num_params), (*self.eff).set_parameter) };
                let Some(set) = set else { return };
                // Choice: values past numParams are skipped (the original sends them anyway).
                for (i, c) in bytes[1..].as_chunks::<4>().0.iter().take(n).enumerate() {
                    let x = f32::from_le_bytes(*c);
                    // SAFETY: index below numParams.
                    unsafe { set(self.eff, i as i32, x) };
                }
            }
            Some(b'C') => {
                // Nothing to restore from an empty chunk, and one longer than any chunk we
                // save would only reach the plugin as a length it may truncate.
                if !(2..=MAX_STATE + 1).contains(&bytes.len()) {
                    return;
                }
                let mut chunk = bytes[1..].to_vec();
                self.dispatch(
                    EFF_SET_CHUNK,
                    0,
                    chunk.len() as isize,
                    chunk.as_mut_ptr() as *mut c_void,
                    0.0,
                );
            }
            _ => {}
        }
    }

    /// Plugin thread. The editor size from effEditGetRect; 400 x 300 when the plugin gives none.
    fn editor_rect(&self) -> (u32, u32) {
        let mut r: *mut ERect = ptr::null_mut();
        self.dispatch(EFF_EDIT_GET_RECT, 0, 0, &mut r as *mut *mut ERect as *mut c_void, 0.0);
        if r.is_null() {
            return (400, 300);
        }
        // SAFETY: the plugin returned a pointer to its rectangle.
        let r = unsafe { *r };
        (
            (r.right as i32 - r.left as i32).max(0) as u32,
            (r.bottom as i32 - r.top as i32).max(0) as u32,
        )
    }

    /// Plugin thread. Spec 2.8, open. `self` must be at its final address (boxed).
    fn open_editor_now(&self) {
        if let Some(win) = self.editor.lock().as_ref().map(|e| e.win) {
            editor::raise(win);
            return;
        }
        if self.flags & FLAG_HAS_EDITOR == 0 {
            return;
        }
        let (w, h) = self.editor_rect();
        let client = Box::new(EditorClient {
            dev: self as *const Vst2,
        });
        // No window system: nothing happens, as for a plugin without an editor.
        let Ok(win) = editor::create(&self.name, w, h, false, client) else {
            return;
        };
        // audioMasterSizeWindow resizes this window from now on; a request made while no
        // editor was open is stale.
        self.shared.resize.store(0, Ordering::Relaxed);
        *self.shared.win.lock() = Some(win);
        self.dispatch(EFF_EDIT_OPEN, 0, 0, editor::parent(win), 0.0);
        let (w, h) = self.editor_rect();
        editor::resize(win, w, h);
        let eff = EffPtr(self.eff);
        let shared = self.shared.clone();
        let timer = host_thread::add_timer(
            20,
            Box::new(move || {
                let e = eff;
                // SAFETY: the timer is removed before effEditClose and before unload.
                unsafe { dispatch(e.0, EFF_EDIT_IDLE, 0, 0, ptr::null_mut(), 0.0) };
                // Size requests from the plugin's other threads.
                shared.apply_resize();
            }),
        );
        editor::show(win);
        *self.editor.lock() = Some(EditorState { win, timer });
        self.editor_open.store(true, Ordering::Relaxed);
    }

    /// Plugin thread. Spec 2.8, close routine. No-op when no editor is open.
    fn close_editor_now(&self) {
        let Some(st) = self.editor.lock().take() else { return };
        self.editor_open.store(false, Ordering::Relaxed);
        host_thread::remove(st.timer);
        self.dispatch(EFF_EDIT_CLOSE, 0, 0, ptr::null_mut(), 0.0);
        *self.shared.win.lock() = None;
        editor::destroy(st.win);
    }

    /// Copies `l`/`r` (at most one block long) through the plugin, which reports `ni` inputs
    /// and `no >= 1` outputs, no more than are allocated. Audio thread, `a` locked.
    fn run(
        a: &mut Audio,
        eff: *mut AEffect,
        (ni, no): (usize, usize),
        l: &mut [f32],
        r: &mut [f32],
        sc: Option<(&[f32], &[f32])>,
    ) {
        let n = l.len();
        fill_inputs(&mut a.ins[..ni], l, r, sc);
        // SAFETY: the pointer arrays hold at least `ni` and `no` pointers to buffers of
        // `a.block >= n` frames, all alive.
        unsafe {
            if let Some(pr) = (*eff).process_replacing {
                pr(eff, a.in_ptrs.as_mut_ptr(), a.out_ptrs.as_mut_ptr(), n as i32);
            }
        }
        l.copy_from_slice(&a.outs[0][..n]);
        let ro = if no >= 2 { 1 } else { 0 };
        r.copy_from_slice(&a.outs[ro][..n]);
    }

    /// Test access to one parameter, on the plugin thread.
    #[cfg(test)]
    fn param(&self, i: i32) -> f32 {
        self.on_plugin(move |me| unsafe { (*me.eff).get_parameter.map_or(0.0, |g| g(me.eff, i)) })
    }

    #[cfg(test)]
    fn set_param(&self, i: i32, x: f32) {
        self.on_plugin(move |me| unsafe {
            if let Some(s) = (*me.eff).set_parameter {
                s(me.eff, i, x)
            }
        })
    }
}

/// Calls the dispatcher of `eff` if it has one.
///
/// # Safety
/// `eff` must point to a live effect.
unsafe fn dispatch(eff: *mut AEffect, opcode: i32, index: i32, value: isize, ptr: *mut c_void, opt: f32) -> isize {
    // SAFETY: guaranteed by the caller.
    match unsafe { (*eff).dispatcher } {
        Some(d) => unsafe { d(eff, opcode, index, value, ptr, opt) },
        None => 0,
    }
}

/// The plugin's `numInputs` and `numOutputs` as it reports them now.
///
/// # Safety
/// `eff` must point to a live effect.
unsafe fn channel_counts(eff: *mut AEffect) -> (i32, i32) {
    // SAFETY: guaranteed by the caller. Volatile: the plugin may rewrite the fields from its
    // own threads, so the compiler must not reuse an earlier read.
    unsafe {
        (
            ptr::read_volatile(&raw const (*eff).num_inputs),
            ptr::read_volatile(&raw const (*eff).num_outputs),
        )
    }
}

/// A reported channel count as the number of buffers to allocate: negative as 0, capped at
/// `MAX_CHANNELS`.
fn channel_count(n: i32) -> usize {
    usize::try_from(n).unwrap_or(0).min(MAX_CHANNELS)
}

/// The counts a plugin reports now, as `(inputs, outputs)`, when the buffers allocated for
/// `allocated` cover them and there is an output to read; `None` means do not process.
fn usable_channels(reported: (i32, i32), allocated: (usize, usize)) -> Option<(usize, usize)> {
    let ni = usize::try_from(reported.0).unwrap_or(0);
    let no = usize::try_from(reported.1).unwrap_or(0);
    (ni <= allocated.0 && (1..=allocated.1).contains(&no)).then_some((ni, no))
}

fn fill_inputs(ins: &mut [Vec<f32>], l: &[f32], r: &[f32], sc: Option<(&[f32], &[f32])>) {
    let mono = ins.len() == 1;
    for (i, input) in ins.iter_mut().enumerate() {
        let dst = &mut input[..l.len()];
        match (i, sc) {
            (0, _) if mono => {
                for ((d, x), y) in dst.iter_mut().zip(l).zip(r) {
                    *d = (x + y) * 0.5;
                }
            }
            (0, _) => dst.copy_from_slice(l),
            (1, _) => dst.copy_from_slice(r),
            (2, Some((sl, _))) => dst.copy_from_slice(sl),
            (3, Some((_, sr))) => dst.copy_from_slice(sr),
            _ => dst.fill(0.0),
        }
    }
}

#[test]
fn sidechain_pin_mapping() {
    let mut ins = vec![vec![9.0; 1]; 5];
    fill_inputs(&mut ins, &[1.0], &[3.0], Some((&[4.0], &[5.0])));
    assert_eq!(ins, [[1.0], [3.0], [4.0], [5.0], [0.0]]);
    fill_inputs(&mut ins, &[1.0], &[3.0], None);
    assert_eq!(ins, [[1.0], [3.0], [0.0], [0.0], [0.0]]);
    fill_inputs(&mut ins[..1], &[1.0], &[3.0], None);
    assert_eq!(ins[0], [2.0]);
}

impl Processor for Vst2 {
    fn prepare(&self, sr: f64, max_block: usize) {
        self.on_plugin(move |me| me.prepare_now(sr, max_block));
    }

    fn process(&self, l: &mut [f32], r: &mut [f32]) {
        self.process_with_sidechain(l, r, None);
    }

    fn has_sidechain(&self) -> bool {
        self.has_sidechain.load(Ordering::Relaxed)
    }

    fn latency_samples(&self) -> usize {
        self.latency.load(Ordering::Relaxed)
    }

    fn is_instrument(&self) -> bool {
        self.flags & FLAG_IS_SYNTH != 0
    }

    fn process_with_sidechain(&self, l: &mut [f32], r: &mut [f32], sc: Option<(&[f32], &[f32])>) {
        let Some(mut guard) = self.audio.try_lock() else { return };
        let a = &mut *guard;
        if a.block == 0 || !a.active {
            return;
        }
        // A plugin may change its channel counts after `prepare` (audioMasterIOChanged, or
        // silently). It reads as many pointers as it reports, so a count past the buffers
        // bypasses it until the next `prepare`.
        // SAFETY: the effect is live.
        let counts = unsafe { channel_counts(self.eff) };
        let Some(ch) = usable_channels(counts, (a.ins.len(), a.outs.len())) else {
            return;
        };
        if a.queue_len > 0 {
            let ev = &mut *a.events;
            for (m, q) in ev.midi.iter_mut().zip(&a.queue[..a.queue_len]) {
                *m = VstMidiEvent {
                    type_: MIDI_TYPE,
                    byte_size: 32,
                    midi_data: [q[0], q[1], q[2], 0],
                    ..VstMidiEvent::default()
                };
            }
            ev.list.num_events = a.queue_len as i32;
            let p = &mut ev.list as *mut VstEventsN<MAX_EVENTS> as *mut c_void;
            // SAFETY: live effect; the event block stays valid during the call.
            unsafe { dispatch(self.eff, EFF_PROCESS_EVENTS, 0, 0, p, 0.0) };
            a.queue_len = 0;
        }
        // Choice: blocks longer than the prepared size are split instead of panicking.
        let n = l.len().min(r.len());
        let mut off = 0;
        while off < n {
            let m = (n - off).min(a.block);
            let key = crate::device::sidechain_block(sc, off, m);
            Self::run(a, self.eff, ch, &mut l[off..off + m], &mut r[off..off + m], key);
            off += m;
        }
    }

    fn midi(&self, events: &[[u8; 3]]) {
        let Some(mut a) = self.audio.try_lock() else { return };
        let n = events.len().min(MAX_EVENTS);
        a.queue[..n].copy_from_slice(&events[..n]);
        a.queue_len = n;
    }

    fn state(&self) -> Vec<u8> {
        self.on_plugin(|me| me.state_now())
    }

    fn set_state(&self, bytes: &[u8]) {
        let bytes = bytes.to_vec();
        self.on_plugin(move |me| me.set_state_now(&bytes));
    }

    fn has_editor(&self) -> bool {
        self.flags & FLAG_HAS_EDITOR != 0
    }

    fn open_editor(&self) {
        self.on_plugin(|me| me.open_editor_now());
    }

    fn close_editor(&self) {
        self.on_plugin(|me| me.close_editor_now());
    }

    fn is_busy(&self) -> bool {
        self.shared.edited.swap(false, Ordering::Acquire)
    }

    fn editor_open(&self) -> bool {
        self.editor_open.load(Ordering::Relaxed)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Drop for Vst2 {
    fn drop(&mut self) {
        // Spec 2.7: close the editor, suspend, close, then unload the library, all on the
        // plugin thread.
        self.close_editor();
        let eff = EffPtr(self.eff);
        let lib = self.lib.take();
        host_thread::call(move || {
            let e = eff;
            // SAFETY: the effect is alive until its library is unloaded below.
            unsafe {
                dispatch(e.0, EFF_STOP_PROCESS, 0, 0, ptr::null_mut(), 0.0);
                dispatch(e.0, EFF_MAINS_CHANGED, 0, 0, ptr::null_mut(), 0.0);
                dispatch(e.0, EFF_CLOSE, 0, 0, ptr::null_mut(), 0.0);
            }
            drop(lib);
        });
    }
}

/// Loads a VST2 plugin from a shared object and runs the open sequence. Runs on the plugin
/// thread (`host_thread::call`) whatever thread calls it. Error texts as in the spec:
/// "Could not load {path}", "Not a VST2 plugin", ...
pub fn load(path: &str) -> Result<Loaded, String> {
    #[cfg(target_os = "macos")]
    if !std::path::Path::new(path).is_dir() {
        return Err(format!("Could not load {path}"));
    }
    let path = path.to_string();
    host_thread::call(move || load_now(&path))
}

fn load_now(path: &str) -> Result<Loaded, String> {
    // Only a regular file (symlinks followed): dlopen on a FIFO or a device blocks in open().
    #[cfg(target_os = "macos")]
    let bin = super::bundle::module_path(std::path::Path::new(path));
    #[cfg(target_os = "linux")]
    let bin = std::path::Path::new(path);
    if !bin.is_file() {
        return Err(format!("Could not load {path}"));
    }
    // SAFETY: loading runs the library's initialisers; the user chose this file as a plugin.
    let lib = unsafe { libloading::Library::new(bin) }.map_err(|_| format!("Could not load {path}"))?;
    #[cfg(target_os = "linux")]
    let alternate = c"main";
    #[cfg(target_os = "macos")]
    let alternate = c"main_macho";
    let entry: Option<EntryFn> = unsafe {
        lib.get::<EntryFn>(b"VSTPluginMain\0")
            .or_else(|_| lib.get::<EntryFn>(alternate.to_bytes_with_nul()))
            .ok()
            .map(|s| *s)
    };
    let not_vst = || "Not a VST2 plugin".to_string();
    let entry = entry.ok_or_else(not_vst)?;
    // SAFETY: the entry point of a VST2 plugin takes the host callback.
    let eff = unsafe { entry(host_callback) };
    // SAFETY: checked non-NULL before the read.
    if eff.is_null() || unsafe { (*eff).magic } != MAGIC {
        return Err(not_vst());
    }
    let flags = unsafe { (*eff).flags };
    if flags & FLAG_CAN_REPLACING == 0 || unsafe { (*eff).process_replacing }.is_none() {
        // A real effect exists (magic checked): close it before its library is unloaded.
        // SAFETY: valid effect, plugin thread.
        unsafe { dispatch(eff, EFF_CLOSE, 0, 0, ptr::null_mut(), 0.0) };
        return Err("Plugin does not support processReplacing".into());
    }
    let mut dev = Vst2::new(eff, flags, Some(lib));
    dev.dispatch(EFF_OPEN, 0, 0, ptr::null_mut(), 0.0);
    // Larger than the 64 bytes the spec reads, against plugins that write past the limit.
    let mut buf = [0u8; 256];
    dev.dispatch(EFF_GET_EFFECT_NAME, 0, 0, buf.as_mut_ptr() as *mut c_void, 0.0);
    let name = match buf[..64].iter().position(|&b| b == 0) {
        Some(end) if end > 0 => String::from_utf8_lossy(&buf[..end]).into_owned(),
        _ => std::path::Path::new(path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    // Spec 2.1 step 6: prepared at once, so a state restore finds the plugin resumed.
    dev.prepare_now(
        f64::from_bits(RATE_BITS.load(Ordering::Relaxed)),
        BLOCK.load(Ordering::Relaxed),
    );
    dev.name = name.clone();
    Ok(Loaded {
        name,
        cid: String::new(),
        imp: Box::new(dev),
    })
}

/// Check a native VST2 bundle without executing it.
#[cfg(target_os = "macos")]
pub fn looks_like_vst2(path: &std::path::Path) -> bool {
    super::bundle::preflight(path)
}

#[cfg(target_os = "linux")]
/// True if the file is an ELF shared object that exports a VST2 entry symbol
/// (`VSTPluginMain` or `main`). Reads the file's symbol table; never loads or runs it.
pub fn looks_like_vst2(path: &std::path::Path) -> bool {
    elf_exports(path, &[b"VSTPluginMain", b"main"]).unwrap_or(false)
}

/// Reads `len` bytes at `off`, refusing absurd sizes and ranges past the end of the file, so
/// that header fields never make a small file reserve a large buffer.
#[cfg(target_os = "linux")]
fn read_at(f: &std::fs::File, off: u64, len: u64) -> Option<Vec<u8>> {
    use std::os::unix::fs::FileExt;
    if !in_file(off, len, f.metadata().ok()?.len()) {
        return None;
    }
    let mut v = vec![0u8; len as usize];
    f.read_exact_at(&mut v, off).ok()?;
    Some(v)
}

/// True if `len` bytes at `off` lie inside a file of `file_len` bytes and `len` is at most
/// 256 MiB.
#[cfg(target_os = "linux")]
fn in_file(off: u64, len: u64, file_len: u64) -> bool {
    len <= 256 << 20 && off.checked_add(len).is_some_and(|end| end <= file_len)
}

#[cfg(target_os = "linux")]
fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
#[cfg(target_os = "linux")]
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
#[cfg(target_os = "linux")]
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// True if the 64-bit little-endian ELF file defines a global or weak function in `.dynsym`
/// whose name is one of `names`. `None` on any malformed or unreadable input.
#[cfg(target_os = "linux")]
fn elf_exports(path: &std::path::Path, names: &[&[u8]]) -> Option<bool> {
    const SHT_DYNSYM: u32 = 11;
    const STT_FUNC: u8 = 2;
    const STB_GLOBAL: u8 = 1;
    const STB_WEAK: u8 = 2;
    let f = std::fs::File::open(path).ok()?;
    let h = read_at(&f, 0, 64)?;
    if h[..4] != *b"\x7fELF" || h[4] != 2 || h[5] != 1 {
        return None;
    }
    let shoff = u64_at(&h, 0x28)?;
    let shentsize = u16_at(&h, 0x3a)? as u64;
    let shnum = u16_at(&h, 0x3c)? as u64;
    if shentsize < 64 || shnum == 0 {
        return None;
    }
    let sh = read_at(&f, shoff, shentsize.checked_mul(shnum)?)?;
    let sec = |i: u64| -> Option<&[u8]> {
        let o = (i * shentsize) as usize;
        sh.get(o..o + 64)
    };
    let dynsym = (0..shnum).filter_map(sec).find(|s| u32_at(s, 4) == Some(SHT_DYNSYM))?;
    let (sym_off, sym_size, link, entsize) = (
        u64_at(dynsym, 24)?,
        u64_at(dynsym, 32)?,
        u32_at(dynsym, 40)? as u64,
        u64_at(dynsym, 56)?,
    );
    if entsize < 24 || link >= shnum {
        return None;
    }
    let strsec = sec(link)?;
    let strtab = read_at(&f, u64_at(strsec, 24)?, u64_at(strsec, 32)?)?;
    let syms = read_at(&f, sym_off, sym_size)?;
    for s in syms.chunks_exact(entsize as usize) {
        let info = s[4];
        let shndx = u16_at(s, 6)?;
        let bind = info >> 4;
        if info & 0xf != STT_FUNC || shndx == 0 || (bind != STB_GLOBAL && bind != STB_WEAK) {
            continue;
        }
        let name_off = u32_at(s, 0)? as usize;
        let Some(rest) = strtab.get(name_off..) else { continue };
        let name = &rest[..rest.iter().position(|&b| b == 0).unwrap_or(rest.len())];
        if names.contains(&name) {
            return Some(true);
        }
    }
    Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::{AtomicI32, AtomicIsize};

    const FIX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/plugins");
    fn zam(name: &str) -> String {
        format!("{FIX}/zam-plugins/lib/vst/{name}")
    }
    const VST3_SO: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/plugins/zam-plugins/lib/vst3/ZamComp.vst3/Contents/x86_64-linux/ZamComp.so"
    );

    /// True, with a note, when `fixtures/plugins` is not there (as in the Nix build sandbox): the
    /// tests that load fixture plugins then skip themselves.
    pub(super) fn no_fixtures() -> bool {
        let missing = !cfg!(target_os = "linux") || !Path::new(FIX).is_dir();
        if missing {
            eprintln!("skipped: {FIX} is missing");
        }
        missing
    }

    /// True, with a note, where a test cannot reach the plugin thread: on macOS that is the
    /// process's main thread, which the test harness keeps for itself, so a job sent to it
    /// from a test would never run.
    fn no_plugin_thread() -> bool {
        let missing = cfg!(target_os = "macos");
        if missing {
            eprintln!("skipped: the test harness holds the plugin thread");
        }
        missing
    }

    /// A FIFO named like a plugin is refused at once instead of blocking in dlopen.
    #[test]
    fn vst2_fifo_is_refused() {
        let d = std::env::temp_dir().join(format!("bubbleton-vst2-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("pipe.so");
        let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
        let p = p.to_string_lossy().into_owned();
        assert_eq!(load(&p).err().expect("error"), format!("Could not load {p}"));
        let _ = std::fs::remove_dir_all(&d);
    }

    fn vst2(l: &Loaded) -> &Vst2 {
        l.imp.as_any().downcast_ref::<Vst2>().expect("a Vst2")
    }

    /// A plugin written in the test: its `AEffect` first, then what its callbacks answer.
    /// The effect is only reached through raw pointers, as a real plugin's is.
    #[repr(C)]
    struct Fake {
        eff: AEffect,
        st: FakeState,
    }

    #[derive(Default)]
    struct FakeState {
        /// effGetChunk's answer: the length and the data pointer.
        chunk_len: AtomicIsize,
        chunk_ptr: AtomicPtr<c_void>,
        /// The length of the last effSetChunk, -1 before any.
        set_chunk_len: AtomicIsize,
        /// `numOutputs` the plugin switches to on resume; -1 keeps it.
        outs_on_resume: AtomicI32,
        /// processReplacing calls.
        processed: AtomicUsize,
    }

    /// The state of the `Fake` whose effect is `e`.
    ///
    /// # Safety
    /// `e` must be the `eff` field of a live `Fake`.
    unsafe fn fake_state<'a>(e: *mut AEffect) -> &'a FakeState {
        // SAFETY: guaranteed by the caller; the reference covers `st` only, never `eff`.
        unsafe { &(*(e as *const Fake)).st }
    }

    /// Owns a leaked [`Fake`]; drop it after the `Vst2` that uses it.
    struct FakeBox(*mut Fake);

    impl FakeBox {
        fn new(flags: i32) -> FakeBox {
            // SAFETY: every AEffect field is an integer, a float, a raw pointer or an
            // `Option` of a function pointer, for all of which zero is valid.
            let mut eff: AEffect = unsafe { std::mem::zeroed() };
            eff.magic = MAGIC;
            eff.flags = flags | FLAG_CAN_REPLACING;
            eff.dispatcher = Some(fake_dispatch);
            eff.get_parameter = Some(fake_get_parameter);
            eff.process_replacing = Some(fake_process);
            eff.num_params = 3;
            eff.num_inputs = 2;
            eff.num_outputs = 2;
            let st = FakeState::default();
            st.set_chunk_len.store(-1, Ordering::SeqCst);
            st.outs_on_resume.store(-1, Ordering::SeqCst);
            FakeBox(Box::into_raw(Box::new(Fake { eff, st })))
        }
        fn eff(&self) -> *mut AEffect {
            self.0.cast()
        }
        fn fake(&self) -> &FakeState {
            // SAFETY: alive until drop.
            unsafe { fake_state(self.eff()) }
        }
        fn vst2(&self) -> Vst2 {
            // SAFETY: plain read of the live effect.
            Vst2::new(self.eff(), unsafe { (*self.eff()).flags }, None)
        }
    }

    impl Drop for FakeBox {
        fn drop(&mut self) {
            // SAFETY: made by `Box::into_raw` in `new`.
            drop(unsafe { Box::from_raw(self.0) });
        }
    }

    unsafe extern "C" fn fake_dispatch(
        e: *mut AEffect,
        opcode: i32,
        _index: i32,
        value: isize,
        ptr: *mut c_void,
        _opt: f32,
    ) -> isize {
        // SAFETY: the host calls us with our own live effect.
        let f = unsafe { fake_state(e) };
        match opcode {
            EFF_GET_CHUNK => {
                // SAFETY: the host passes a pointer to its data pointer.
                unsafe { *(ptr as *mut *mut c_void) = f.chunk_ptr.load(Ordering::SeqCst) };
                f.chunk_len.load(Ordering::SeqCst)
            }
            EFF_SET_CHUNK => {
                f.set_chunk_len.store(value, Ordering::SeqCst);
                0
            }
            EFF_MAINS_CHANGED if value == 1 => {
                let n = f.outs_on_resume.load(Ordering::SeqCst);
                if n >= 0 {
                    // SAFETY: our own effect.
                    unsafe { (*e).num_outputs = n };
                }
                0
            }
            _ => 0,
        }
    }

    /// Writes `k + 1` to every frame of output `k`, for as many outputs as it reports.
    unsafe extern "C" fn fake_process(e: *mut AEffect, _ins: *mut *mut f32, outs: *mut *mut f32, frames: i32) {
        // SAFETY: our own live effect; the host passes `numOutputs` buffers of `frames`.
        unsafe {
            fake_state(e).processed.fetch_add(1, Ordering::SeqCst);
            for k in 0..(*e).num_outputs as usize {
                std::slice::from_raw_parts_mut(*outs.add(k), frames as usize).fill(k as f32 + 1.0);
            }
        }
    }

    unsafe extern "C" fn fake_get_parameter(_e: *mut AEffect, i: i32) -> f32 {
        i as f32
    }

    /// A chunk length the plugin cannot back with data is never trusted: the state falls back
    /// to the parameter list. Before the bound, `isize::MAX` panicked in `with_capacity` and
    /// a large length read past the plugin's buffer.
    #[test]
    fn vst2_bad_chunk_length_falls_back_to_parameters() {
        if no_plugin_thread() {
            return;
        }
        static DATA: [u8; 4] = *b"abcd";
        let f = FakeBox::new(FLAG_PROGRAM_CHUNKS);
        let d = f.vst2();
        let params: Vec<u8> = std::iter::once(b'P')
            .chain([0.0f32, 1.0, 2.0].iter().flat_map(|x| x.to_le_bytes()))
            .collect();
        let data = DATA.as_ptr() as *mut c_void;
        for (len, p) in [
            (isize::MAX, data),
            (MAX_STATE as isize + 1, data),
            (0, data),
            (-1, data),
            (isize::MIN, data),
            (4, ptr::null_mut()),
        ] {
            f.fake().chunk_len.store(len, Ordering::SeqCst);
            f.fake().chunk_ptr.store(p, Ordering::SeqCst);
            assert_eq!(d.state(), params, "length {len}");
        }
        f.fake().chunk_len.store(4, Ordering::SeqCst);
        f.fake().chunk_ptr.store(data, Ordering::SeqCst);
        assert_eq!(d.state(), b"Cabcd");
        drop(d);
    }

    /// `numParams` sizes the parameter state: a huge count is capped, a negative one is 0.
    #[test]
    fn vst2_parameter_count_is_bounded() {
        if no_plugin_thread() {
            return;
        }
        let f = FakeBox::new(0);
        let d = f.vst2();
        // SAFETY: no other thread touches the effect between the calls.
        unsafe { (*f.eff()).num_params = i32::MAX };
        assert_eq!(d.state().len(), 1 + 4 * MAX_PARAMS);
        unsafe { (*f.eff()).num_params = -5 };
        assert_eq!(d.state(), b"P");
        d.set_state(b"P\0\0\0\0");
        drop(d);
    }

    /// A restored chunk reaches the plugin only when it holds data.
    #[test]
    fn vst2_empty_chunk_is_not_restored() {
        if no_plugin_thread() {
            return;
        }
        let f = FakeBox::new(FLAG_PROGRAM_CHUNKS);
        let d = f.vst2();
        d.set_state(b"C");
        assert_eq!(f.fake().set_chunk_len.load(Ordering::SeqCst), -1);
        d.set_state(b"Cxy");
        assert_eq!(f.fake().set_chunk_len.load(Ordering::SeqCst), 2);
        drop(d);
    }

    /// Buffers are sized from the counts the plugin reports once resumed: one that adds
    /// outputs in effMainsChanged(1) used to write past the pointer array.
    #[test]
    fn vst2_buffers_follow_the_resumed_channel_counts() {
        if no_plugin_thread() {
            return;
        }
        let f = FakeBox::new(0);
        f.fake().outs_on_resume.store(4, Ordering::SeqCst);
        let d = f.vst2();
        d.prepare(48000.0, 16);
        {
            let a = d.audio.lock();
            assert_eq!((a.outs.len(), a.out_ptrs.len()), (4, 4));
        }
        let (mut l, mut r) = ([0.5; 16], [0.5; 16]);
        d.process(&mut l, &mut r);
        assert_eq!((l, r), ([1.0; 16], [2.0; 16]));
        drop(d);
    }

    /// Counts past the prepared buffers, changed after `prepare` or absurd from the start,
    /// bypass the plugin instead of handing it short pointer arrays.
    #[test]
    fn vst2_channel_counts_past_the_buffers_bypass() {
        if no_plugin_thread() {
            return;
        }
        let f = FakeBox::new(0);
        let d = f.vst2();
        d.prepare(48000.0, 16);
        let calls = || f.fake().processed.load(Ordering::SeqCst);
        let set_outs = |n| unsafe { ptr::write_volatile(&raw mut (*f.eff()).num_outputs, n) };
        let mut lr = ([0.5; 16], [0.5; 16]);
        set_outs(8);
        d.process(&mut lr.0, &mut lr.1);
        assert_eq!((calls(), lr), (0, ([0.5; 16], [0.5; 16])));
        // Fewer outputs than buffers is fine; mono feeds both sides.
        set_outs(1);
        d.process(&mut lr.0, &mut lr.1);
        assert_eq!((calls(), lr), (1, ([1.0; 16], [1.0; 16])));
        set_outs(-3);
        d.process(&mut lr.0, &mut lr.1);
        assert_eq!(calls(), 1);

        f.fake().outs_on_resume.store(i32::MAX, Ordering::SeqCst);
        d.prepare(48000.0, 16);
        assert_eq!(d.audio.lock().outs.len(), MAX_CHANNELS);
        d.process(&mut lr.0, &mut lr.1);
        assert_eq!(calls(), 1);
        drop(d);
    }

    /// sizeWindow off the plugin thread (the audio thread, say, from inside processReplacing)
    /// only stores the request; it used to post a boxed job under the queue lock. The plugin
    /// thread applies it once an editor window is open, as the editor's idle timer does.
    #[test]
    fn vst2_size_window_off_the_plugin_thread_is_only_recorded() {
        if no_plugin_thread() {
            return;
        }
        let f = FakeBox::new(0);
        let d = f.vst2();
        // SAFETY: the effect is live; `Vst2::new` wrote `user` and nothing writes it now.
        assert_eq!(unsafe { (*f.eff()).user } as *const Shared, Arc::as_ptr(&d.shared));
        let size_window = |w, h| unsafe { host_callback(f.eff(), AM_SIZE_WINDOW, w, h, ptr::null_mut(), 0.0) };
        let pending = || d.shared.resize.load(Ordering::SeqCst);
        assert!(!host_thread::is_plugin_thread());
        assert_eq!(size_window(300, 200), 1);
        assert_eq!(pending(), 300 << 32 | 200);
        assert_eq!(size_window(-5, 1 << 40), 1);
        assert_eq!(pending(), 1 << 32 | 32767);
        // No editor: nothing to resize, the request waits.
        let s = d.shared.clone();
        host_thread::call(move || s.apply_resize());
        assert_eq!(pending(), 1 << 32 | 32767);
        // An open editor (a window id the window system does not know) takes it.
        let s = d.shared.clone();
        host_thread::call(move || {
            *s.win.lock() = Some(u64::MAX);
            s.apply_resize();
            *s.win.lock() = None;
        });
        assert_eq!(pending(), 0);
        drop(d);
    }

    #[test]
    fn vst2_usable_channels() {
        assert_eq!(usable_channels((2, 2), (2, 2)), Some((2, 2)));
        assert_eq!(usable_channels((-1, 1), (2, 2)), Some((0, 1)));
        assert_eq!(usable_channels((3, 2), (2, 2)), None);
        assert_eq!(usable_channels((2, 3), (2, 2)), None);
        assert_eq!(usable_channels((2, 0), (2, 2)), None);
        assert_eq!(usable_channels((2, i32::MIN), (2, 2)), None);
        assert_eq!(channel_count(-7), 0);
        assert_eq!(channel_count(i32::MAX), MAX_CHANNELS);
    }

    #[test]
    fn vst2_looks_like() {
        if no_fixtures() {
            return;
        }
        for e in std::fs::read_dir(format!("{FIX}/zam-plugins/lib/vst")).unwrap() {
            let p = e.unwrap().path();
            assert!(looks_like_vst2(&p), "{p:?}");
        }
        assert!(looks_like_vst2(Path::new(&format!(
            "{FIX}/wolf-shaper/lib/vst/wolf-shaper-vst.so"
        ))));
        assert!(!looks_like_vst2(Path::new(VST3_SO)));
        assert!(!looks_like_vst2(Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/Cargo.toml"
        ))));
        assert!(!looks_like_vst2(Path::new("/nonexistent/x.so")));
    }

    /// Header fields of a 64-byte file used to make the symbol check reserve up to 768 MiB:
    /// reads are now bounded by the file.
    #[cfg(target_os = "linux")]
    #[test]
    fn vst2_elf_reads_stay_inside_the_file() {
        assert!(in_file(0, 64, 64));
        assert!(in_file(64, 0, 64));
        assert!(!in_file(0, 65, 64));
        assert!(!in_file(1, 64, 64));
        assert!(!in_file(u64::MAX, 2, u64::MAX));
        assert!(!in_file(0, (256 << 20) + 1, u64::MAX));
    }

    #[test]
    fn vst2_host_callback_answers() {
        unsafe {
            let n = ptr::null_mut();
            assert_eq!(host_callback(n, AM_VERSION, 0, 0, n.cast(), 0.0), 2400);
            assert_eq!(host_callback(n, AM_SIZE_WINDOW, 10, 10, n.cast(), 0.0), 0);
            assert_eq!(host_callback(n, AM_GET_LANGUAGE, 0, 0, n.cast(), 0.0), 1);
            assert_eq!(host_callback(n, AM_GET_VENDOR_VERSION, 0, 0, n.cast(), 0.0), 1);
            assert_eq!(host_callback(n, 7, 0, 0, n.cast(), 0.0), 0);
            assert_eq!(host_callback(n, 99, 0, 0, n.cast(), 0.0), 0);
            let mut s = *b"sizeWindow\0";
            assert_eq!(host_callback(n, AM_CAN_DO, 0, 0, s.as_mut_ptr().cast(), 0.0), 1);
            let mut s = *b"sizeWindowX\0";
            assert_eq!(host_callback(n, AM_CAN_DO, 0, 0, s.as_mut_ptr().cast(), 0.0), 0);
            let mut buf = [0xffu8; 64];
            assert_eq!(
                host_callback(n, AM_GET_VENDOR_STRING, 0, 0, buf.as_mut_ptr().cast(), 0.0),
                1
            );
            assert_eq!(&buf[..11], b"Bubbleton\0\xff");
        }
    }

    #[test]
    fn vst2_load_errors() {
        if no_fixtures() {
            return;
        }
        let e = load(VST3_SO).err().expect("error");
        assert_eq!(e, "Not a VST2 plugin");
        let txt = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        assert_eq!(load(txt).err().expect("error"), format!("Could not load {txt}"));
    }

    #[test]
    fn vst2_sidechain_survives_split_blocks_and_clears_on_disconnect() {
        if no_fixtures() {
            return;
        }
        let loaded = load(&zam("ZamCompX2-vst.so")).expect("load stereo compressor");
        let d = vst2(&loaded);
        d.prepare(48000.0, 32);
        assert!(d.has_sidechain());
        let mut key = [0.2; 64];
        key[32..].fill(0.4);
        d.process_with_sidechain(&mut [0.1; 64], &mut [0.1; 64], Some((&key, &key)));
        assert_eq!(d.audio.lock().ins[2], [0.4; 32]);
        d.process(&mut [0.1; 32], &mut [0.1; 32]);
        assert_eq!(d.audio.lock().ins[2], [0.0; 32]);
    }

    #[test]
    fn vst2_zamcomp_process_and_state() {
        if no_fixtures() {
            return;
        }
        let a = load(&zam("ZamComp-vst.so")).expect("load");
        assert!(!a.name.is_empty());
        assert_eq!(a.cid, "");
        a.imp.prepare(48000.0, 256);
        let (mut l, mut r) = (vec![0.0f32; 256], vec![0.0f32; 256]);
        let mut energy = 0.0f64;
        let mut t = 0usize;
        for _ in 0..100 {
            for i in 0..256 {
                let x = 0.05 * (2.0 * std::f32::consts::PI * 440.0 * (t + i) as f32 / 48000.0).sin();
                l[i] = x;
                r[i] = x;
            }
            t += 256;
            a.imp.midi(&[[0x90, 60, 100]]);
            a.imp.process(&mut l, &mut r);
            assert!(l.iter().chain(&r).all(|x| x.is_finite()));
            energy += l.iter().chain(&r).map(|&x| (x as f64).powi(2)).sum::<f64>();
        }
        assert!(energy > 1e-3, "silent output: {energy}");
        // A shorter and a longer block than prepared.
        a.imp.process(&mut l[..100], &mut r[..100]);
        let (mut l2, mut r2) = (vec![0.01f32; 600], vec![0.01f32; 600]);
        a.imp.process(&mut l2, &mut r2);

        let v = vst2(&a);
        let n = unsafe { (*v.eff).num_params };
        assert!(n > 0);
        v.set_param(0, 0.37);
        let st = a.imp.state();
        assert!(matches!(st.first(), Some(b'C' | b'P')), "{:?}", st.first());
        let b = load(&zam("ZamComp-vst.so")).expect("load 2");
        b.imp.prepare(48000.0, 256);
        let vb = vst2(&b);
        assert_ne!(vb.param(0), v.param(0));
        b.imp.set_state(&st);
        assert!(
            (vb.param(0) - v.param(0)).abs() < 1e-6,
            "{} vs {}",
            vb.param(0),
            v.param(0)
        );
        // Unknown first byte: ignored.
        b.imp.set_state(b"Xabc");
        b.imp.set_state(&[]);
    }

    #[test]
    fn vst2_wolf_shaper_loads() {
        if no_fixtures() {
            return;
        }
        let a = load(&format!("{FIX}/wolf-shaper/lib/vst/wolf-shaper-vst.so")).expect("load");
        assert!(!a.name.is_empty());
        a.imp.prepare(44100.0, 64);
        let (mut l, mut r) = (vec![0.1f32; 64], vec![-0.1f32; 64]);
        a.imp.process(&mut l, &mut r);
        assert!(l.iter().chain(&r).all(|x| x.is_finite()));
        let st = a.imp.state();
        a.imp.set_state(&st);
    }

    #[test]
    fn vst2_reload_20_times() {
        if no_fixtures() {
            return;
        }
        for _ in 0..20 {
            let a = load(&zam("ZamComp-vst.so")).expect("load");
            a.imp.prepare(48000.0, 128);
            let (mut l, mut r) = (vec![0.1f32; 128], vec![0.1f32; 128]);
            a.imp.process(&mut l, &mut r);
            drop(a);
        }
    }
}

/// Editor tests. They need a private X server: run with `DISPLAY=:95` (Xvfb),
/// `WAYLAND_DISPLAY` unset, `LIBGL_ALWAYS_SOFTWARE=1`, `-- --ignored --test-threads=1`.
#[cfg(all(test, target_os = "linux"))]
mod editor_tests {
    use super::*;
    use std::time::{Duration, Instant};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, MapState, Window};
    use x11rb::rust_connection::RustConnection;

    const FIX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/plugins");

    impl Vst2 {
        fn editor_xid(&self) -> Option<u32> {
            self.on_plugin(|me| me.editor.lock().as_ref().map(|e| editor::xid(e.win)))
        }
        fn rect_now(&self) -> (u32, u32) {
            self.on_plugin(|me| me.editor_rect())
        }
    }

    fn wait_until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(secs) {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// Top-level windows (children of the root) named `name` that are mapped.
    fn mapped_named(c: &RustConnection, root: Window, name: &str) -> Vec<Window> {
        let tree = c.query_tree(root).unwrap().reply().unwrap();
        tree.children
            .into_iter()
            .filter(|&w| {
                let p = c
                    .get_property(false, w, AtomEnum::WM_NAME, AtomEnum::ANY, 0, 1024)
                    .ok()
                    .and_then(|r| r.reply().ok());
                let a = c.get_window_attributes(w).ok().and_then(|r| r.reply().ok());
                p.is_some_and(|p| p.value == name.as_bytes()) && a.is_some_and(|a| a.map_state == MapState::VIEWABLE)
            })
            .collect()
    }

    fn exists(c: &RustConnection, w: Window) -> bool {
        c.get_geometry(w).ok().and_then(|r| r.reply().ok()).is_some()
    }

    fn process_ok(dev: &dyn Processor) -> bool {
        let (mut l, mut r) = (vec![0.05f32; 256], vec![0.05f32; 256]);
        dev.process(&mut l, &mut r);
        l.iter().chain(&r).all(|x| x.is_finite())
    }

    fn check_plugin(path: &str) {
        if super::tests::no_fixtures() {
            return;
        }
        let (c, screen) = RustConnection::connect(None).expect("needs DISPLAY (Xvfb)");
        let root = c.setup().roots[screen].root;
        let a = load(path).expect("load");
        a.imp.prepare(48000.0, 256);
        let v = a.imp.as_any().downcast_ref::<Vst2>().unwrap();
        assert!(a.imp.has_editor());
        assert!(!a.imp.editor_open());

        a.imp.open_editor();
        assert!(a.imp.editor_open());
        let xid = v.editor_xid().expect("editor window");
        assert!(
            wait_until(5, || mapped_named(&c, root, &a.name) == vec![xid]),
            "window not mapped"
        );
        let rect = v.rect_now();
        let geo = || {
            c.get_geometry(xid)
                .unwrap()
                .reply()
                .map(|g| (g.width as u32, g.height as u32))
                .unwrap()
        };
        assert!(wait_until(5, || geo() == rect), "size {:?} != rect {rect:?}", geo());
        assert!(
            wait_until(5, || !c.query_tree(xid).unwrap().reply().unwrap().children.is_empty()),
            "no plugin child window"
        );

        // Re-open raises, no second window.
        a.imp.open_editor();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(mapped_named(&c, root, &a.name), vec![xid]);
        assert_eq!(v.editor_xid(), Some(xid));

        // 2 s of idle while another thread processes audio.
        std::thread::scope(|s| {
            let dev: &dyn Processor = &*a.imp;
            let t = s.spawn(move || {
                let t0 = Instant::now();
                let mut n = 0;
                while t0.elapsed() < Duration::from_secs(2) {
                    assert!(process_ok(dev));
                    n += 1;
                    std::thread::sleep(Duration::from_millis(5));
                }
                n
            });
            assert!(t.join().unwrap() > 50);
        });

        // WM_DELETE_WINDOW closes it.
        let atom = |n: &str| c.intern_atom(false, n.as_bytes()).unwrap().reply().unwrap().atom;
        let (proto, del) = (atom("WM_PROTOCOLS"), atom("WM_DELETE_WINDOW"));
        let ev = ClientMessageEvent::new(32, xid, proto, [del, 0, 0, 0, 0]);
        c.send_event(false, xid, EventMask::NO_EVENT, ev).unwrap();
        c.flush().unwrap();
        assert!(
            wait_until(5, || !a.imp.editor_open()),
            "WM_DELETE_WINDOW did not close the editor"
        );
        assert!(wait_until(5, || !exists(&c, xid)), "window still exists");
        assert!(process_ok(&*a.imp));

        // Open, close, open again.
        a.imp.open_editor();
        let x2 = v.editor_xid().expect("second window");
        assert!(wait_until(5, || mapped_named(&c, root, &a.name) == vec![x2]));
        a.imp.close_editor();
        assert!(!a.imp.editor_open());
        assert!(wait_until(5, || !exists(&c, x2)));
        a.imp.close_editor();
        a.imp.open_editor();
        let x3 = v.editor_xid().expect("third window");
        assert!(wait_until(5, || mapped_named(&c, root, &a.name) == vec![x3]));
        std::thread::sleep(Duration::from_millis(300));

        // Dropping the device with the editor open closes the window.
        drop(a);
        assert!(wait_until(5, || !exists(&c, x3)), "window survived the device");
    }

    #[test]
    #[ignore]
    fn vst2_editor_wolf_shaper() {
        check_plugin(&format!("{FIX}/wolf-shaper/lib/vst/wolf-shaper-vst.so"));
    }

    #[test]
    #[ignore]
    fn vst2_editor_zamcomp() {
        check_plugin(&format!("{FIX}/zam-plugins/lib/vst/ZamComp-vst.so"));
    }

    /// Run without DISPLAY (the normal test run): opening does nothing.
    #[test]
    fn vst2_editor_without_display() {
        if super::tests::no_fixtures() {
            return;
        }
        if std::env::var_os("DISPLAY").is_some() {
            return;
        }
        let a = load(&format!("{FIX}/zam-plugins/lib/vst/ZamComp-vst.so")).expect("load");
        assert!(a.imp.has_editor());
        a.imp.open_editor();
        assert!(!a.imp.editor_open());
        a.imp.close_editor();
        assert!(process_ok(&*a.imp));
    }
}
