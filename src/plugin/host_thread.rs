//! The plugin thread: the single "main thread" every plugin sees. Spec:
//! `linux-platform` section 4 (threading) and section 2 (IRunLoop).
//!
//! The thread is started on first use and runs a `poll()` loop over: a wake-up eventfd for
//! queued jobs, the X11 connection of `plugin::editor`, the file descriptors plugins register,
//! and timer deadlines. It dispatches jobs, X events, fd callbacks and timers, all on this one
//! thread.
//!
//! Re-entrancy: a callback is taken out of its table while it runs, and no table is borrowed
//! while user code runs, so callbacks and jobs may call every function of this module and of
//! `plugin::editor`, including `remove` on themselves.
use parking_lot::Mutex;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::os::fd::RawFd;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

type Job = Box<dyn FnOnce() + Send>;

struct Host {
    queue: Mutex<VecDeque<Job>>,
    /// eventfd written by `post` to wake the loop.
    wake: RawFd,
}

static HOST: OnceLock<&'static Host> = OnceLock::new();

thread_local! {
    static ON_PLUGIN_THREAD: Cell<bool> = const { Cell::new(false) };
    static LOOP: RefCell<Loop> = RefCell::new(Loop::default());
}

fn host() -> &'static Host {
    HOST.get_or_init(|| {
        // SAFETY: plain syscall; the result is checked.
        let wake = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        assert!(wake >= 0, "eventfd failed: {}", std::io::Error::last_os_error());
        // Lives for the whole process, like the thread.
        let host: &'static Host = Box::leak(Box::new(Host {
            queue: Mutex::new(VecDeque::new()),
            wake,
        }));
        std::thread::Builder::new()
            .name("plugin".into())
            .spawn(move || run(host))
            .expect("failed to spawn the plugin thread");
        host
    })
}

/// Runs `f` on the plugin thread and waits for its result. If the caller already is the plugin
/// thread, `f` runs at once. Jobs run in the order they were sent. A panic inside `f` is
/// caught on the plugin thread (which keeps running) and raised again in the caller.
pub fn call<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    if is_plugin_thread() {
        return f();
    }
    let (tx, rx) = channel();
    post_raw(Box::new(move || {
        let _ = tx.send(catch_unwind(AssertUnwindSafe(f)));
    }));
    match rx.recv() {
        Ok(Ok(r)) => r,
        Ok(Err(p)) => panic!("job panicked on the plugin thread: {}", panic_text(&*p)),
        Err(_) => panic!("the plugin thread dropped a job without running it"),
    }
}

/// Queues `f` for the plugin thread without waiting. A panic inside `f` is caught and
/// written to stderr; the thread keeps running.
pub fn post(f: impl FnOnce() + Send + 'static) {
    post_raw(Box::new(move || {
        if let Err(p) = catch_unwind(AssertUnwindSafe(f)) {
            eprintln!("bubbleton: job panicked on the plugin thread: {}", panic_text(&*p));
        }
    }));
}

fn post_raw(job: Job) {
    let h = host();
    h.queue.lock().push_back(job);
    let one: u64 = 1;
    // SAFETY: writes 8 bytes from a valid u64 to our own eventfd. A full counter (EAGAIN)
    // still leaves the fd readable, so the result can be ignored.
    unsafe { libc::write(h.wake, (&one as *const u64).cast(), 8) };
}

/// True once the plugin thread has been started (by the first `call` or `post`).
pub fn started() -> bool {
    HOST.get().is_some()
}

/// True on the plugin thread.
pub fn is_plugin_thread() -> bool {
    ON_PLUGIN_THREAD.with(|c| c.get())
}

/// Identifies a registered fd watch or timer.
pub type Token = u64;

struct FdWatch {
    token: Token,
    fd: RawFd,
    /// `None` while the callback runs.
    cb: Option<Box<dyn FnMut(RawFd, i16)>>,
    events: i16,
}

struct Timer {
    token: Token,
    period: Duration,
    next: Instant,
    cb: Option<Box<dyn FnMut()>>,
}

#[derive(Default)]
struct Loop {
    last_token: Token,
    fds: Vec<FdWatch>,
    timers: Vec<Timer>,
}

fn assert_plugin_thread(what: &str) {
    assert!(
        is_plugin_thread(),
        "host_thread::{what} must be called on the plugin thread"
    );
}

/// Plugin thread only. Calls `cb(fd)` on the plugin thread whenever `fd` is readable.
pub fn add_fd(fd: RawFd, mut cb: Box<dyn FnMut(RawFd)>) -> Token {
    watch_fd(fd, libc::POLLIN, Box::new(move |fd, _| cb(fd)))
}

