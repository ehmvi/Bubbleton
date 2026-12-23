//! What the mixer and a plugin's process share: one block of memory for the audio and the
//! flags, and a socket for everything that may take time.
use std::io::{Error, ErrorKind};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::sync::atomic::AtomicU32;
use std::time::{Duration, Instant};

/// Largest block handed over at once. Longer ones are split.
pub const MAX_FRAMES: usize = 8192;
/// As many as `Processor::midi` takes.
pub const MAX_MIDI: usize = 256;
/// Largest message, a guard against a length made up by a damaged plugin process.
const MAX_MESSAGE: usize = 1 << 28;

/// The memory both processes map. The mixer trusts nothing in it: a plugin that writes over it
/// can only spoil its own sound.
#[repr(C)]
struct Block {
    flags: Flags,
    midi: [[u8; 3]; MAX_MIDI],
    /// Main left and right, processed in place, then the detector input.
    audio: [[f32; MAX_FRAMES]; 4],
}

/// What both sides may read and write at any time.
#[repr(C)]
pub struct Flags {
    /// Number of the last block handed over, written by the mixer. A futex.
    pub request: AtomicU32,
    /// Number of the last block finished, written by the plugin's process. A futex.
    pub done: AtomicU32,
    pub frames: AtomicU32,
    pub midi_len: AtomicU32,
    pub sidechain: AtomicU32,
    /// Realtime priority of the mixer's audio thread, 0 when it has none.
    pub priority: AtomicU32,
    pub latency: AtomicU32,
    pub has_sidechain: AtomicU32,
    pub editor_open: AtomicU32,
    /// Set by the plugin's process and taken by the mixer.
    pub busy: AtomicU32,
    pub edited: AtomicU32,
}

/// A mapping of [`Block`].
pub struct Map(*mut Block);

// SAFETY: the flags are atomics. The buffers change hands with `request` and `done`.
unsafe impl Send for Map {}
unsafe impl Sync for Map {}

impl Map {
    /// Creates the memory. The descriptor is for the plugin's process.
    pub fn create() -> std::io::Result<(Map, OwnedFd)> {
        // SAFETY: plain syscalls with checked results.
        let fd = unsafe {
            let fd = libc::memfd_create(
                c"bubbleton-plugin".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            );
            if fd < 0 {
                return Err(Error::last_os_error());
            }
            OwnedFd::from_raw_fd(fd)
        };
        if unsafe { libc::ftruncate(fd.as_raw_fd(), size_of::<Block>() as libc::off_t) } < 0 {
            return Err(Error::last_os_error());
        }
        // Memory cut short by the plugin's process would crash the mixer.
        let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals) } < 0 {
            return Err(Error::last_os_error());
        }
        Ok((Map::open(&fd)?, fd))
    }

    /// Maps and touches every page, so that the audio threads never fault on it.
    pub fn open(fd: &OwnedFd) -> std::io::Result<Map> {
        // SAFETY: a fresh shared mapping of a file at least this long.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size_of::<Block>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_POPULATE,
                fd.as_raw_fd(),
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        Ok(Map(p.cast()))
    }

    /// Channel `c` of the audio. Only the side that holds the block may use it.
    pub fn channel(&self, c: usize) -> *mut f32 {
        assert!(c < 4);
        // SAFETY: inside the mapping.
        unsafe { (&raw mut (*self.0).audio).cast::<f32>().add(c * MAX_FRAMES) }
    }

    pub fn midi(&self) -> *mut [u8; 3] {
        // SAFETY: inside the mapping.
        unsafe { (&raw mut (*self.0).midi).cast() }
    }
}

impl std::ops::Deref for Map {
    type Target = Flags;
    fn deref(&self) -> &Flags {
        // SAFETY: atomics, valid for the life of the mapping.
        unsafe { &(*self.0).flags }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: our own mapping, unused from here on.
        unsafe { libc::munmap(self.0.cast(), size_of::<Block>()) };
    }
}

/// Sleeps while `cell` holds `old`, at most `limit`. May return early.
pub fn futex_wait(cell: &AtomicU32, old: u32, limit: Option<Duration>) {
    let t = limit.map(|d| libc::timespec {
        tv_sec: d.as_secs() as libc::time_t,
        tv_nsec: d.subsec_nanos() as _,
    });
    let t = t.as_ref().map_or(std::ptr::null(), |t| t as *const libc::timespec);
    // SAFETY: an aligned shared word and a valid or null timeout.
    unsafe { libc::syscall(libc::SYS_futex, cell.as_ptr(), libc::FUTEX_WAIT, old, t) };
}

pub fn futex_wake(cell: &AtomicU32) {
    // SAFETY: an aligned shared word.
    unsafe { libc::syscall(libc::SYS_futex, cell.as_ptr(), libc::FUTEX_WAKE, 1) };
}

/// Requests, in the first byte of a message. `LOAD` to `STATE` are answered.
pub mod op {
    pub const LOAD: u8 = 0;
    pub const PREPARE: u8 = 1;
    pub const SET_STATE: u8 = 2;
    pub const STATE: u8 = 3;
    pub const OPEN_EDITOR: u8 = 4;
    pub const CLOSE_EDITOR: u8 = 5;
    pub const SIDECHAIN: u8 = 6;
    pub const HIDE: u8 = 7;
    pub const SHOW: u8 = 8;
}

/// `op, id, length, bytes`. The answer to a request carries its `op` and `id`.
#[derive(Debug, PartialEq)]
pub struct Message {
    pub op: u8,
    pub id: u32,
    pub bytes: Vec<u8>,
}

