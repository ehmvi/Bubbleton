//! Host-side VST3 objects: IHostApplication, IComponentHandler, IBStream (memory),
//! IParameterChanges / IParamValueQueue, IEventList, IAttributeList, IMessage, IPlugFrame
//! with IRunLoop. Spec: `plugins-vst3` section 2.11 and
//! `linux-platform` section 2. Used only by `plugin::vst3`.
//!
//! Every object answers `queryInterface` for FUnknown and its own interface only, and is
//! reference counted by `ComWrapper`. Result codes come from the `vst3` crate.
//! Linux addition (spec 2.16): the host contexts (`HostApp`) and the editor frame (`Frame`)
//! also answer IRunLoop, backed by the plugin thread's fd and timer loop.
use super::editor::{self, WinId};
use super::host_thread;
#[cfg(target_os = "linux")]
use super::host_thread::Token;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use vst3::ComRef;
use vst3::Steinberg::IBStream_::IStreamSeekMode_::{kIBSeekCur, kIBSeekEnd, kIBSeekSet};
#[cfg(target_os = "linux")]
use vst3::Steinberg::Linux::{
    FileDescriptor, IEventHandler, IEventHandlerTrait, IRunLoop, IRunLoopTrait, ITimerHandler, ITimerHandlerTrait,
    TimerInterval,
};
use vst3::Steinberg::Vst::{
    Event, IAttributeList, IAttributeListTrait, IComponentHandler, IComponentHandlerTrait, IEventList, IEventListTrait,
    IHostApplication, IHostApplicationTrait, IMessage, IMessageTrait, IParamValueQueue, IParamValueQueueTrait,
    IParameterChanges, IParameterChangesTrait, ParamID, ParamValue, String128, TChar,
};
use vst3::Steinberg::{
    FIDString, IBStream, IBStreamTrait, TUID, int32, int64, kInvalidArgument, kNoInterface, kResultFalse, kResultOk,
    tresult, uint32,
};
use vst3::Steinberg::{IPlugFrame, IPlugFrameTrait, IPlugView, IPlugViewTrait, ViewRect};
use vst3::{Class, ComWrapper, Interface};

/// Name the host gives plugins (IHostApplication::getName).
pub const HOST_NAME: &str = "Bubbleton";

/// Number of parameter queues per block; changes to further ids in one block are dropped.
pub const MAX_QUEUES: usize = 128;
/// Number of event slots per block.
pub const MAX_EVENTS: usize = 256;

fn tuid_is(cid: *const TUID, iid: &[u8; 16]) -> bool {
    if cid.is_null() {
        return false;
    }
    // SAFETY: a TUID is 16 bytes; the caller passes a valid pointer or null.
    let bytes = unsafe { &*(cid as *const [u8; 16]) };
    bytes == iid
}

// ---------------------------------------------------------------------------------------------
// IHostApplication

/// The host context given to `initialize` and `IPluginFactory3::setHostContext`. Its
/// IRunLoop registrations are removed by the owner (`run_loop.close()`) before the plugin or
/// module goes away.
pub struct HostApp {
    #[cfg(target_os = "linux")]
    pub run_loop: RunLoopCore,
}

impl Class for HostApp {
    #[cfg(target_os = "linux")]
    type Interfaces = (IHostApplication, IRunLoop);
    #[cfg(target_os = "macos")]
    type Interfaces = (IHostApplication,);
}

impl HostApp {
    /// Remove outstanding Linux run-loop registrations before unloading the plugin.
    pub fn close(&self) {
        #[cfg(target_os = "linux")]
        self.run_loop.close();
    }

    pub fn new() -> ComWrapper<HostApp> {
        ComWrapper::new(HostApp {
            #[cfg(target_os = "linux")]
            run_loop: RunLoopCore::new(),
        })
    }
}

#[cfg(target_os = "linux")]
impl IRunLoopTrait for HostApp {
    unsafe fn registerEventHandler(&self, handler: *mut IEventHandler, fd: FileDescriptor) -> tresult {
        self.run_loop.add_fd(handler, fd)
    }
    unsafe fn unregisterEventHandler(&self, handler: *mut IEventHandler) -> tresult {
        self.run_loop.remove_handler(handler as usize, false)
    }
    unsafe fn registerTimer(&self, handler: *mut ITimerHandler, ms: TimerInterval) -> tresult {
        self.run_loop.add_timer(handler, ms)
    }
    unsafe fn unregisterTimer(&self, handler: *mut ITimerHandler) -> tresult {
        self.run_loop.remove_handler(handler as usize, true)
    }
}

// ---------------------------------------------------------------------------------------------
// IRunLoop

/// Runs `f` on the plugin thread: in place when already there, else through `call`.
fn on_plugin_thread<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    if host_thread::is_plugin_thread() {
        f()
    } else {
        host_thread::call(f)
    }
}

/// Longest IRunLoop timer interval, one day; longer requests run at this interval.
#[cfg(target_os = "linux")]
const MAX_TIMER_MS: u64 = 24 * 3600 * 1000;

#[cfg(target_os = "linux")]
struct Reg {
    /// The handler pointer as the plugin gave it; identifies it for unregistering.
    handler: usize,
    timer: bool,
    fd: FileDescriptor,
    token: Token,
}

/// The registrations made through one IRunLoop object. The fd watches and timers live in
/// `host_thread`; each callback owns a reference on its handler, so a handler stays alive
/// while registered and is released when its entry is removed.
#[cfg(target_os = "linux")]
pub struct RunLoopCore {
    regs: Mutex<Vec<Reg>>,
    /// Callbacks run so far (fd and timer), for tests and diagnostics.
    fired: Arc<AtomicU64>,
    /// Set by `close`: later registrations are refused.
    closed: AtomicBool,
}

#[cfg(target_os = "linux")]
impl Default for RunLoopCore {
    fn default() -> Self {
        RunLoopCore {
            regs: Mutex::new(Vec::new()),
            fired: Arc::new(AtomicU64::new(0)),
            closed: AtomicBool::new(false),
        }
    }
}

#[cfg(target_os = "linux")]
impl RunLoopCore {
    pub fn new() -> RunLoopCore {
        RunLoopCore::default()
    }