/// Watch a plugin-selected set of poll events, including writable descriptors.
pub(super) fn watch_fd(fd: RawFd, events: i16, cb: Box<dyn FnMut(RawFd, i16)>) -> Token {
    assert_plugin_thread("add_fd");
    LOOP.with(|l| {
        let mut l = l.borrow_mut();
        l.last_token += 1;
        let token = l.last_token;
        l.fds.push(FdWatch {
            token,
            fd,
            events,
            cb: Some(cb),
        });
        token
    })
}

/// Plugin thread only. Whether an fd watch is still registered: the loop drops the watch of
/// a descriptor that was closed while watched.
pub(super) fn watching(token: Token) -> bool {
    LOOP.with(|l| l.borrow().fds.iter().any(|w| w.token == token))
}

/// Longest timer period. Periods come from plugins (VST3 `IRunLoop::registerTimer`); capping
/// them keeps every deadline, `now + period`, far from the end of `Instant`'s range.
const MAX_TIMER_PERIOD: Duration = Duration::from_secs(24 * 60 * 60);

/// The period of a timer asked to fire every `ms` milliseconds: at least 1 ms, as a 0 ms timer
/// would spin and 1 ms is the poll resolution anyway, and at most `MAX_TIMER_PERIOD`.
fn timer_period(ms: u64) -> Duration {
    Duration::from_millis(ms.max(1)).min(MAX_TIMER_PERIOD)
}

/// Plugin thread only. Calls `cb` every `ms` milliseconds until removed. The period is capped
/// at one day.
pub fn add_timer(ms: u64, cb: Box<dyn FnMut()>) -> Token {
    assert_plugin_thread("add_timer");
    let period = timer_period(ms);
    LOOP.with(|l| {
        let mut l = l.borrow_mut();
        l.last_token += 1;
        let token = l.last_token;
        l.timers.push(Timer {
            token,
            period,
            next: Instant::now() + period,
            cb: Some(cb),
        });
        token
    })
}

/// Plugin thread only. Removes an fd watch or a timer. Safe to call from inside its callback.
/// An unknown token is ignored. Called from another thread, the removal is queued.
pub fn remove(token: Token) {
    if !is_plugin_thread() {
        post(move || remove(token));
        return;
    }
    // Drop the callback after the table is released: its destructor may call us again.
    let _dropped: (Option<FdWatch>, Option<Timer>) = LOOP.with(|l| {
        let mut l = l.borrow_mut();
        let f = l.fds.iter().position(|w| w.token == token).map(|i| l.fds.remove(i));
        let t = l
            .timers
            .iter()
            .position(|t| t.token == token)
            .map(|i| l.timers.remove(i));
        (f, t)
    });
}

fn panic_text(p: &(dyn Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "(no message)".to_string()
    }
}

/// Runs `f` and reports a panic on stderr instead of unwinding out of the loop.
fn guarded(what: &str, f: impl FnOnce()) -> bool {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(()) => true,
        Err(p) => {
            eprintln!("bubbleton: {what} panicked on the plugin thread: {}", panic_text(&*p));
            false
        }
    }
}

fn run(host: &'static Host) {
    ON_PLUGIN_THREAD.with(|c| c.set(true));
    crate::plugin::editor::warm_up();
    let mut pfds: Vec<libc::pollfd> = Vec::new();
    let mut tokens: Vec<Token> = Vec::new();
    loop {
        run_jobs(host);
        // Events x11rb already read into its buffer would not make the fd readable again.
        crate::plugin::editor::pump();
        run_jobs(host);

        pfds.clear();
        tokens.clear();
        pfds.push(libc::pollfd {
            fd: host.wake,
            events: libc::POLLIN,
            revents: 0,
        });
        let x_fd = crate::plugin::editor::poll_fd();
        if let Some(fd) = x_fd {
            pfds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let first_watch = pfds.len();
        let next_deadline = LOOP.with(|l| {
            let l = l.borrow();
            for w in &l.fds {
                pfds.push(libc::pollfd {
                    fd: w.fd,
                    events: w.events,
                    revents: 0,
                });
                tokens.push(w.token);
            }
            l.timers.iter().map(|t| t.next).min()
        });
        let timeout: libc::c_int = match next_deadline {
            None => -1,
            Some(d) => {
                let left = d.saturating_duration_since(Instant::now());
                // Round up so a timer is never polled for just before its deadline.
                left.as_micros().div_ceil(1000).min(i32::MAX as u128) as libc::c_int
            }
        };
        // SAFETY: `pfds` is a valid array of `pfds.len()` pollfd structs.
        let n = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                eprintln!("bubbleton: poll failed on the plugin thread: {e}");
                std::thread::sleep(Duration::from_millis(10));
            }
            continue;
        }
        if pfds[0].revents != 0 {
            let mut buf = 0u64;
            // SAFETY: reads 8 bytes into a valid u64 from our own non-blocking eventfd.
            unsafe { libc::read(host.wake, (&mut buf as *mut u64).cast(), 8) };
        }
        if x_fd.is_some() && pfds[1].revents != 0 {
            crate::plugin::editor::pump();
        }
        for (i, p) in pfds[first_watch..].iter().enumerate() {
            if p.revents == 0 {
                continue;
            }
            if p.revents & libc::POLLNVAL != 0 {
                // The fd was closed without `remove`: drop the watch instead of spinning.
                eprintln!("bubbleton: plugin fd {} was closed while watched; watch removed", p.fd);
                remove(tokens[i]);
                continue;
            }
            run_fd(tokens[i], p.revents);
        }
        run_timers();
    }
}