/// Waits for `events` on the descriptor. Looks once even when `end` has passed.
fn ready(fd: BorrowedFd, events: i16, end: Option<Instant>) -> std::io::Result<()> {
    loop {
        let left = end.map(|end| end.saturating_duration_since(Instant::now()));
        let ms = left.map_or(-1, |t| t.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32);
        let mut p = libc::pollfd {
            fd: fd.as_raw_fd(),
            events,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        match unsafe { libc::poll(&mut p, 1, ms) } {
            0 if ms == 0 => return Err(ErrorKind::TimedOut.into()),
            0 => {}
            r if r > 0 => return Ok(()),
            _ => {
                let e = Error::last_os_error();
                if e.kind() != ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }
    }
}

/// Sends a whole message before `end`. A message cut in the middle leaves the socket useless:
/// that is a broken pipe, not a delay.
pub fn send(fd: BorrowedFd, op: u8, id: u32, bytes: &[u8], end: Option<Instant>) -> std::io::Result<()> {
    let len = u32::try_from(bytes.len()).map_err(|_| ErrorKind::InvalidInput)?;
    let mut message = Vec::with_capacity(9 + bytes.len());
    message.push(op);
    message.extend_from_slice(&id.to_le_bytes());
    message.extend_from_slice(&len.to_le_bytes());
    message.extend_from_slice(bytes);
    let mut sent = 0;
    while sent < message.len() {
        let rest = &message[sent..];
        let flags = libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT;
        // SAFETY: a valid buffer.
        let n = unsafe { libc::send(fd.as_raw_fd(), rest.as_ptr().cast(), rest.len(), flags) };
        if n >= 0 {
            sent += n as usize;
            continue;
        }
        let e = Error::last_os_error();
        let waited = match e.kind() {
            ErrorKind::Interrupted => Ok(()),
            ErrorKind::WouldBlock => ready(fd, libc::POLLOUT, end),
            _ => Err(e),
        };
        waited.map_err(|e| if sent > 0 { ErrorKind::BrokenPipe.into() } else { e })?;
    }
    Ok(())
}

/// Collects messages from the socket. A message cut by a deadline is completed by a later call.
#[derive(Default)]
pub struct Reader {
    got: Vec<u8>,
}

impl Reader {
    pub fn next(&mut self, fd: BorrowedFd, end: Option<Instant>) -> std::io::Result<Message> {
        loop {
            if let Some((head, rest)) = self.got.split_first_chunk::<9>() {
                let word = |i: usize| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
                let (op, id, len) = (head[0], word(1), word(5) as usize);
                if len > MAX_MESSAGE {
                    return Err(ErrorKind::InvalidData.into());
                }
                if rest.len() >= len {
                    let bytes = rest[..len].to_vec();
                    self.got.drain(..9 + len);
                    return Ok(Message { op, id, bytes });
                }
            }
            ready(fd, libc::POLLIN, end)?;
            let mut chunk = [0u8; 65536];
            // SAFETY: a valid buffer of the given length.
            let n = unsafe {
                libc::recv(
                    fd.as_raw_fd(),
                    chunk.as_mut_ptr().cast(),
                    chunk.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            match n {
                0 => return Err(ErrorKind::UnexpectedEof.into()),
                n if n > 0 => self.got.extend_from_slice(&chunk[..n as usize]),
                _ => {
                    let e = Error::last_os_error();
                    if !matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) {
                        return Err(e);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::Ordering;

    #[test]
    fn both_mappings_show_the_same_memory() {
        let (a, fd) = Map::create().unwrap();
        let b = Map::open(&fd).unwrap();
        a.latency.store(7, Ordering::Relaxed);
        // SAFETY: one thread uses both mappings.
        unsafe { *a.channel(3).add(MAX_FRAMES - 1) = 0.5 };
        assert_eq!(b.latency.load(Ordering::Relaxed), 7);
        assert_eq!(unsafe { *b.channel(3).add(MAX_FRAMES - 1) }, 0.5);
        // The other process cannot take the memory away.
        assert_eq!(unsafe { libc::ftruncate(fd.as_raw_fd(), 0) }, -1);
    }

    fn soon() -> Option<Instant> {
        Some(Instant::now() + Duration::from_millis(20))
    }

    #[test]
    fn a_message_cut_by_a_deadline_is_completed_later() {
        let (mut a, b) = UnixStream::pair().unwrap();
        a.write_all(&[op::STATE, 5, 0, 0, 0, 3, 0, 0, 0, 1]).unwrap();
        let mut r = Reader::default();
        assert_eq!(r.next(b.as_fd(), soon()).unwrap_err().kind(), ErrorKind::TimedOut);
        a.write_all(&[2, 3, op::HIDE]).unwrap();
        let bytes = vec![1, 2, 3];
        // Data that already came is read even past the deadline.
        let late = Some(Instant::now());
        assert_eq!(
            r.next(b.as_fd(), late).unwrap(),
            Message {
                op: op::STATE,
                id: 5,
                bytes
            }
        );
        drop(a);
        assert_eq!(r.next(b.as_fd(), soon()).unwrap_err().kind(), ErrorKind::UnexpectedEof);
    }

    #[test]
    fn an_absurd_length_is_refused() {
        let (mut a, b) = UnixStream::pair().unwrap();
        a.write_all(&[0, 0, 0, 0, 0, 255, 255, 255, 255]).unwrap();
        let e = Reader::default().next(b.as_fd(), None).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn a_reader_that_stops_breaks_a_large_message_but_only_delays_a_small_one() {
        let (a, _b) = UnixStream::pair().unwrap();
        let cut = send(a.as_fd(), op::SET_STATE, 1, &vec![0; 1 << 24], soon());
        assert_eq!(cut.unwrap_err().kind(), ErrorKind::BrokenPipe);
        let full = send(a.as_fd(), op::STATE, 2, &[], soon());
        assert_eq!(full.unwrap_err().kind(), ErrorKind::TimedOut);
    }
}