    /// Number of live registrations (fd watches and timers).
    pub fn len(&self) -> usize {
        self.regs.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of fd and timer callbacks run so far.
    pub fn fired(&self) -> u64 {
        self.fired.load(Ordering::Relaxed)
    }

    /// Runs `f(self)` on the plugin thread. Off that thread the call waits for the plugin
    /// thread, so `self` outlives the job.
    fn here<R: Send + 'static>(&self, f: impl FnOnce(&RunLoopCore) -> R + Send + 'static) -> R {
        let me = self as *const RunLoopCore as usize;
        // SAFETY: `on_plugin_thread` returns only after `f` ran, while `self` is borrowed.
        on_plugin_thread(move || f(unsafe { &*(me as *const RunLoopCore) }))
    }

    pub fn add_fd(&self, handler: *mut IEventHandler, fd: FileDescriptor) -> tresult {
        let h = handler as usize;
        self.here(move |rl| {
            // SAFETY: a handler pointer from the plugin, or null.
            let Some(h) = (unsafe { ComRef::from_raw(h as *mut IEventHandler) }) else {
                return kInvalidArgument;
            };
            if rl.closed.load(Ordering::Relaxed) {
                return kResultFalse;
            }
            if rl
                .regs
                .lock()
                .iter()
                .any(|r| !r.timer && r.handler == h.as_ptr() as usize && r.fd == fd)
            {
                return kInvalidArgument;
            }
            let (hp, fired) = (h.to_com_ptr(), rl.fired.clone());
            let token = host_thread::add_fd(
                fd,
                Box::new(move |fd| {
                    fired.fetch_add(1, Ordering::Relaxed);
                    // SAFETY: the callback holds a reference on the handler.
                    unsafe { hp.onFDIsSet(fd) }
                }),
            );
            rl.regs.lock().push(Reg {
                handler: h.as_ptr() as usize,
                timer: false,
                fd,
                token,
            });
            kResultOk
        })
    }

    pub fn add_timer(&self, handler: *mut ITimerHandler, ms: TimerInterval) -> tresult {
        let h = handler as usize;
        self.here(move |rl| {
            // SAFETY: a handler pointer from the plugin, or null.
            let Some(h) = (unsafe { ComRef::from_raw(h as *mut ITimerHandler) }) else {
                return kInvalidArgument;
            };
            if rl.closed.load(Ordering::Relaxed) {
                return kResultFalse;
            }
            let (hp, fired) = (h.to_com_ptr(), rl.fired.clone());
            let token = host_thread::add_timer(
                // Any interval the plugin asks for must leave `Instant + interval` in range.
                ms.min(MAX_TIMER_MS),
                Box::new(move || {
                    fired.fetch_add(1, Ordering::Relaxed);
                    // SAFETY: the callback holds a reference on the handler.
                    unsafe { hp.onTimer() }
                }),
            );
            rl.regs.lock().push(Reg {
                handler: h.as_ptr() as usize,
                timer: true,
                fd: -1,
                token,
            });
            kResultOk
        })
    }

    /// Removes every fd watch (`timer` false) or every timer (`timer` true) of a handler.
    pub fn remove_handler(&self, handler: usize, timer: bool) -> tresult {
        self.here(move |rl| {
            let tokens = rl.take(|r| r.handler == handler && r.timer == timer);
            if tokens.is_empty() {
                return kResultFalse;
            }
            // Outside our lock: dropping a callback releases the handler, whose destructor
            // may call back into this run loop.
            tokens.into_iter().for_each(host_thread::remove);
            kResultOk
        })
    }

    /// Removes every registration and refuses new ones. Called when the frame's editor
    /// closes and before the plugin or module that owns the context is unloaded.
    pub fn close(&self) {
        self.here(|rl| {
            rl.closed.store(true, Ordering::Relaxed);
            rl.take(|_| true).into_iter().for_each(host_thread::remove);
        })
    }

    fn take(&self, pick: impl Fn(&Reg) -> bool) -> Vec<Token> {
        let mut regs = self.regs.lock();
        let mut out = Vec::new();
        regs.retain(|r| {
            if pick(r) {
                out.push(r.token);
                false
            } else {
                true
            }
        });
        out
    }
}

// ---------------------------------------------------------------------------------------------
// IPlugFrame

/// The window size for a view rect from the plugin: each side at least 1 and at most
/// `i32::MAX`, whatever the corners (an inverted or huge rect cannot overflow).
pub fn view_size(rect: &ViewRect) -> (u32, u32) {
    let side = |lo: i32, hi: i32| (i64::from(hi) - i64::from(lo)).clamp(1, i64::from(i32::MAX)) as u32;
    (side(rect.left, rect.right), side(rect.top, rect.bottom))
}

/// The frame of one editor view: resizes its window and answers IRunLoop for the view.
pub struct Frame {
    #[cfg(target_os = "linux")]
    pub run_loop: RunLoopCore,
    /// The editor window, 0 until it is created.
    win: AtomicU64,
    /// A size the view asked for before the window existed.
    pending: Mutex<Option<(u32, u32)>>,
}

impl Class for Frame {
    #[cfg(target_os = "linux")]
    type Interfaces = (IPlugFrame, IRunLoop);
    #[cfg(target_os = "macos")]
    type Interfaces = (IPlugFrame,);
}

impl Frame {
    /// Remove outstanding Linux run-loop registrations before unloading the plugin.
    pub fn close(&self) {
        #[cfg(target_os = "linux")]
        self.run_loop.close();
    }

    pub fn new() -> ComWrapper<Frame> {
        ComWrapper::new(Frame {
            #[cfg(target_os = "linux")]
            run_loop: RunLoopCore::new(),
            win: AtomicU64::new(0),
            pending: Mutex::new(None),
        })
    }

    pub fn set_win(&self, win: WinId) {
        self.win.store(win, Ordering::Relaxed);
    }

    /// The size asked for through `resizeView` before the window existed, if any.
    pub fn take_pending(&self) -> Option<(u32, u32)> {
        self.pending.lock().take()
    }

    /// Plugin thread. Spec 2.11: resize the window to the rect, then `view.onSize(rect)`.
    /// No lock is held while the view runs, so it may call back in.
    fn resize_here(&self, view: *mut IPlugView, mut rect: ViewRect) -> tresult {
        let (w, h) = view_size(&rect);
        match self.win.load(Ordering::Relaxed) {
            0 => *self.pending.lock() = Some((w, h)),
            win => editor::resize(win, w, h),
        }
        // SAFETY: a view pointer from the plugin, or null.
        if let Some(v) = unsafe { ComRef::from_raw(view) } {
            unsafe { v.onSize(&mut rect) };
        }
        kResultOk
    }
}

