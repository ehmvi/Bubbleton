//! AppKit owns the plugin thread on macOS. A probe child is already on that thread,
//! while a loader worker reaches it via the main dispatch queue serviced by winit.
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::MainThreadMarker;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::time::Duration;

/// True on the AppKit thread.
pub fn is_plugin_thread() -> bool {
    MainThreadMarker::new().is_some()
}

/// Synchronous plugin call. Never unwind across the dispatch callback's C boundary.
pub fn call<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    if is_plugin_thread() {
        return f();
    }
    let mut result = None;
    DispatchQueue::main().exec_sync(|| result = Some(catch_unwind(AssertUnwindSafe(f))));
    match result.expect("dispatch_sync must complete before returning") {
        Ok(value) => value,
        Err(panic) => resume_unwind(panic),
    }
}

/// Enqueue a callback without blocking its caller.
pub fn post(f: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        if catch_unwind(AssertUnwindSafe(f)).is_err() {
            eprintln!("bubbleton: plugin callback panicked");
        }
    });
}

/// Identifies a VST2 editor idle timer.
pub type Token = u64;
type Callback = Box<dyn FnMut()>;

thread_local! {
    static NEXT: Cell<Token> = const { Cell::new(1) };
    // Only the token crosses the dispatch boundary. Non-Send callbacks stay on the
    // main thread and are dropped before the corresponding plugin can be unloaded.
    static TIMERS: RefCell<HashMap<Token, Option<Callback>>> = RefCell::default();
}

/// Call `cb` every `ms` milliseconds on the plugin thread until removed.
pub fn add_timer(ms: u64, cb: Callback) -> Token {
    assert!(is_plugin_thread());
    let id = NEXT.with(|n| n.replace(n.get() + 1));
    TIMERS.with_borrow_mut(|map| map.insert(id, Some(cb)));
    schedule(id, Duration::from_millis(ms.max(1)));
    id
}

fn schedule(id: Token, interval: Duration) {
    let Ok(time) = DispatchTime::try_from(interval) else {
        return remove(id);
    };
    let _ = DispatchQueue::main().after(time, move || {
        let Some(mut cb) = TIMERS.with_borrow_mut(|map| map.get_mut(&id)?.take()) else {
            return;
        };
        if catch_unwind(AssertUnwindSafe(&mut cb)).is_err() {
            return remove(id);
        }
        // The callback may have closed its own editor.
        let active = TIMERS.with_borrow_mut(|map| map.get_mut(&id).map(|slot| *slot = Some(cb)));
        if active.is_some() {
            schedule(id, interval);
        }
    });
}

/// Cancel an editor timer, including from inside its own callback.
pub fn remove(id: Token) {
    assert!(is_plugin_thread());
    TIMERS.with_borrow_mut(|map| map.remove(&id));
}
