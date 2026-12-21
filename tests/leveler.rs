//! Exercise the real device with allocation counting isolated to this test binary.
use bubbleton::{builtin, model::BUILTIN_2A};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! { static CALLS: Cell<usize> = const { Cell::new(0) }; }

struct Counter;

// SAFETY: all pointer and layout arguments pass directly through to System.
unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        CALLS.with(|c| c.set(c.get() + 1));
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        CALLS.with(|c| c.set(c.get() + 1));
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counter = Counter;

#[test]
fn leveler_process_never_allocates_or_frees() {
    let (_, dev) = builtin::create(BUILTIN_2A).unwrap();
    dev.prepare(48000.0, 128);
    let mut l = [1.0; 128];
    let mut r = [-0.8; 128];
    CALLS.set(0);
    dev.process(&mut l, &mut r);
    dev.params()[2].set(50.0);
    dev.params()[4].set(1.0);
    dev.process(&mut l, &mut r);
    assert_eq!(CALLS.get(), 0);
}
