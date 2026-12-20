//! Single instance through a Unix socket named for the user and optional profile.
//! Spec: `app-shell` sections 2.1 and 2.3, `linux-platform` section 6.
//!
//! Linux abstract sockets vanish with the process. macOS uses a private directory
//! and serialises startup so that two launches cannot both replace a stale socket.
use std::io::{ErrorKind, Read, Write};
#[cfg(target_os = "linux")]
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::time::{Duration, Instant};

/// Becomes the single instance: binds the socket and starts a thread that calls
/// `shell::request_show()` for every `show` line received. Returns false if another instance
/// of this user already runs; in that case `show\n` was sent to it and the caller exits. A
/// socket of that name held by another user is ignored (true: run unprotected).
pub fn acquire() -> bool {
    let uid = my_uid();
    // BUBBLETON_INSTANCE lets a second, separate copy run (another profile, or a test run).
    let suffix = std::env::var("BUBBLETON_INSTANCE")
        .map(|s| format!("-{s}"))
        .unwrap_or_default();
    acquire_named(&format!("bubbleton-{uid}{suffix}"), super::request_show)
}

#[cfg(target_os = "linux")]
fn prepare(name: &str) -> std::io::Result<(SocketAddr, ())> {
    Ok((SocketAddr::from_abstract_name(name.as_bytes())?, ()))
}

#[cfg(target_os = "macos")]
fn prepare(name: &str) -> std::io::Result<(SocketAddr, std::fs::File)> {
    use std::fs::{self, File};
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    // Keep sun_path short even for long home directories. Never use BUBBLETON_INSTANCE
    // verbatim as a pathname, and never follow a pre-existing directory symlink.
    let uid = my_uid();
    // Finder and terminal launches may have different TMPDIRs. Tests stay in their sandbox.
    let dir = if cfg!(test) {
        std::env::temp_dir().join(format!("bbt-{uid}"))
    } else {
        std::path::PathBuf::from(format!("/tmp/bubbleton-{uid}"))
    };
    if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&dir)
        && e.kind() != ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(ErrorKind::PermissionDenied.into());
    }
    let mut id = DefaultHasher::new();
    name.hash(&mut id);
    let addr = SocketAddr::from_pathname(dir.join(format!("{:016x}.sock", id.finish())))?;
    let guard = File::options()
        .create(true)
        .append(true)
        .open(dir.join("startup.lock"))?;
    guard.lock()?;
    Ok((addr, guard))
}

/// `acquire` with a given socket name and show handler (tests use their own).
fn acquire_named(name: &str, on_show: fn()) -> bool {
    let (addr, _guard) = match prepare(name) {
        Ok(a) => a,
        Err(e) => {
            eprintln!(
                "bubbleton: cannot prepare the instance socket ({e}); running without single-instance protection"
            );
            return true;
        }
    };
    // Retry once if the owner exited or we had to unlink a stale macOS socket.
    for _ in 0..2 {
        match UnixListener::bind_addr(&addr) {
            Ok(listener) => {
                let spawned = std::thread::Builder::new()
                    .name("instance socket".into())
                    .spawn(move || listen(listener, on_show));
                if spawned.is_err() {
                    eprintln!("bubbleton: cannot start the instance listener thread");
                }
                return true;
            }
            Err(e) if e.kind() == ErrorKind::AddrInUse => {
                let connection = UnixStream::connect_addr(&addr);
                #[cfg(target_os = "macos")]
                if let Err(e) = &connection
                    && e.kind() == ErrorKind::ConnectionRefused
                    && let Some(path) = addr.as_pathname()
                {
                    use std::os::unix::fs::FileTypeExt;
                    if path.symlink_metadata().is_ok_and(|m| m.file_type().is_socket()) {
                        let _ = std::fs::remove_file(path);
                    }
                }
                if let Ok(mut s) = connection {
                    // In particular, anyone can bind an abstract socket on Linux.
                    if !is_mine(peer_uid(&s), my_uid()) {
                        eprintln!(
                            "bubbleton: the instance socket {name:?} belongs to another user; running without single-instance protection"
                        );
                        return true;
                    }
                    if let Err(e) = s.write_all(b"show\n") {
                        eprintln!("bubbleton: cannot send window request: {e}");
                    }
                    // macOS can lose peer credentials when the client disconnects
                    // before accept. Keep it alive until the listener closes its end.
                    #[cfg(target_os = "macos")]
                    if s.set_read_timeout(Some(REQUEST_DEADLINE * 2)).is_ok() {
                        let _ = s.read(&mut [0]);
                    }
                    return false;
                }
            }
            // Choice: any other bind error (no abstract namespace, ...) means run unprotected.
            Err(_) => return true,
        }
    }
    true
}