impl IPlugFrameTrait for Frame {
    unsafe fn resizeView(&self, view: *mut IPlugView, new_size: *mut ViewRect) -> tresult {
        if new_size.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: valid rect pointer from the plugin.
        let rect = unsafe { *new_size };
        let (me, view) = (self as *const Frame as usize, view as usize);
        // SAFETY: `on_plugin_thread` returns only after the job ran, while `self` and the
        // caller's view are alive.
        on_plugin_thread(move || unsafe { (*(me as *const Frame)).resize_here(view as *mut IPlugView, rect) })
    }
}

#[cfg(target_os = "linux")]
impl IRunLoopTrait for Frame {
    unsafe fn registerEventHandler(&self, handler: *mut IEventHandler, fd: FileDescriptor) -> tresult {
        self.run_loop.add_fd(handler, fd)
    }
    unsafe fn unregisterEventHandler(&self, handler: *mut IEventHandler) -> tresult {
        self.run_loop.remove_handler(handler as usize, false)
    }
    unsafe fn registerTimer(&self, handler: *mut ITimerHandler, ms: TimerInterval) -> tresult {
        self.run_loop.add_timer(handler, ms)
    }
    unsafe fn unregisterTimer(&self, handler: *mut ITimerHandler) -> tresult {
        self.run_loop.remove_handler(handler as usize, true)
    }
}

impl IHostApplicationTrait for HostApp {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        if name.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: the plugin passes a String128 buffer.
        let buf = unsafe { &mut *name };
        let mut n = 0;
        for (dst, src) in buf.iter_mut().zip(HOST_NAME.encode_utf16()) {
            *dst = src as TChar;
            n += 1;
        }
        buf[n.min(buf.len() - 1)] = 0;
        kResultOk
    }

    unsafe fn createInstance(&self, cid: *mut TUID, _iid: *mut TUID, obj: *mut *mut c_void) -> tresult {
        if obj.is_null() {
            return kInvalidArgument;
        }
        // Only the class id decides, as in the original.
        let made = if tuid_is(cid, &IAttributeList::IID) {
            AttributeList::new()
                .to_com_ptr::<IAttributeList>()
                .map(|p| p.into_raw() as *mut c_void)
        } else if tuid_is(cid, &IMessage::IID) {
            Message::new()
                .to_com_ptr::<IMessage>()
                .map(|p| p.into_raw() as *mut c_void)
        } else {
            None
        };
        // SAFETY: `obj` is a valid out pointer.
        unsafe {
            match made {
                Some(p) => {
                    *obj = p;
                    kResultOk
                }
                None => {
                    *obj = std::ptr::null_mut();
                    kNoInterface
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// IComponentHandler

/// Parameter edits made by the plugin's editor, waiting for the next `process` call (or the
/// flush before `getState`). One entry per parameter, latest value: see [`push_edit`].
pub type EditQueue = Arc<Mutex<Vec<(ParamID, ParamValue)>>>;

/// Most distinct parameters an [`EditQueue`] holds; edits of further parameters are dropped
/// until the queue is drained. Keeps the queue bounded while nothing processes.
pub const MAX_EDITS: usize = 1024;

/// Queues an edit: replaces the queued value of the same parameter (a process call carries one
/// value per parameter anyway), or appends while there is room.
pub fn push_edit(q: &mut Vec<(ParamID, ParamValue)>, id: ParamID, value: ParamValue) {
    if let Some(e) = q.iter_mut().find(|(i, _)| *i == id) {
        e.1 = value;
    } else if q.len() < MAX_EDITS {
        q.push((id, value));
    }
}

pub struct ComponentHandler {
    pub edits: EditQueue,
    pub edited: AtomicBool,
}

impl Class for ComponentHandler {
    type Interfaces = (IComponentHandler,);
}

impl ComponentHandler {
    pub fn new(edits: EditQueue) -> ComWrapper<ComponentHandler> {
        ComWrapper::new(ComponentHandler {
            edits,
            edited: AtomicBool::new(false),
        })
    }
}

impl IComponentHandlerTrait for ComponentHandler {
    unsafe fn beginEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }

    unsafe fn performEdit(&self, id: ParamID, value: ParamValue) -> tresult {
        push_edit(&mut self.edits.lock(), id, value);
        self.edited.store(true, Ordering::Release);
        crate::plugin::vst3::PLUGIN_EDITED.store(true, Ordering::Relaxed);
        kResultOk
    }

    unsafe fn endEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }

    /// Answered and ignored: no state reload, no bus or latency rescan (spec 2.11).
    unsafe fn restartComponent(&self, _flags: int32) -> tresult {
        kResultOk
    }
}

// ---------------------------------------------------------------------------------------------
// IBStream

/// Largest size a [`MemStream`] grows to through `write`: far above any real plugin state,
/// small enough to allocate, and within the `u32` length prefix of the saved state.
pub const MAX_STREAM: usize = 256 << 20;

/// A growable memory stream, at most [`MAX_STREAM`] bytes once written to.
pub struct MemStream {
    inner: Mutex<(Vec<u8>, i64)>,
}

impl Class for MemStream {
    type Interfaces = (IBStream,);
}

impl MemStream {
    /// An empty stream at position 0.
    pub fn new() -> ComWrapper<MemStream> {
        Self::from_bytes(Vec::new())
    }
    /// A stream over `bytes`, at position 0.
    pub fn from_bytes(bytes: Vec<u8>) -> ComWrapper<MemStream> {
        ComWrapper::new(MemStream {
            inner: Mutex::new((bytes, 0)),
        })
    }
    pub fn bytes(&self) -> Vec<u8> {
        self.inner.lock().0.clone()
    }
    pub fn rewind(&self) {
        self.inner.lock().1 = 0;
    }
}

impl IBStreamTrait for MemStream {
    unsafe fn read(&self, buffer: *mut c_void, n: int32, got: *mut int32) -> tresult {
        let mut g = self.inner.lock();
        let (data, pos) = &mut *g;
        let start = (*pos).clamp(0, data.len() as i64) as usize;
        let count = if n <= 0 || buffer.is_null() {
            0
        } else {
            (n as usize).min(data.len() - start)
        };
        if count > 0 {
            // SAFETY: the plugin gives a buffer of at least `n` bytes.
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr().add(start), buffer as *mut u8, count) };
        }
        *pos += count as i64;
        if !got.is_null() {
            // SAFETY: valid out pointer or null.
            unsafe { *got = count as int32 };
        }
        kResultOk
    }

    unsafe fn write(&self, buffer: *mut c_void, n: int32, done: *mut int32) -> tresult {
        let mut g = self.inner.lock();
        let (data, pos) = &mut *g;
        let count = if n <= 0 || buffer.is_null() { 0 } else { n as usize };
        // The position is wherever the plugin seeked: a write that would end past the cap is
        // refused whole, so the stream never grows beyond `MAX_STREAM`.
        let end = (*pos)
            .max(0)
            .checked_add(count as i64)
            .filter(|&e| e <= MAX_STREAM as i64);
        let written = match end {
            Some(end) if count > 0 => {
                let (start, end) = (end as usize - count, end as usize);
                if data.len() < end {
                    data.resize(end, 0);
                }
                // SAFETY: the plugin gives `n` readable bytes.
                unsafe { std::ptr::copy_nonoverlapping(buffer as *const u8, data.as_mut_ptr().add(start), count) };
                *pos = end as i64;
                count
            }
            _ => 0,
        };
        if !done.is_null() {
            // SAFETY: valid out pointer or null.
            unsafe { *done = written as int32 };
        }
        if written < count { kResultFalse } else { kResultOk }
    }

    unsafe fn seek(&self, offset: int64, mode: int32, result: *mut int64) -> tresult {
        let mut g = self.inner.lock();
        let (data, pos) = &mut *g;
        let base = match mode as u32 {
            m if m == kIBSeekSet => 0,
            m if m == kIBSeekCur => *pos,
            m if m == kIBSeekEnd => data.len() as i64,
            // Choice: an unknown mode is refused and leaves the position unchanged.
            _ => return kInvalidArgument,
        };
        *pos = base.saturating_add(offset).max(0);
        if !result.is_null() {
            // SAFETY: valid out pointer or null.
            unsafe { *result = *pos };
        }
        kResultOk
    }

    unsafe fn tell(&self, out: *mut int64) -> tresult {
        if !out.is_null() {
            // SAFETY: valid out pointer or null.
            unsafe { *out = self.inner.lock().1 };
        }
        kResultOk
    }
}