fn run_jobs(host: &Host) {
    loop {
        let job = host.queue.lock().pop_front();
        match job {
            Some(job) => job(),
            None => break,
        }
    }
}

fn run_fd(token: Token, events: i16) {
    let taken = LOOP.with(|l| {
        let mut l = l.borrow_mut();
        let w = l.fds.iter_mut().find(|w| w.token == token)?;
        Some((w.fd, w.cb.take()?))
    });
    let Some((fd, mut cb)) = taken else { return };
    let ok = guarded("an fd callback", || cb(fd, events));
    let leftover = LOOP.with(|l| {
        let mut l = l.borrow_mut();
        match l.fds.iter().position(|w| w.token == token) {
            // A callback that panicked is removed so it cannot panic in a loop.
            Some(i) if !ok => Some(l.fds.remove(i).cb.take()),
            Some(i) => {
                l.fds[i].cb = Some(cb);
                None
            }
            None => Some(Some(cb)),
        }
    });
    drop(leftover);
}

fn run_timers() {
    let now = Instant::now();
    let due: Vec<Token> = LOOP.with(|l| {
        l.borrow()
            .timers
            .iter()
            .filter(|t| t.next <= now)
            .map(|t| t.token)
            .collect()
    });
    for token in due {
        let taken = LOOP.with(|l| {
            let mut l = l.borrow_mut();
            let t = l.timers.iter_mut().find(|t| t.token == token)?;
            // Fire late rather than in bursts: missed periods are skipped. A due timer has
            // `next <= now`, so neither sum lies more than `MAX_TIMER_PERIOD` ahead.
            t.next += t.period;
            let now = Instant::now();
            if t.next <= now {
                t.next = now + t.period;
            }
            t.cb.take()
        });
        let Some(mut cb) = taken else { continue };
        let ok = guarded("a timer callback", &mut cb);
        let leftover = LOOP.with(|l| {
            let mut l = l.borrow_mut();
            match l.timers.iter().position(|t| t.token == token) {
                Some(i) if !ok => Some(l.timers.remove(i).cb.take()),
                Some(i) => {
                    l.timers[i].cb = Some(cb);
                    None
                }
                None => Some(Some(cb)),
            }
        });
        drop(leftover);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn call_returns_values_inline_and_in_order() {
        assert!(!is_plugin_thread());
        assert_eq!(call(|| 6 * 7), 42);
        assert!(call(is_plugin_thread));
        // Nested call runs inline (would deadlock otherwise).
        assert_eq!(call(|| call(|| 5) + 1), 6);
        let seen = Arc::new(Mutex::new(Vec::new()));
        for i in 0..100 {
            let s = seen.clone();
            post(move || s.lock().push(i));
        }
        let s = seen.clone();
        let got = call(move || s.lock().clone());
        assert_eq!(got, (0..100).collect::<Vec<_>>());
    }

    #[test]
    fn post_runs() {
        let (tx, rx) = channel();
        post(move || tx.send(is_plugin_thread()).unwrap());
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap());
    }

    #[test]
    fn panicking_job_does_not_kill_the_thread() {
        let r = std::thread::spawn(|| call(|| -> u32 { panic!("boom") })).join();
        let msg = panic_text(&*r.unwrap_err());
        assert!(msg.contains("plugin thread") && msg.contains("boom"), "{msg}");
        post(|| panic!("posted boom"));
        assert_eq!(call(|| 1), 1);
    }

    fn count_timer(ms: u64, self_remove_after: Option<usize>) -> (Arc<AtomicUsize>, Token) {
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let token = call(move || {
            let me = Rc::new(Cell::new(0));
            let me2 = me.clone();
            let t = add_timer(
                ms,
                Box::new(move || {
                    let c = n2.fetch_add(1, Ordering::SeqCst) + 1;
                    if Some(c) == self_remove_after {
                        remove(me2.get());
                    }
                }),
            );
            me.set(t);
            t
        });
        (n, token)
    }
    use std::rc::Rc;

    #[test]
    fn timer_fires_about_50_times_a_second_and_stops() {
        // Every test of the crate shares the one plugin thread, and some keep it busy for a
        // while (plugin loads): a second that was disturbed is measured again.
        let (n, token) = count_timer(20, None);
        let mut got = 0;
        for _ in 0..8 {
            let before = n.load(Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(1000));
            got = n.load(Ordering::SeqCst) - before;
            if (40..=52).contains(&got) {
                break;
            }
        }
        assert!((40..=52).contains(&got), "fired {got} times in 1 s");
        call(move || remove(token));
        let after = n.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(n.load(Ordering::SeqCst), after);
    }

    /// A plugin may ask for any period: one near `u64::MAX` ms used to overflow
    /// `Instant::now() + period` and panic the plugin thread's caller.
    #[test]
    fn timer_period_is_bounded() {
        assert_eq!(timer_period(0), Duration::from_millis(1));
        assert_eq!(timer_period(20), Duration::from_millis(20));
        assert_eq!(timer_period(u64::MAX), MAX_TIMER_PERIOD);
        let (n, token) = count_timer(u64::MAX, None);
        call(move || remove(token));
        assert_eq!(n.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn timer_removed_from_its_own_callback() {
        let (n, _token) = count_timer(5, Some(3));
        // The plugin thread is shared with every other test and can be busy for a while.
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while n.load(Ordering::SeqCst) < 3 && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(n.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn fd_watch_fires_on_write_and_not_after_remove() {
        let mut p = [0 as RawFd; 2];
        // SAFETY: valid 2-element array.
        assert_eq!(
            unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) },
            0
        );
        let [r, w] = p;
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let token = call(move || {
            add_fd(
                r,
                Box::new(move |fd| {
                    let mut b = [0u8; 16];
                    // SAFETY: reads into a valid buffer.
                    unsafe { libc::read(fd, b.as_mut_ptr().cast(), b.len()) };
                    n2.fetch_add(1, Ordering::SeqCst);
                }),
            )
        });
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(n.load(Ordering::SeqCst), 0);
        let write = || {
            // SAFETY: writes one byte from a valid buffer.
            unsafe { libc::write(w, b"x".as_ptr().cast(), 1) };
        };
        write();
        let t0 = Instant::now();
        while n.load(Ordering::SeqCst) == 0 && t0.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(n.load(Ordering::SeqCst), 1);
        call(move || remove(token));
        write();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(n.load(Ordering::SeqCst), 1);
        // SAFETY: closing our own pipe.
        unsafe {
            libc::close(r);
            libc::close(w);
        }
    }

    #[test]
    fn callbacks_may_use_the_whole_api() {
        // A timer that adds a timer, removes another one and calls `call` and `post`.
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        call(move || {
            let other = add_timer(1000, Box::new(|| {}));
            let me = Rc::new(Cell::new(0));
            let me2 = me.clone();
            let t = add_timer(
                2,
                Box::new(move || {
                    remove(other);
                    remove(me2.get());
                    let n3 = n2.clone();
                    let inner = Rc::new(Cell::new(0));
                    let inner2 = inner.clone();
                    inner.set(add_timer(
                        2,
                        Box::new(move || {
                            // Stops itself after a few ticks.
                            if n3.fetch_add(call(|| 1), Ordering::SeqCst) % 100 >= 3 {
                                remove(inner2.get());
                            }
                        }),
                    ));
                    let n4 = n2.clone();
                    post(move || {
                        n4.fetch_add(100, Ordering::SeqCst);
                    });
                }),
            );
            me.set(t);
        });
        // Other tests load plugins on the same thread, so the timers can be late.
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while n.load(Ordering::SeqCst) <= 100 && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(n.load(Ordering::SeqCst) > 100);
    }
}
