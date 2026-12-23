fn main() {
    // Cover Cocoa calls made before AppKit starts its event loop, including plugin probes.
    #[cfg(target_os = "macos")]
    objc2::rc::autoreleasepool(|_| run());
    #[cfg(target_os = "linux")]
    run();
}

fn run() {
    // A scan's probe child (see `plugin::scan`): handled before anything of the app starts.
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    if mode.as_ref().is_some_and(|a| a == bubbleton::plugin::scan::SCAN_ARG) {
        bubbleton::plugin::scan::scan_child_main();
    }
    // A plugin's own process (see `plugin::isolated`).
    #[cfg(target_os = "linux")]
    if mode
        .as_ref()
        .is_some_and(|a| a == bubbleton::plugin::isolated::HOST_ARG)
    {
        bubbleton::plugin::isolated::child::main();
    }
    if mode.as_ref().is_some_and(|a| a == bubbleton::plugin::scan::PROBE_ARG) {
        bubbleton::plugin::scan::probe_child_main(args.next());
    }
    // Answered here, so that asking never opens a window or raises a running copy.
    if mode.is_some_and(|a| a == "--version" || a == "-V") {
        println!("bubbleton {}", bubbleton::model::VERSION);
        return;
    }
    // Keep the lowercase launcher while showing the app name in Linux process monitors.
    #[cfg(target_os = "linux")]
    // SAFETY: this is the current thread and the NUL-terminated name fits Linux's 16-byte limit.
    unsafe {
        libc::pthread_setname_np(libc::pthread_self(), c"Bubbleton".as_ptr());
    }
    #[cfg(target_os = "linux")]
    bubbleton::plugin::isolated::enable(None);
    bubbleton::shell::run();
}
