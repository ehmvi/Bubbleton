//! Small shared helpers.
use std::sync::atomic::{AtomicU32, Ordering};

/// An `f32` stored in an atomic cell (bit pattern in an `AtomicU32`). Lock-free on every thread.
#[derive(Debug, Default)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub const fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
    pub fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed)
    }
    /// Stores `v` and returns the previous value.
    pub fn swap(&self, v: f32) -> f32 {
        f32::from_bits(self.0.swap(v.to_bits(), Ordering::Relaxed))
    }
    /// Raises the cell to `v` if `v` is larger. Only valid for values >= 0 (peaks), where the
    /// ordering of the bit patterns equals the ordering of the floats.
    pub fn raise(&self, v: f32) {
        self.0.fetch_max(v.to_bits(), Ordering::Relaxed);
    }
}

/// Runs `f` on a new thread named `name` and waits for its result until `timeout`. `None`
/// when it did not finish in time (the thread is left to finish on its own, or never) or
/// could not be started. For the exit path, where waiting on a plugin or the audio server
/// must never keep the program from ending.
pub fn run_bounded<R: Send + 'static>(
    name: &str,
    timeout: std::time::Duration,
    f: impl FnOnce() -> R + Send + 'static,
) -> Option<R> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let _ = tx.send(f());
        })
        .ok()?;
    rx.recv_timeout(timeout).ok()
}

#[cfg(test)]
mod tests {
    use super::run_bounded;
    use std::time::{Duration, Instant};

    #[test]
    fn bounded_run_returns_the_result_or_gives_up() {
        assert_eq!(run_bounded("t", Duration::from_secs(5), || 7), Some(7));
        let t0 = Instant::now();
        let r = run_bounded("t", Duration::from_millis(50), || {
            std::thread::sleep(Duration::from_secs(3))
        });
        assert_eq!(r, None);
        assert!(t0.elapsed() < Duration::from_secs(1));
    }
}
