//! The plugin's own process: `bubbleton --host-plugin`, started by [`super`]. It loads one
//! plugin with the hosts the mixer uses without isolation, answers the socket on its main
//! thread and processes audio on a thread of its own.
use super::shared::{Map, Reader, futex_wait, futex_wake, op, send};
use super::{Loaded, Request};
use crate::device::{self, DeviceRef};
use std::os::fd::{AsFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::time::Duration;

/// How often the plugin's latency, editor and edits are copied to the shared memory.
const PUBLISH: Duration = Duration::from_millis(20);
/// Longest time an audio thread may run without sleeping before the kernel ends the process.
/// The watcher in the mixer only sees a freeze; this stops it from starving a CPU meanwhile.
const RT_LIMIT: Duration = Duration::from_secs(1);
/// The same with a priority granted by RealtimeKit, which demands this much.
const RTKIT_LIMIT: Duration = Duration::from_millis(200);

/// Runs until the mixer says quit or is gone. Never returns: leaving through `exit` would run
/// the plugin's static destructors.
pub fn main() -> ! {
    // SAFETY: a plain syscall, made before any thread starts. The mixer's watcher thread is
    // the parent, and lives as long as the mixer.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
    // A logout sends these to every process at once. The mixer then still asks for the plugin's
    // state, and closes it. A handler, unlike SIG_IGN, is not inherited by what a plugin starts.
    extern "C" fn stay(_: libc::c_int) {}
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: a handler that does nothing.
        unsafe { libc::signal(signal, stay as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
    let code = match take_descriptors() {
        Ok((socket, memory)) => i32::from(serve(socket, memory).is_err()),
        Err(e) => {
            eprintln!("bubbleton: a plugin process could not start: {e}");
            1
        }
    };
    // SAFETY: ends the process at once, on purpose.
    unsafe { libc::_exit(code) }
}

/// The socket arrives as standard input and the memory as standard output. Moves them out of a
/// plugin's reach, and closes everything else that was inherited.
fn take_descriptors() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let check = |fd: RawFd| {
        if fd < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(fd)
        }
    };
    // SAFETY: descriptor calls before any thread or library that could own one.
    unsafe {
        let socket = check(libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3))?;
        let memory = check(libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 3))?;
        let null = check(libc::open(c"/dev/null".as_ptr(), libc::O_RDWR))?;
        check(libc::dup2(null, 0))?;
        // What a plugin prints goes where the mixer's own messages go.
        check(libc::dup2(2, 1))?;
        libc::close(null);
        let mut from = 3;
        for keep in [socket.min(memory), socket.max(memory)] {
            if keep > from {
                libc::syscall(libc::SYS_close_range, from as libc::c_uint, keep as libc::c_uint - 1, 0);
            }
            from = keep + 1;
        }
        libc::syscall(libc::SYS_close_range, from as libc::c_uint, libc::c_uint::MAX, 0);
        Ok((OwnedFd::from_raw_fd(socket), OwnedFd::from_raw_fd(memory)))
    }
}

