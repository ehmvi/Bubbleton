//! CLAP host callbacks. Audio-side requests only set flags. A plugin-thread
//! timer services them even when the editor is closed and audio is stopped.
use super::{clap_abi::*, editor, host_thread};
use std::cell::Cell;
use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Relaxed, Release},
};

/// A plugin edited a parameter or its non-parameter state since the last save.
pub static PLUGIN_EDITED: AtomicBool = AtomicBool::new(false);

/// The latency of a CLAP plugin changed. The UI then syncs the engine, so that delay
/// compensation also follows a restart the plugin asked for itself.
pub static LATENCY_CHANGED: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
pub(super) struct Data {
    pub wake: AtomicBool,
    pub callback: AtomicBool,
    pub restart: AtomicBool,
    pub latency_changed: AtomicBool,
    pub flush: AtomicBool,
    pub window: AtomicU64,
    pub resize: AtomicU64,
    pub close: AtomicBool,
    #[cfg(target_os = "linux")]
    pub watches: linux::Watches,
}

impl Data {
    pub fn host(&self) -> Host {
        Host {
            version: VERSION,
            data: ptr::from_ref(self).cast_mut().cast(),
            name: c"Bubbleton".as_ptr(),
            vendor: c"Bubbleton".as_ptr(),
            url: concat!(env!("CARGO_PKG_REPOSITORY"), "\0").as_ptr().cast(),
            host_version: concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast(),
            get_extension,
            request_restart,
            request_process,
            request_callback,
        }
    }
}

// SAFETY for the callbacks below: the plugin receives our boxed Host and Data
// before init. Both addresses stay valid until destroy has returned.
unsafe fn data<'a>(host: H) -> &'a Data {
    unsafe { &*(*host).data.cast::<Data>() }
}

thread_local! {
    static AUDIO: Cell<bool> = const { Cell::new(false) };
}

/// CLAP's audio thread is a role. A stopped engine can hand it to the
/// plugin thread for stop_processing and flush under exclusive access.
pub(super) fn audio_call<T>(f: impl FnOnce() -> T) -> T {
    AUDIO.with(|role| {
        let old = role.replace(true);
        let result = f();
        role.set(old);
        result
    })
}

unsafe extern "C" fn is_main(_: H) -> bool {
    host_thread::is_plugin_thread()
}
unsafe extern "C" fn is_audio(_: H) -> bool {
    AUDIO.with(Cell::get)
}
unsafe extern "C" fn ignore(_: H) {}
unsafe extern "C" fn log(_: H, _: i32, _: *const c_char) {}
unsafe extern "C" fn rescan(_: H, _: u32) {}
unsafe extern "C" fn clear(_: H, _: u32, _: u32) {}
// The editor window belongs to the mixer and opens and closes from it only.
unsafe extern "C" fn refuse(_: H) -> bool {
    false
}
unsafe extern "C" fn request_process(h: H) {
    unsafe { data(h) }.wake.store(true, Release);
}
unsafe extern "C" fn mark_dirty(h: H) {
    unsafe { request_process(h) };
    PLUGIN_EDITED.store(true, Relaxed);
}
unsafe extern "C" fn request_callback(h: H) {
    unsafe { data(h) }.callback.store(true, Release);
}
unsafe extern "C" fn request_restart(h: H) {
    unsafe { data(h) }.restart.store(true, Release);
}
unsafe extern "C" fn latency_changed(h: H) {
    unsafe { data(h) }.latency_changed.store(true, Release);
}
unsafe extern "C" fn request_flush(h: H) {
    unsafe { request_process(h) };
    unsafe { data(h) }.flush.store(true, Release);
}
unsafe extern "C" fn closed(h: H, _: bool) {
    unsafe { data(h) }.close.store(true, Relaxed);
}

unsafe extern "C" fn request_resize(h: H, w: u32, height: u32) -> bool {
    let win = unsafe { data(h) }.window.load(Relaxed);
    if win == 0 || w == 0 || height == 0 {
        return false;
    }
    if host_thread::is_plugin_thread() {
        editor::resize(win, w, height);
    } else {
        // A request may even originate in process. Never queue a heap job there.
        unsafe { data(h) }
            .resize
            .store((u64::from(w) << 32) | u64::from(height), Relaxed);
    }
    true
}

