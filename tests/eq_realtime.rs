//! Separate test binary so the counting allocator only affects this check.
use bubbleton::{
    builtin::eq::Eq,
    device::Processor,
    dsp::eq::{Band, Filter, Mode, Settings, Shape},
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

thread_local! {
    static COUNT:Cell<Option<usize>>=const{Cell::new(None)};
}

fn count() {
    let _ = COUNT.try_with(|v| {
        if let Some(n) = v.get() {
            v.set(Some(n + 1));
        }
    });
}

struct Counter;

// SAFETY: all requests are forwarded unmodified to the system allocator.
unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        count();
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static COUNTER: Counter = Counter;

#[test]
fn no_allocation_or_free_in_process_or_pickup() {
    let eq = Eq::new();
    let mut s = Settings {
        resolution: 0,
        ..Settings::default()
    };
    for shape in Shape::ALL {
        s.bands.push(Band {
            f: Filter {
                shape,
                slope: 96.,
                gain: 3.,
                ..Filter::default()
            },
            dynamic: true,
            range: -4.,
            auto: false,
            ..Band::default()
        });
    }
    s.bands.push(Band {
        dynamic: true,
        spectral: true,
        range: -4.,
        external: true,
        ..Band::default()
    });
    eq.prepare(48000., 127);
    for (mode, hq) in [
        (Mode::ZeroLatency, false),
        (Mode::ZeroLatency, true),
        (Mode::LinearPhase, true),
        (Mode::LinearPhase, true),
        (Mode::NaturalPhase, false),
    ] {
        s.mode = mode;
        s.spectral_hq = hq;
        s.bands[0].f.hz += 50.;
        eq.set_settings(s.clone());
        // The build runs on its own thread; the pickup is what this checks.
        assert!(eq.wait_for_build(std::time::Duration::from_secs(10)));
        let input = std::array::from_fn::<_, 127, _>(|i| (i as f32 * 0.13).sin());
        COUNT.set(Some(0));
        for _ in 0..40 {
            let (mut l, mut r) = (input, input);
            eq.process_with_sidechain(&mut l, &mut r, Some((&input, &input)));
        }
        let count = COUNT.replace(None);
        assert_eq!(count, Some(0), "{mode:?}, HQ {hq}");
    }
}