// ---------------------------------------------------------------------------------------------
// IParameterChanges / IParamValueQueue

/// One parameter queue holding exactly one point, at sample offset 0.
pub struct ParamQueue {
    id: AtomicU32,
    value: AtomicU64,
    /// Queue of an output list: `addPoint` is accepted (the value is kept, the point count
    /// stays 1).
    output: bool,
}

impl Class for ParamQueue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for ParamQueue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id.load(Ordering::Relaxed)
    }

    unsafe fn getPointCount(&self) -> int32 {
        1
    }

    unsafe fn getPoint(&self, _index: int32, offset: *mut int32, value: *mut ParamValue) -> tresult {
        // SAFETY: valid out pointers or null.
        unsafe {
            if !offset.is_null() {
                *offset = 0;
            }
            if !value.is_null() {
                *value = f64::from_bits(self.value.load(Ordering::Relaxed));
            }
        }
        kResultOk
    }

    unsafe fn addPoint(&self, _offset: int32, value: ParamValue, index: *mut int32) -> tresult {
        if !self.output {
            return kResultFalse;
        }
        self.value.store(value.to_bits(), Ordering::Relaxed);
        if !index.is_null() {
            // SAFETY: valid out pointer or null.
            unsafe { *index = 0 };
        }
        kResultOk
    }
}

/// The parameter changes of one block: a preallocated pool of [`MAX_QUEUES`] queues.
/// `clear` and `set` are called on the audio thread only and never allocate. An input list
/// refuses `addParameterData` (spec 2.11); an output list accepts it and its values are
/// thrown away.
pub struct ParamChanges {
    queues: Vec<ComWrapper<ParamQueue>>,
    used: AtomicUsize,
    output: bool,
}

impl Class for ParamChanges {
    type Interfaces = (IParameterChanges,);
}

impl ParamChanges {
    /// The input list given to `process`.
    pub fn new() -> ComWrapper<ParamChanges> {
        Self::make(false)
    }

    /// An output list. Choice (not in the original, which passes null): DPF plugins print an
    /// assertion on every block when the output list is missing or refuses queues, so a list
    /// that accepts and discards is given.
    pub fn new_output() -> ComWrapper<ParamChanges> {
        Self::make(true)
    }

    fn make(output: bool) -> ComWrapper<ParamChanges> {
        let queues = (0..MAX_QUEUES)
            .map(|_| {
                ComWrapper::new(ParamQueue {
                    id: AtomicU32::new(0),
                    value: AtomicU64::new(0),
                    output,
                })
            })
            .collect();
        ComWrapper::new(ParamChanges {
            queues,
            used: AtomicUsize::new(0),
            output,
        })
    }

    pub fn clear(&self) {
        self.used.store(0, Ordering::Relaxed);
    }

    pub fn len(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Sets the value for `id` in this block: the last value for an id wins; a new id takes the
    /// next free queue, and is dropped when all queues are used.
    pub fn set(&self, id: ParamID, value: ParamValue) {
        let used = self.len();
        let q = match self.queues[..used].iter().find(|q| q.id.load(Ordering::Relaxed) == id) {
            Some(q) => q,
            None if used < self.queues.len() => {
                let q = &self.queues[used];
                q.id.store(id, Ordering::Relaxed);
                self.used.store(used + 1, Ordering::Relaxed);
                q
            }
            None => return,
        };
        q.value.store(value.to_bits(), Ordering::Relaxed);
    }
}

impl IParameterChangesTrait for ParamChanges {
    unsafe fn getParameterCount(&self) -> int32 {
        self.len() as int32
    }

    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        if index < 0 || index as usize >= self.len() {
            return std::ptr::null_mut();
        }
        // Not add-ref'd: the list keeps ownership (SDK convention).
        self.queues[index as usize]
            .as_com_ref::<IParamValueQueue>()
            .map_or(std::ptr::null_mut(), |r| r.as_ptr())
    }

    unsafe fn addParameterData(&self, id: *const ParamID, index: *mut int32) -> *mut IParamValueQueue {
        if !self.output || id.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: valid pointers from the plugin.
        let id = unsafe { *id };
        let used = self.len();
        let i = match self.queues[..used]
            .iter()
            .position(|q| q.id.load(Ordering::Relaxed) == id)
        {
            Some(i) => i,
            None if used < self.queues.len() => {
                self.queues[used].id.store(id, Ordering::Relaxed);
                self.used.store(used + 1, Ordering::Relaxed);
                used
            }
            None => return std::ptr::null_mut(),
        };
        if !index.is_null() {
            // SAFETY: valid out pointer or null.
            unsafe { *index = i as int32 };
        }
        self.queues[i]
            .as_com_ref::<IParamValueQueue>()
            .map_or(std::ptr::null_mut(), |r| r.as_ptr())
    }
}