fn serve(socket: OwnedFd, memory: OwnedFd) -> std::io::Result<()> {
    let map = Arc::new(Map::open(&memory)?);
    let mut reader = Reader::default();
    let first = reader.next(socket.as_fd(), None)?;
    let request: Request = serde_json::from_slice(&first.bytes)?;
    // The name shows which plugin a busy process belongs to. The kernel cuts it at 15 bytes.
    if let Ok(name) = std::ffi::CString::new(request.desc.name.as_str()) {
        // SAFETY: a NUL-terminated string.
        unsafe { libc::prctl(libc::PR_SET_NAME, name.as_ptr()) };
    }
    let loaded = device::load(&request.desc, request.rate, request.block);
    let (answer, dev) = match loaded {
        Ok(dev) => {
            dev.imp.set_sidechain_active(request.sidechain);
            publish(&map, &dev);
            let answer = Loaded {
                name: dev.name.clone(),
                cid: dev.cid.clone(),
                has_editor: dev.imp.has_editor(),
                instrument: dev.imp.is_instrument(),
                error: None,
            };
            (answer, Some(dev))
        }
        Err(e) => (
            Loaded {
                error: Some(e),
                ..Loaded::default()
            },
            None,
        ),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let mut threads = Vec::new();
    if let Some(dev) = &dev {
        let (map, dev, stop) = (Arc::clone(&map), Arc::clone(dev), Arc::clone(&stop));
        let audio = std::thread::Builder::new().name("audio".into());
        threads.push(audio.spawn(move || run_audio(&map, &dev, &stop))?);
    }
    if let Some(dev) = &dev {
        let (map, dev, stop) = (Arc::clone(&map), Arc::clone(dev), Arc::clone(&stop));
        let publisher = std::thread::Builder::new().name("publish".into());
        threads.push(publisher.spawn(move || {
            while !stop.load(Acquire) {
                publish(&map, &dev);
                std::thread::sleep(PUBLISH);
            }
        })?);
    }
    send(socket.as_fd(), op::LOAD, first.id, &serde_json::to_vec(&answer)?, None)?;
    let Some(dev) = dev else { return Ok(()) };
    // An error here is the mixer's end of the socket closing: the same as quit.
    while let Ok(m) = reader.next(socket.as_fd(), None) {
        let mut answer = None;
        match m.op {
            op::PREPARE => {
                if let Ok((rate, block)) = serde_json::from_slice::<(f64, usize)>(&m.bytes) {
                    dev.imp.prepare(rate, block);
                }
                answer = Some(Vec::new());
            }
            op::SET_STATE => {
                dev.imp.set_state(&m.bytes);
                answer = Some(Vec::new());
            }
            op::STATE => answer = Some(dev.imp.state()),
            op::OPEN_EDITOR => dev.imp.open_editor(),
            op::CLOSE_EDITOR => dev.imp.close_editor(),
            op::SIDECHAIN => dev.imp.set_sidechain_active(m.bytes == [1]),
            op::HIDE => super::super::editor::hide_all(),
            op::SHOW => super::super::editor::show_all(),
            _ => break,
        }
        publish(&map, &dev);
        if let Some(bytes) = answer {
            send(socket.as_fd(), m.op, m.id, &bytes, None)?;
        }
    }
    // The plugin's own closing sequence. The mixer ends a process that takes too long here.
    stop.store(true, Release);
    map.request.fetch_add(1, Release);
    futex_wake(&map.request);
    for t in threads {
        let _ = t.join();
    }
    dev.imp.close_editor();
    drop(dev);
    Ok(())
}

fn publish(map: &Map, dev: &DeviceRef) {
    let imp = &dev.imp;
    map.latency
        .store(imp.latency_samples().min(u32::MAX as usize) as u32, Relaxed);
    map.has_sidechain.store(imp.has_sidechain().into(), Relaxed);
    map.editor_open.store(imp.editor_open().into(), Relaxed);
    if imp.is_busy() {
        map.busy.store(1, Relaxed);
    }
    if super::super::take_edited() {
        map.edited.store(1, Release);
    }
}

fn run_audio(map: &Map, dev: &DeviceRef, stop: &AtomicBool) {
    crate::engine::set_ftz_daz();
    let mut priority = 0;
    let mut seen = 0;
    let mut events = [[0u8; 3]; super::shared::MAX_MIDI];
    loop {
        while map.request.load(Acquire) == seen {
            futex_wait(&map.request, seen, None);
        }
        seen = map.request.load(Acquire);
        if stop.load(Acquire) {
            return;
        }
        let wanted = map.priority.load(Relaxed);
        if wanted != priority {
            priority = wanted;
            follow_priority(wanted);
        }
        let n = (map.frames.load(Relaxed) as usize).min(super::shared::MAX_FRAMES);
        let m = (map.midi_len.load(Relaxed) as usize).min(events.len());
        // SAFETY: between `request` and `done` the buffers belong to this thread. The four
        // channels do not overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(map.midi(), events.as_mut_ptr(), m);
            let l = std::slice::from_raw_parts_mut(map.channel(0), n);
            let r = std::slice::from_raw_parts_mut(map.channel(1), n);
            let key = (
                std::slice::from_raw_parts(map.channel(2) as *const f32, n),
                std::slice::from_raw_parts(map.channel(3) as *const f32, n),
            );
            if m > 0 {
                dev.imp.midi(&events[..m]);
            }
            let key = (map.sidechain.load(Relaxed) != 0).then_some(key);
            dev.imp.process_with_sidechain(l, r, key);
        }
        map.done.store(seen, Release);
        futex_wake(&map.done);
    }
}

/// Gives this thread the priority of the mixer's audio thread, which waits for it. The system
/// calls run once per change, at the start of audio.
fn follow_priority(priority: u32) {
    if priority == 0 {
        return;
    }
    limit_rt(RT_LIMIT);
    let p = libc::sched_param {
        sched_priority: priority as i32,
    };
    // SAFETY: plain syscalls on the calling thread.
    let tid = unsafe {
        if libc::sched_setscheduler(0, libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK, &p) == 0 {
            return;
        }
        libc::syscall(libc::SYS_gettid) as u64
    };
    // No realtime limit for this user: ask RealtimeKit, as PipeWire does. Off this thread,
    // since the answer comes over D-Bus.
    let _ = std::thread::Builder::new().name("rtkit".into()).spawn(move || {
        limit_rt(RTKIT_LIMIT);
        // It takes 25 requests in 20 s, and a session may have more plugins.
        for _ in 0..5 {
            match ask_rtkit(tid) {
                Ok(()) => return,
                Err(e) => eprintln!("bubbleton: a plugin has no realtime priority yet: {e}"),
            }
            std::thread::sleep(Duration::from_secs(20));
        }
    });
}

fn limit_rt(limit: Duration) {
    let t = limit.as_micros() as libc::rlim_t;
    let r = libc::rlimit {
        rlim_cur: t,
        rlim_max: t,
    };
    // SAFETY: a valid limit. Lowering one always succeeds.
    unsafe { libc::setrlimit(libc::RLIMIT_RTTIME, &r) };
}

fn ask_rtkit(tid: u64) -> zbus::Result<()> {
    let bus = zbus::blocking::Connection::system()?;
    let name = "org.freedesktop.RealtimeKit1";
    let kit = zbus::blocking::Proxy::new(&bus, name, "/org/freedesktop/RealtimeKit1", name)?;
    let highest: i32 = kit.get_property("MaxRealtimePriority")?;
    kit.call::<_, _, ()>("MakeThreadRealtime", &(tid, highest.max(1) as u32))
}