/// Most bytes read from one connection: a show request is `show\n`.
const MAX_REQUEST: usize = 64;
/// Longest time one connection may take, so a client that never finishes cannot block the next.
const REQUEST_DEADLINE: Duration = Duration::from_secs(1);

fn my_uid() -> libc::uid_t {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// True if the process at the other end of a socket runs as `me`.
/// An unknown peer is not ours.
fn is_mine(peer: Option<libc::uid_t>, me: libc::uid_t) -> bool {
    peer == Some(me)
}

/// Pause after a failed `accept`. Interrupted or aborted connections retry at once.
/// Any other error (out of file descriptors, ...) usually persists: wait longer the
/// more often it repeats, so the listener stays alive without spinning a core.
fn accept_backoff(error: &std::io::Error, failures: u32) -> Duration {
    match error.kind() {
        ErrorKind::Interrupted | ErrorKind::ConnectionAborted => Duration::ZERO,
        _ => (Duration::from_millis(10) * 2u32.pow(failures.min(7))).min(Duration::from_secs(1)),
    }
}

fn listen(listener: UnixListener, on_show: fn()) {
    let uid = my_uid();
    let mut failures = 0;
    for conn in listener.incoming() {
        let stream = match conn {
            Ok(stream) => {
                failures = 0;
                stream
            }
            Err(e) => {
                let pause = accept_backoff(&e, failures);
                if !pause.is_zero() {
                    failures = failures.saturating_add(1);
                    std::thread::sleep(pause);
                }
                continue;
            }
        };
        // An abstract socket has no file permissions: ignore other users' processes.
        if !is_mine(peer_uid(&stream), uid) {
            continue;
        }
        let buf = read_request(stream);
        for _ in 0..show_count(&buf) {
            on_show();
        }
    }
}

/// The uid of the process at the other end (`SO_PEERCRED`), if the kernel tells it.
#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid for writes and `len` holds the size of `cred`.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    (rc == 0 && len as usize == std::mem::size_of::<libc::ucred>()).then_some(cred.uid)
}

#[cfg(target_os = "macos")]
fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
    use std::os::fd::AsRawFd;
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: stream owns a live fd and both output pointers are writable.
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    (rc == 0).then_some(uid)
}