// ---------------------------------------------------------------------------------------------
// IEventList

/// The input events of one block, [`MAX_EVENTS`] preallocated slots. `clear` and `push` are
/// called on the audio thread only and never allocate.
pub struct EventList {
    events: Mutex<Vec<Event>>,
}

impl Class for EventList {
    type Interfaces = (IEventList,);
}

impl EventList {
    pub fn new() -> ComWrapper<EventList> {
        ComWrapper::new(EventList {
            events: Mutex::new(Vec::with_capacity(MAX_EVENTS)),
        })
    }

    pub fn clear(&self) {
        self.events.lock().clear();
    }

    pub fn len(&self) -> usize {
        self.events.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Adds an event; false when all slots are used.
    pub fn push(&self, e: Event) -> bool {
        let mut ev = self.events.lock();
        if ev.len() >= MAX_EVENTS {
            return false;
        }
        ev.push(e);
        true
    }
}

impl IEventListTrait for EventList {
    unsafe fn getEventCount(&self) -> int32 {
        self.len() as int32
    }

    unsafe fn getEvent(&self, index: int32, e: *mut Event) -> tresult {
        let ev = self.events.lock();
        match (index >= 0).then(|| ev.get(index as usize)).flatten() {
            Some(src) if !e.is_null() => {
                // SAFETY: valid out pointer.
                unsafe { *e = *src };
                kResultOk
            }
            _ => kResultFalse,
        }
    }

    unsafe fn addEvent(&self, _e: *mut Event) -> tresult {
        kResultFalse
    }
}

// ---------------------------------------------------------------------------------------------
// IAttributeList / IMessage

enum Attr {
    Int(i64),
    Float(f64),
    Str(Vec<u16>),
    Bin(Vec<u8>),
}

/// A map from C-string key to a typed value.
pub struct AttributeList {
    map: Mutex<HashMap<Vec<u8>, Attr>>,
}

impl Class for AttributeList {
    type Interfaces = (IAttributeList,);
}

impl AttributeList {
    pub fn new() -> ComWrapper<AttributeList> {
        ComWrapper::new(AttributeList {
            map: Mutex::new(HashMap::new()),
        })
    }
}

fn key(id: *const c_char) -> Option<Vec<u8>> {
    // SAFETY: the plugin passes a NUL-terminated string or null.
    (!id.is_null()).then(|| unsafe { CStr::from_ptr(id) }.to_bytes().to_vec())
}

impl AttributeList {
    fn set(&self, id: *const c_char, v: Attr) -> tresult {
        match key(id) {
            Some(k) => {
                self.map.lock().insert(k, v);
                kResultOk
            }
            None => kInvalidArgument,
        }
    }
}

impl IAttributeListTrait for AttributeList {
    unsafe fn setInt(&self, id: *const c_char, value: int64) -> tresult {
        self.set(id, Attr::Int(value))
    }

    unsafe fn getInt(&self, id: *const c_char, value: *mut int64) -> tresult {
        let Some(k) = key(id) else { return kResultFalse };
        match self.map.lock().get(&k) {
            Some(Attr::Int(v)) if !value.is_null() => {
                // SAFETY: valid out pointer.
                unsafe { *value = *v };
                kResultOk
            }
            _ => kResultFalse,
        }
    }

    unsafe fn setFloat(&self, id: *const c_char, value: f64) -> tresult {
        self.set(id, Attr::Float(value))
    }

    unsafe fn getFloat(&self, id: *const c_char, value: *mut f64) -> tresult {
        let Some(k) = key(id) else { return kResultFalse };
        match self.map.lock().get(&k) {
            Some(Attr::Float(v)) if !value.is_null() => {
                // SAFETY: valid out pointer.
                unsafe { *value = *v };
                kResultOk
            }
            _ => kResultFalse,
        }
    }

    unsafe fn setString(&self, id: *const c_char, string: *const TChar) -> tresult {
        let mut s = Vec::new();
        if !string.is_null() {
            let mut i = 0;
            // SAFETY: the plugin passes a NUL-terminated UTF-16 string.
            while unsafe { *string.add(i) } != 0 {
                s.push(unsafe { *string.add(i) });
                i += 1;
            }
        }
        self.set(id, Attr::Str(s))
    }

    unsafe fn getString(&self, id: *const c_char, string: *mut TChar, size: uint32) -> tresult {
        let Some(k) = key(id) else { return kResultFalse };
        match self.map.lock().get(&k) {
            Some(Attr::Str(s)) if size >= 2 && !string.is_null() => {
                let n = s.len().min(size as usize / 2 - 1);
                // SAFETY: the plugin gives a buffer of `size` bytes.
                unsafe {
                    std::ptr::copy_nonoverlapping(s.as_ptr(), string, n);
                    *string.add(n) = 0;
                }
                kResultOk
            }
            _ => kResultFalse,
        }
    }

    unsafe fn setBinary(&self, id: *const c_char, data: *const c_void, size: uint32) -> tresult {
        let bytes = if data.is_null() || size == 0 {
            Vec::new()
        } else if size as usize > MAX_STREAM {
            // The same bound as a state stream: a copy this large is refused, not attempted.
            return kInvalidArgument;
        } else {
            // SAFETY: the plugin gives `size` readable bytes.
            unsafe { std::slice::from_raw_parts(data as *const u8, size as usize) }.to_vec()
        };
        self.set(id, Attr::Bin(bytes))
    }

    unsafe fn getBinary(&self, id: *const c_char, data: *mut *const c_void, size: *mut uint32) -> tresult {
        let Some(k) = key(id) else { return kResultFalse };
        match self.map.lock().get(&k) {
            Some(Attr::Bin(b)) if !data.is_null() && !size.is_null() => {
                // The pointer stays valid until the key is set again or the list is released.
                // SAFETY: valid out pointers.
                unsafe {
                    *data = b.as_ptr() as *const c_void;
                    *size = b.len() as uint32;
                }
                kResultOk
            }
            _ => kResultFalse,
        }
    }
}

/// A message: an id string and an attribute list.
pub struct Message {
    id: Mutex<CString>,
    attrs: ComWrapper<AttributeList>,
}

impl Class for Message {
    type Interfaces = (IMessage,);
}

impl Message {
    pub fn new() -> ComWrapper<Message> {
        ComWrapper::new(Message {
            id: Mutex::new(CString::default()),
            attrs: AttributeList::new(),
        })
    }
}

impl IMessageTrait for Message {
    unsafe fn getMessageID(&self) -> FIDString {
        // The string lives until the next setMessageID.
        self.id.lock().as_ptr()
    }