unsafe extern "C" fn get_extension(_: H, id: *const c_char) -> *const c_void {
    static LOG: HostLog = HostLog { log };
    static GUI: HostGui = HostGui {
        resize_hints_changed: ignore,
        request_resize,
        request_show: refuse,
        request_hide: refuse,
        closed,
    };
    static STATE: HostState = HostState { mark_dirty };
    static PARAMS: HostParams = HostParams {
        rescan,
        clear,
        request_flush,
    };
    static LATENCY: HostLatency = HostLatency {
        changed: latency_changed,
    };
    static THREAD: ThreadCheck = ThreadCheck { is_main, is_audio };
    if id.is_null() {
        return ptr::null();
    }
    match unsafe { CStr::from_ptr(id) }.to_bytes() {
        b"clap.log" => ptr::from_ref(&LOG).cast(),
        b"clap.gui" => ptr::from_ref(&GUI).cast(),
        b"clap.params" => ptr::from_ref(&PARAMS).cast(),
        b"clap.state" => ptr::from_ref(&STATE).cast(),
        b"clap.latency" => ptr::from_ref(&LATENCY).cast(),
        b"clap.thread-check" => ptr::from_ref(&THREAD).cast(),
        #[cfg(target_os = "linux")]
        b"clap.timer-support" => ptr::from_ref(&linux::TIMER).cast(),
        #[cfg(target_os = "linux")]
        b"clap.posix-fd-support" => ptr::from_ref(&linux::FD).cast(),
        _ => ptr::null(),
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use host_thread::Token;
    use parking_lot::Mutex;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicPtr;

    pub(super) static TIMER: HostTimer = HostTimer {
        register: add_timer,
        unregister: remove_timer,
    };
    pub(super) static FD: HostFd = HostFd {
        register: add_fd,
        modify: modify_fd,
        unregister: remove_fd,
    };

    #[derive(Default)]
    pub(crate) struct Watches {
        pub plugin: AtomicPtr<Plugin>,
        timers: Mutex<HashMap<u32, Token>>,
        fds: Mutex<HashMap<i32, Token>>,
    }

    impl Drop for Watches {
        fn drop(&mut self) {
            for token in self.timers.get_mut().values().chain(self.fds.get_mut().values()) {
                host_thread::remove(*token);
            }
        }
    }

    // Only the plugin thread may register or dispatch a watch. Destruction on
    // that same thread removes even watches forgotten by a plugin in destroy.
    unsafe extern "C" fn add_timer(h: H, ms: u32, out: *mut u32) -> bool {
        if out.is_null() || !host_thread::is_plugin_thread() {
            return false;
        }
        let watches = &unsafe { data(h) }.watches;
        let p = watches.plugin.load(Relaxed);
        if p.is_null() {
            return false;
        }
        let mut timers = watches.timers.lock();
        let Some(id) = (0..u32::MAX).find(|id| !timers.contains_key(id)) else {
            return false;
        };
        let token = host_thread::add_timer(
            ms.into(),
            Box::new(move || unsafe {
                if let Some(call) = (*p).extension::<Timer>(c"clap.timer-support").and_then(|t| t.on_timer) {
                    call(p, id);
                }
            }),
        );
        timers.insert(id, token);
        unsafe { *out = id };
        true
    }

    unsafe extern "C" fn remove_timer(h: H, id: u32) -> bool {
        if !host_thread::is_plugin_thread() {
            return false;
        }
        let Some(token) = unsafe { data(h) }.watches.timers.lock().remove(&id) else {
            return false;
        };
        host_thread::remove(token);
        true
    }

    unsafe extern "C" fn add_fd(h: H, fd: i32, flags: u32) -> bool {
        if !host_thread::is_plugin_thread() || fd < 0 {
            return false;
        }
        let watches = &unsafe { data(h) }.watches;
        let p = watches.plugin.load(Relaxed);
        let mut fds = watches.fds.lock();
        if p.is_null() {
            return false;
        }
        // A descriptor closed while watched lost its loop watch, and the
        // plugin may now register the reused number again.
        if let Some(&token) = fds.get(&fd) {
            if host_thread::watching(token) {
                return false;
            }
            fds.remove(&fd);
        }
        let mut events = 0;
        if flags & 1 != 0 {
            events |= libc::POLLIN;
        }
        if flags & 2 != 0 {
            events |= libc::POLLOUT;
        }
        let token = host_thread::watch_fd(
            fd,
            events,
            Box::new(move |fd, ready| unsafe {
                let Some(call) = (*p).extension::<Fd>(c"clap.posix-fd-support").and_then(|f| f.on_fd) else {
                    return;
                };
                let mut mask = 0;
                if ready & libc::POLLIN != 0 {
                    mask |= 1;
                }
                if ready & libc::POLLOUT != 0 {
                    mask |= 2;
                }
                if ready & (libc::POLLERR | libc::POLLHUP) != 0 {
                    mask |= 4;
                }
                call(p, fd, mask);
            }),
        );
        fds.insert(fd, token);
        true
    }

    unsafe extern "C" fn modify_fd(h: H, fd: i32, flags: u32) -> bool {
        unsafe { remove_fd(h, fd) && add_fd(h, fd, flags) }
    }

    unsafe extern "C" fn remove_fd(h: H, fd: i32) -> bool {
        if !host_thread::is_plugin_thread() {
            return false;
        }
        let Some(token) = unsafe { data(h) }.watches.fds.lock().remove(&fd) else {
            return false;
        };
        host_thread::remove(token);
        true
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::Arc;

        #[test]
        fn a_descriptor_dropped_by_the_loop_can_be_registered_again() {
            let data = Arc::new(Data::default());
            // Never called: nothing is written to the pipe.
            data.watches.plugin.store(ptr::NonNull::dangling().as_ptr(), Relaxed);
            let d = Arc::clone(&data);
            let (first, twice, again) = host_thread::call(move || {
                let host = d.host();
                let h = ptr::from_ref(&host);
                let mut fds = [0; 2];
                // SAFETY: a valid out array, then CLAP calls with a live host.
                unsafe {
                    assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
                    let first = add_fd(h, fds[0], 1);
                    let twice = add_fd(h, fds[0], 1);
                    // What the loop does for a descriptor closed while watched.
                    let token = d.watches.fds.lock()[&fds[0]];
                    host_thread::remove(token);
                    let again = add_fd(h, fds[0], 1) && remove_fd(h, fds[0]);
                    libc::close(fds[0]);
                    libc::close(fds[1]);
                    (first, twice, again)
                }
            });
            assert!(first && !twice && again);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_and_hide_requests_report_that_nothing_happened() {
        // SAFETY: the static table outlives the test and ignores the host.
        unsafe {
            let gui = &*get_extension(ptr::null(), c"clap.gui".as_ptr()).cast::<HostGui>();
            assert!(!(gui.request_show)(ptr::null()));
            assert!(!(gui.request_hide)(ptr::null()));
        }
    }
}