/// Read a newline-terminated request, bounded by size and time even for a slow client.
fn read_request(mut stream: UnixStream) -> Vec<u8> {
    let start = Instant::now();
    let mut buf = vec![0u8; MAX_REQUEST];
    let mut n = 0;
    while n < MAX_REQUEST {
        let Some(left) = REQUEST_DEADLINE.checked_sub(start.elapsed()).filter(|d| !d.is_zero()) else {
            break;
        };
        if stream.set_read_timeout(Some(left)).is_err() {
            break;
        }
        match stream.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => {
                n += k;
                if buf[n - 1] == b'\n' {
                    break;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    buf.truncate(n);
    buf
}

/// Number of complete `show` lines in a request.
fn show_count(buf: &[u8]) -> usize {
    let complete = buf.iter().rposition(|&b| b == b'\n').map_or(&buf[..0], |i| &buf[..i]);
    complete
        .split(|&b| b == b'\n')
        .filter(|l| l.trim_ascii() == b"show")
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SHOWN: AtomicUsize = AtomicUsize::new(0);
    static SHOWN_SLOW: AtomicUsize = AtomicUsize::new(0);

    fn count_slow() {
        SHOWN_SLOW.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn complete_request_does_not_need_client_disconnect() {
        let (mut client, server) = UnixStream::pair().unwrap();
        client.write_all(b"show\n").unwrap();
        let start = Instant::now();
        assert_eq!(read_request(server), b"show\n");
        assert!(start.elapsed() < REQUEST_DEADLINE);
    }

    #[test]
    fn request_parsing() {
        assert_eq!(show_count(b"show\n"), 1);
        assert_eq!(show_count(b"show\nshow\n"), 2);
        assert_eq!(show_count(b" show \r\nother\n"), 1);
        // An unfinished line is not a request.
        assert_eq!(show_count(b"show"), 0);
        assert_eq!(show_count(b"show\nsho"), 1);
        assert_eq!(show_count(b""), 0);
    }

    #[test]
    fn persistent_accept_errors_back_off_up_to_a_cap() {
        let fds = std::io::Error::from_raw_os_error(libc::EMFILE);
        let delays: Vec<_> = (0..12).map(|k| accept_backoff(&fds, k)).collect();
        assert_eq!(delays[0], Duration::from_millis(10));
        assert!(delays.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(delays[11], Duration::from_secs(1));
        assert_eq!(accept_backoff(&fds, u32::MAX), Duration::from_secs(1));
        for transient in [libc::EINTR, libc::ECONNABORTED] {
            let e = std::io::Error::from_raw_os_error(transient);
            assert_eq!(accept_backoff(&e, 5), Duration::ZERO);
        }
    }

    #[test]
    fn only_this_users_peer_is_an_instance() {
        assert!(is_mine(Some(1000), 1000));
        assert!(!is_mine(Some(1001), 1000));
        assert!(!is_mine(Some(0), 1000));
        assert!(!is_mine(None, 1000));
    }

    #[test]
    fn peer_is_this_user() {
        let name = format!("bubbleton-test-peer-{}", std::process::id());
        let (addr, _guard) = prepare(&name).unwrap();
        let listener = UnixListener::bind_addr(&addr).unwrap();
        let client = UnixStream::connect_addr(&addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        assert_eq!(peer_uid(&client), Some(my_uid()));
        assert_eq!(peer_uid(&server), Some(my_uid()));
        if let Some(path) = addr.as_pathname() {
            std::fs::remove_file(path).unwrap();
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn stale_socket_is_replaced_but_regular_files_are_preserved() {
        let name = format!("bubbleton-test-stale-{}", std::process::id());
        let addr = prepare(&name).unwrap().0;
        let path = addr.as_pathname().unwrap();
        // Simulate process exit without unlinking, including a previous run of this test.
        let _ = std::fs::remove_file(path);
        drop(UnixListener::bind_addr(&addr).unwrap());
        assert!(acquire_named(&name, || {}));
        assert!(!acquire_named(&name, || {}));
        std::fs::remove_file(path).unwrap();
        std::fs::write(path, "keep").unwrap();
        assert!(acquire_named(&name, || {}));
        assert_eq!(std::fs::read_to_string(path).unwrap(), "keep");
        std::fs::remove_file(path).unwrap();
    }

    /// A client that streams bytes without a newline is cut off after the deadline and the
    /// size limit, and a later `show` still arrives.
    #[test]
    fn endless_client_does_not_block_show() {
        let name = format!("bubbleton-test-slow-{}", std::process::id());
        assert!(acquire_named(&name, count_slow));
        let addr = prepare(&name).unwrap().0;
        let mut hog = UnixStream::connect_addr(&addr).unwrap();
        let writer = std::thread::spawn(move || {
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(4) {
                if hog.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        std::thread::sleep(Duration::from_millis(50));
        let t = Instant::now();
        assert!(!acquire_named(&name, count_slow));
        while SHOWN_SLOW.load(Ordering::SeqCst) == 0 && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(SHOWN_SLOW.load(Ordering::SeqCst), 1);
        assert!(t.elapsed() < Duration::from_secs(2), "show waited {:?}", t.elapsed());
        let _ = writer.join();
        if let Some(path) = addr.as_pathname() {
            std::fs::remove_file(path).unwrap();
        }
    }

    fn count() {
        SHOWN.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn second_acquire_signals_the_first() {
        let name = format!("bubbleton-test-{}", std::process::id());
        assert!(acquire_named(&name, count));
        assert!(!acquire_named(&name, count));
        let t = Instant::now();
        while SHOWN.load(Ordering::SeqCst) == 0 && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(SHOWN.load(Ordering::SeqCst), 1);
        if let Some(path) = prepare(&name).unwrap().0.as_pathname() {
            std::fs::remove_file(path).unwrap();
        }
    }
}