    unsafe fn setMessageID(&self, id: FIDString) {
        let s = if id.is_null() {
            CString::default()
        } else {
            // SAFETY: NUL-terminated string from the plugin.
            unsafe { CStr::from_ptr(id) }.to_owned()
        };
        *self.id.lock() = s;
    }

    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        // Not add-ref'd: the message keeps ownership (SDK convention).
        self.attrs
            .as_com_ref::<IAttributeList>()
            .map_or(std::ptr::null_mut(), |r| r.as_ptr())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Edits coalesce per parameter and the queue stops growing at MAX_EDITS.
    #[test]
    fn vst3_host_edit_queue_bounded() {
        let mut q = Vec::new();
        push_edit(&mut q, 3, 0.1);
        push_edit(&mut q, 4, 0.2);
        push_edit(&mut q, 3, 0.7);
        assert_eq!(q, vec![(3, 0.7), (4, 0.2)]);
        for id in 0..5000 {
            push_edit(&mut q, id, 0.5);
        }
        assert_eq!(q.len(), MAX_EDITS);
        push_edit(&mut q, 9999, 1.0);
        assert!(!q.iter().any(|e| e.0 == 9999));
    }

    #[test]
    fn vst3_host_stream_rules() {
        let s = MemStream::new();
        let b = s.as_com_ref::<IBStream>().unwrap();
        unsafe {
            let mut done = 0;
            let mut data = *b"abcdef";
            assert_eq!(b.write(data.as_mut_ptr() as *mut c_void, 6, &mut done), kResultOk);
            assert_eq!(done, 6);
            let mut pos = -1;
            b.tell(&mut pos);
            assert_eq!(pos, 6);
            let mut out = [0u8; 4];
            let mut got = -1;
            assert_eq!(b.read(out.as_mut_ptr() as *mut c_void, 4, &mut got), kResultOk);
            assert_eq!(got, 0);
            let mut r = -1;
            assert_eq!(b.seek(2, kIBSeekSet as i32, &mut r), kResultOk);
            assert_eq!(r, 2);
            b.read(out.as_mut_ptr() as *mut c_void, 4, &mut got);
            assert_eq!((got, &out), (4, b"cdef"));
            b.seek(-1, kIBSeekEnd as i32, &mut r);
            assert_eq!(r, 5);
            b.read(out.as_mut_ptr() as *mut c_void, 4, &mut got);
            assert_eq!(got, 1);
            b.seek(-100, kIBSeekCur as i32, &mut r);
            assert_eq!(r, 0);
            b.read(out.as_mut_ptr() as *mut c_void, -3, &mut got);
            assert_eq!(got, 0);
            // Writing in the middle overwrites; past the end grows.
            b.seek(4, kIBSeekSet as i32, &mut r);
            let mut more = *b"XYZ";
            b.write(more.as_mut_ptr() as *mut c_void, 3, &mut done);
            assert_eq!(s.bytes(), b"abcdXYZ");
            assert_eq!(b.seek(0, 7, &mut r), kInvalidArgument);
        }
    }

    #[test]
    fn vst3_host_attribute_list_types() {
        let a = AttributeList::new();
        let l = a.as_com_ref::<IAttributeList>().unwrap();
        unsafe {
            let k = c"key".as_ptr();
            assert_eq!(l.setInt(k, 42), kResultOk);
            let mut i = 0;
            assert_eq!(l.getInt(k, &mut i), kResultOk);
            assert_eq!(i, 42);
            let mut f = 0.0;
            assert_eq!(l.getFloat(k, &mut f), kResultFalse);
            l.setFloat(k, 1.5);
            assert_eq!(l.getFloat(k, &mut f), kResultOk);
            assert_eq!(f, 1.5);
            assert_eq!(l.getInt(k, &mut i), kResultFalse);
            let s: Vec<u16> = "hello".encode_utf16().chain([0]).collect();
            l.setString(c"s".as_ptr(), s.as_ptr());
            let mut buf = [0xFFFFu16; 4];
            assert_eq!(l.getString(c"s".as_ptr(), buf.as_mut_ptr(), 8), kResultOk);
            assert_eq!(&buf, &[b'h' as u16, b'e' as u16, b'l' as u16, 0]);
            assert_eq!(l.getString(c"s".as_ptr(), buf.as_mut_ptr(), 1), kResultFalse);
            let bin = [1u8, 2, 3];
            l.setBinary(c"b".as_ptr(), bin.as_ptr() as *const c_void, 3);
            let mut p: *const c_void = std::ptr::null();
            let mut n = 0;
            assert_eq!(l.getBinary(c"b".as_ptr(), &mut p, &mut n), kResultOk);
            assert_eq!(std::slice::from_raw_parts(p as *const u8, n as usize), &bin);
            assert_eq!(l.getBinary(c"missing".as_ptr(), &mut p, &mut n), kResultFalse);
        }
    }

    #[test]
    fn vst3_host_param_queues() {
        let pc = ParamChanges::new();
        let c = pc.as_com_ref::<IParameterChanges>().unwrap();
        unsafe {
            assert_eq!(c.getParameterCount(), 0);
            assert!(c.getParameterData(0).is_null());
            pc.set(7, 0.25);
            pc.set(9, 0.5);
            pc.set(7, 0.75);
            assert_eq!(c.getParameterCount(), 2);
            let q = vst3::ComRef::from_raw(c.getParameterData(0)).unwrap();
            assert_eq!(q.getParameterId(), 7);
            assert_eq!(q.getPointCount(), 1);
            let (mut off, mut v) = (5, 0.0);
            assert_eq!(q.getPoint(3, &mut off, &mut v), kResultOk);
            assert_eq!((off, v), (0, 0.75));
            assert_eq!(q.addPoint(0, 0.1, std::ptr::null_mut()), kResultFalse);
            assert!(c.addParameterData(&7, std::ptr::null_mut()).is_null());
            assert!(c.getParameterData(2).is_null());
            assert!(c.getParameterData(-1).is_null());
            for id in 100..300 {
                pc.set(id, 0.0);
            }
            assert_eq!(c.getParameterCount(), MAX_QUEUES as i32);
            pc.clear();
            assert_eq!(c.getParameterCount(), 0);

            let out = ParamChanges::new_output();
            let o = out.as_com_ref::<IParameterChanges>().unwrap();
            let mut idx = -1;
            let q = vst3::ComRef::from_raw(o.addParameterData(&11, &mut idx)).unwrap();
            assert_eq!(idx, 0);
            assert_eq!(q.addPoint(5, 0.3, &mut idx), kResultOk);
            assert_eq!(o.addParameterData(&11, &mut idx), q.as_ptr());
            assert_eq!(o.getParameterCount(), 1);
            out.clear();
            assert_eq!(o.getParameterCount(), 0);
        }
    }

    #[test]
    fn vst3_host_event_list_and_host_app() {
        let el = EventList::new();
        let l = el.as_com_ref::<IEventList>().unwrap();
        let e: Event = unsafe { std::mem::zeroed() };
        for _ in 0..MAX_EVENTS {
            assert!(el.push(e));
        }
        assert!(!el.push(e));
        unsafe {
            assert_eq!(l.getEventCount(), MAX_EVENTS as i32);
            let mut out: Event = std::mem::zeroed();
            assert_eq!(l.getEvent(0, &mut out), kResultOk);
            assert_eq!(l.getEvent(MAX_EVENTS as i32, &mut out), kResultFalse);
            assert_eq!(l.addEvent(&mut out), kResultFalse);
        }

        let h = HostApp::new();
        let a = h.as_com_ref::<IHostApplication>().unwrap();
        unsafe {
            let mut name: String128 = [0; 128];
            assert_eq!(a.getName(&mut name), kResultOk);
            assert_eq!(String::from_utf16_lossy(&name[..10]), "Bubbleton\0");
            let mut cid: TUID = std::mem::transmute(IMessage::IID);
            let mut obj = std::ptr::null_mut();
            assert_eq!(a.createInstance(&mut cid, &mut cid, &mut obj), kResultOk);
            let m = vst3::ComPtr::from_raw(obj as *mut IMessage).unwrap();
            assert_eq!(CStr::from_ptr(m.getMessageID()).to_bytes(), b"");
            m.setMessageID(c"hi".as_ptr());
            assert_eq!(CStr::from_ptr(m.getMessageID()).to_bytes(), b"hi");
            let attrs = vst3::ComRef::from_raw(m.getAttributes()).unwrap();
            attrs.setInt(c"x".as_ptr(), 1);
            let mut cid: TUID = std::mem::transmute(IBStream::IID);
            assert_eq!(a.createInstance(&mut cid, &mut cid, &mut obj), kNoInterface);
            assert!(obj.is_null());
        }
    }

    #[cfg(target_os = "linux")]
    struct TestHandler {
        fd_hits: Arc<AtomicU64>,
        timer_hits: Arc<AtomicU64>,
        dropped: Arc<AtomicBool>,
    }

    #[cfg(target_os = "linux")]
    impl Class for TestHandler {
        type Interfaces = (IEventHandler, ITimerHandler);
    }

    #[cfg(target_os = "linux")]
    impl IEventHandlerTrait for TestHandler {
        unsafe fn onFDIsSet(&self, fd: FileDescriptor) {
            let mut v = 0u64;
            // Drain the eventfd, the watch is level-triggered.
            unsafe { libc::read(fd, &mut v as *mut u64 as *mut c_void, 8) };
            self.fd_hits.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[cfg(target_os = "linux")]
    impl ITimerHandlerTrait for TestHandler {
        unsafe fn onTimer(&self) {
            self.timer_hits.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for TestHandler {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    #[cfg(target_os = "linux")]
    fn wait_until(f: impl Fn() -> bool) -> bool {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        f()
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn vst3_host_run_loop_bookkeeping() {
        let (fd_hits, timer_hits, dropped) = (
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let h = ComWrapper::new(TestHandler {
            fd_hits: fd_hits.clone(),
            timer_hits: timer_hits.clone(),
            dropped: dropped.clone(),
        });
        let eh = h.as_com_ref::<IEventHandler>().unwrap().as_ptr();
        let th = h.as_com_ref::<ITimerHandler>().unwrap().as_ptr();
        let (e1, e2) = unsafe {
            (
                libc::eventfd(0, libc::EFD_NONBLOCK),
                libc::eventfd(0, libc::EFD_NONBLOCK),
            )
        };
        assert!(e1 >= 0 && e2 >= 0);

        // Called from this (non-plugin) thread: forwarded to the plugin thread.
        let rl = RunLoopCore::new();
        assert_eq!(rl.add_fd(std::ptr::null_mut(), e1), kInvalidArgument);
        assert_eq!(rl.add_fd(eh, e1), kResultOk);
        assert_eq!(rl.add_fd(eh, e1), kInvalidArgument, "same handler and fd twice");
        assert_eq!(rl.add_fd(eh, e2), kResultOk, "one handler, several fds");
        assert_eq!(rl.add_timer(th, 5), kResultOk);
        assert_eq!(rl.len(), 3);
        drop(h);
        assert!(!dropped.load(Ordering::SeqCst), "registrations keep the handler alive");

        let one = 1u64;
        unsafe { libc::write(e2, &one as *const u64 as *const c_void, 8) };
        assert!(wait_until(|| fd_hits.load(Ordering::SeqCst) >= 1), "fd callback ran");
        assert!(
            wait_until(|| timer_hits.load(Ordering::SeqCst) >= 2),
            "timer callback ran"
        );
        assert!(rl.fired() >= 3);

        assert_eq!(
            rl.remove_handler(eh as usize, false),
            kResultOk,
            "removes both fd watches"
        );
        assert_eq!(rl.len(), 1);
        assert_eq!(rl.remove_handler(eh as usize, false), kResultFalse);
        let hits = fd_hits.load(Ordering::SeqCst);
        unsafe { libc::write(e1, &one as *const u64 as *const c_void, 8) };
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(fd_hits.load(Ordering::SeqCst), hits, "no callback after unregister");
        assert!(!dropped.load(Ordering::SeqCst), "the timer still holds it");

        rl.close();
        assert_eq!(rl.len(), 0);
        assert!(dropped.load(Ordering::SeqCst), "released once nothing is registered");
        let t = timer_hits.load(Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(timer_hits.load(Ordering::SeqCst), t, "no timer after close");
        unsafe {
            libc::close(e1);
            libc::close(e2);
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn vst3_host_run_loop_refused_after_close_and_queried_from_contexts() {
        let h = HostApp::new();
        // IRunLoop is reachable from the host context and from a frame.
        let ctx = h.to_com_ptr::<IHostApplication>().unwrap();
        assert!(ctx.cast::<IRunLoop>().is_some());
        let f = Frame::new();
        let fp = f.to_com_ptr::<IPlugFrame>().unwrap();
        assert!(fp.cast::<IRunLoop>().is_some());

        let dropped = Arc::new(AtomicBool::new(false));
        let th = ComWrapper::new(TestHandler {
            fd_hits: Arc::new(AtomicU64::new(0)),
            timer_hits: Arc::new(AtomicU64::new(0)),
            dropped: dropped.clone(),
        });
        let rl = fp.cast::<IRunLoop>().unwrap();
        let tp = th.as_com_ref::<ITimerHandler>().unwrap().as_ptr();
        unsafe {
            assert_eq!(rl.registerTimer(tp, 10), kResultOk);
            assert_eq!(f.run_loop.len(), 1);
            assert_eq!(rl.unregisterTimer(tp), kResultOk);
            assert_eq!(rl.unregisterTimer(tp), kResultFalse);
            assert_eq!(rl.registerTimer(tp, 10), kResultOk);
        }
        f.run_loop.close();
        unsafe { assert_eq!(rl.registerTimer(tp, 10), kResultFalse) };
        drop(th);
        assert!(dropped.load(Ordering::SeqCst));

        // A resize before the window exists is remembered for the window.
        let mut r = ViewRect {
            left: 0,
            top: 0,
            right: 300,
            bottom: 200,
        };
        unsafe { assert_eq!(fp.resizeView(std::ptr::null_mut(), &mut r), kResultOk) };
        assert_eq!(f.take_pending(), Some((300, 200)));
        assert_eq!(f.take_pending(), None);
    }

    /// Positions and sizes a plugin can pass never panic or grow the stream past MAX_STREAM.
    #[test]
    fn vst3_host_stream_write_far_past_the_end() {
        let s = MemStream::new();
        let m: &MemStream = &s;
        unsafe {
            let mut r = 0;
            assert_eq!(m.seek(i64::MAX, kIBSeekSet as i32, &mut r), kResultOk);
            let mut byte = 7u8;
            let mut done = -1;
            let _ = m.write((&mut byte as *mut u8).cast(), 1, &mut done);
            assert_eq!(done, 0);
        }
        assert!(s.bytes().is_empty());
        unsafe {
            let (mut r, mut got, mut done) = (0, -1, -1);
            let mut buf = [0u8; 4];
            // Reading far past the end gives nothing and keeps the position.
            assert_eq!(m.read(buf.as_mut_ptr().cast(), 4, &mut got), kResultOk);
            assert_eq!(got, 0);
            m.tell(&mut r);
            assert_eq!(r, i64::MAX);
            // Relative seeks saturate instead of overflowing, both ways.
            assert_eq!(m.seek(i64::MAX, kIBSeekCur as i32, &mut r), kResultOk);
            assert_eq!(r, i64::MAX);
            assert_eq!(m.seek(i64::MIN, kIBSeekEnd as i32, &mut r), kResultOk);
            assert_eq!(r, 0);
            // A write ending exactly at the cap is taken, one byte beyond is refused whole.
            m.seek(MAX_STREAM as i64 - 1, kIBSeekSet as i32, &mut r);
            assert_eq!(m.write(buf.as_mut_ptr().cast(), 2, &mut done), kResultFalse);
            assert_eq!(done, 0);
            assert!(s.bytes().is_empty());
            assert_eq!(m.write(buf.as_mut_ptr().cast(), 1, &mut done), kResultOk);
            assert_eq!(done, 1);
            assert_eq!(s.bytes().len(), MAX_STREAM);
            assert_eq!(m.write(buf.as_mut_ptr().cast(), i32::MAX, &mut done), kResultFalse);
            assert_eq!(done, 0);
        }
    }

    /// Any rect a view asks for gives a positive size without overflowing.
    #[test]
    fn vst3_host_resize_view_extreme_rect() {
        // resizeView runs on the plugin thread, which a test cannot reach on macOS: there it
        // is the process's main thread, and the test harness keeps that for itself.
        if cfg!(target_os = "linux") {
            let f = Frame::new();
            let mut r = ViewRect {
                left: -10,
                top: i32::MIN,
                right: i32::MAX,
                bottom: 10,
            };
            unsafe {
                assert_eq!(
                    IPlugFrameTrait::resizeView(&*f, std::ptr::null_mut(), &mut r),
                    kResultOk
                )
            };
            let (w, h) = f.take_pending().expect("pending size");
            assert!(w >= 1 && h >= 1);
        }
        let rect = |left, top, right, bottom| ViewRect {
            left,
            top,
            right,
            bottom,
        };
        let max = i32::MAX as u32;
        assert_eq!(view_size(&rect(-10, i32::MIN, i32::MAX, 10)), (max, max));
        assert_eq!(view_size(&rect(i32::MAX, 0, i32::MIN, 0)), (1, 1));
        assert_eq!(view_size(&rect(10, 20, 310, 220)), (300, 200));
    }

    /// Extreme sizes from a plugin are refused or bounded instead of panicking: a binary
    /// attribute over MAX_STREAM, a timer interval that would overflow `Instant`.
    #[test]
    #[cfg(target_os = "linux")]
    fn vst3_host_callbacks_bound_plugin_sizes() {
        let a = AttributeList::new();
        let l = a.as_com_ref::<IAttributeList>().unwrap();
        let byte = 1u8;
        // Refused before anything is read, so a one-byte buffer is enough.
        unsafe {
            assert_eq!(
                l.setBinary(c"b".as_ptr(), (&byte as *const u8).cast(), u32::MAX),
                kInvalidArgument
            );
            let (mut p, mut n): (*const c_void, u32) = (std::ptr::null(), 0);
            assert_eq!(l.getBinary(c"b".as_ptr(), &mut p, &mut n), kResultFalse);
        }

        let th = ComWrapper::new(TestHandler {
            fd_hits: Arc::new(AtomicU64::new(0)),
            timer_hits: Arc::new(AtomicU64::new(0)),
            dropped: Arc::new(AtomicBool::new(false)),
        });
        let tp = th.as_com_ref::<ITimerHandler>().unwrap().as_ptr();
        let rl = RunLoopCore::new();
        assert_eq!(rl.add_timer(tp, u64::MAX), kResultOk);
        assert_eq!(rl.len(), 1);
        rl.close();
    }
}
