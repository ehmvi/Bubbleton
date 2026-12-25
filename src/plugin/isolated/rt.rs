//! The audio thread's side of an isolated plugin. No allocation, no lock that can be held, and
//! no wait past the end of the callback.
use super::shared::{MAX_FRAMES, MAX_MIDI, futex_wait, futex_wake};
use super::{Process, Shared, watcher};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::Ordering::*;
use std::time::Duration;

/// Part of the period a callback may use up waiting for a plugin that does not answer.
const BUDGET: f64 = 0.95;
/// Even in a callback that starts late, a plugin gets this many times what it usually takes. A
/// healthy plugin is then never given up for a delay that is not its own.
const PATIENCE: u64 = 2;
/// The wait outside a callback of the audio backend (tests, offline use).
const NO_CLOCK: u64 = 1_000_000_000;
/// Samples of past input kept, per channel. The largest plugin latency a bypass can match.
const HISTORY: usize = 1 << 16;

/// Monotonic nanoseconds.
pub fn now_ns() -> u64 {
    // SAFETY: a valid timespec. Served without entering the kernel.
    let t = unsafe {
        let mut t: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t);
        t
    };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

/// The callback running on this thread.
#[derive(Clone, Copy, Default)]
pub struct Clock {
    /// When plugins must have answered. 0 outside a callback.
    end: u64,
    period: u64,
    /// Frames in the period.
    frames: usize,
    /// Time spent so far, over all callbacks, on plugins that did not answer in time.
    lost: u64,
    /// When the callback before this one finished, and `lost` at that time.
    last_end: u64,
    last_lost: u64,
    /// Realtime priority of this thread, and the callbacks left until it is looked up again.
    priority: u32,
    look_up: u32,
}

thread_local! {
    static CLOCK: Cell<Clock> = const {
        Cell::new(Clock {
            end: 0, period: 0, frames: 0, lost: 0, last_end: 0, last_lost: 0, priority: 0, look_up: 0
        })
    };
}

/// Audio thread, at the start of a callback of `frames` that began `late` frames ago.
pub fn callback_begin(late: u32, frames: usize, rate: f64) {
    if !super::enabled() || rate <= 0.0 {
        return;
    }
    let mut c = CLOCK.get();
    let ns = |frames: f64| (frames / rate * 1e9) as u64;
    c.period = ns(frames as f64);
    c.frames = frames;
    c.end = (now_ns() + ns(frames as f64 * BUDGET)).saturating_sub(ns(late as f64));
    // The audio server may grant the priority after the first callbacks.
    if c.look_up == 0 {
        let mut p = libc::sched_param { sched_priority: 0 };
        // SAFETY: a valid parameter block for the calling thread.
        unsafe { libc::sched_getparam(0, &mut p) };
        c.priority = p.sched_priority.max(0) as u32;
        c.look_up = 256;
    }
    c.look_up -= 1;
    CLOCK.set(c);
}

/// Audio thread, when the callback has nothing left to do.
pub fn callback_end() {
    let mut c = CLOCK.get();
    if c.end != 0 {
        c.end = 0;
        c.last_end = now_ns();
        c.last_lost = c.lost;
        CLOCK.set(c);
    }
}

/// The audio side of one device.
pub struct Audio {
    process: Option<Arc<Process>>,
    /// Past input, for the bypass: a ring of `HISTORY` samples per channel.
    history: [Box<[f32]>; 2],
    at: usize,
    /// MIDI not handed over yet.
    midi: arrayvec::ArrayVec<[u8; 3], MAX_MIDI>,
    /// Share of the plugin in the output, 0 (bypassed) to 1.
    wet: f32,
    fade: f32,
    /// Samples a new process still has to run before it is heard.
    prime: usize,
    /// The last output, and the step from it that is being smoothed out.
    last: [f32; 2],
    step: [f32; 2],
    step_left: f32,
    /// The longest time the plugin took lately.
    usual: u64,
    /// When this device was done in the last callback, with `Clock::lost` at that time, and what
    /// the callback needed after it. A callback longer than the engine's block comes in pieces:
    /// this is then about the first piece, and `after` covers the others.
    done_at: u64,
    lost_at: u64,
    after: u64,
}

impl Audio {
    pub fn new(rate: f64) -> Audio {
        let ring = || vec![0.0; HISTORY].into_boxed_slice();
        let mut a = Audio {
            process: None,
            history: [ring(), ring()],
            at: 0,
            midi: arrayvec::ArrayVec::new(),
            wet: 1.0,
            fade: 1.0,
            prime: 0,
            last: [0.0; 2],
            step: [0.0; 2],
            step_left: 0.0,
            usual: 0,
            done_at: 0,
            lost_at: 0,
            after: 0,
        };
        a.reset(rate);
        a
    }

    /// Forgets the sound so far. Not on the audio thread's time: no audio runs.
    pub fn reset(&mut self, rate: f64) {
        for h in &mut self.history {
            h.fill(0.0);
        }
        // 5 ms.
        self.fade = (rate * 0.005).max(1.0) as f32;
        self.wet = if self.process.is_some() || self.at == 0 {
            1.0
        } else {
            0.0
        };
        self.last = [0.0; 2];
        self.step_left = 0.0;
        self.prime = 0;
        self.midi.clear();
    }

    pub fn take_busy(&self) -> bool {
        self.process
            .as_ref()
            .is_some_and(|p| p.map.busy.load(Relaxed) != 0 && p.map.busy.swap(0, Acquire) != 0)
    }

    pub fn midi(&mut self, events: &[[u8; 3]]) {
        // A note-off or a pedal release must not be lost, or the note hangs.
        let release = |e: &[u8; 3]| match e[0] & 0xf0 {
            0x80 => true,
            0x90 => e[2] == 0,
            0xb0 => matches!(e[1], 64 | 120 | 123),
            _ => false,
        };
        for &e in events {
            if self.midi.try_push(e).is_err()
                && release(&e)
                && let Some(i) = self.midi.iter().position(|e| !release(e))
            {
                self.midi.remove(i);
                self.midi.push(e);
            }
        }
    }

    /// Takes a process that has finished loading, and gives the old one back to be freed.
    fn take_next(&mut self, s: &Shared) {
        let (Some(mut next), Some(mut retired)) = (s.next.try_lock(), s.retired.try_lock()) else {
            return;
        };
        if next.is_none() || retired.is_some() {
            return;
        }
        *retired = std::mem::replace(&mut self.process, next.take());
        self.usual = 0;
        let replaces = retired.is_some();
        self.midi.clear();
        // A plugin that replaces a dead one is heard once it plays the present, not the silence
        // its latency starts with. The first one has nothing to replace.
        if s.instrument.load(Relaxed) {
            self.prime = replaces.into();
        } else if replaces || self.wet < 1.0 {
            self.prime = s.latency.load(Relaxed) + 4 * self.fade as usize;
        }
    }

    pub fn process(&mut self, s: &Shared, l: &mut [f32], r: &mut [f32], sc: Option<(&[f32], &[f32])>) {
        self.take_next(s);
        let n = l.len().min(r.len());
        let mut off = 0;
        while off < n {
            let m = (n - off).min(MAX_FRAMES);
            let key = crate::device::sidechain_block(sc, off, m);
            self.block(s, &mut l[off..off + m], &mut r[off..off + m], key);
            off += m;
        }
        let c = CLOCK.get();
        if c.end != 0 && self.done_at <= c.last_end {
            // What came after this device last time, rising at once and falling slowly.
            // Waiting for a frozen plugin further on is no reason to hurry this one.
            let lost = c.last_lost.saturating_sub(self.lost_at);
            let after = c.last_end.saturating_sub(self.done_at).saturating_sub(lost);
            if self.done_at != 0 && after < c.period {
                self.after = after.max(self.after - self.after / 64);
            }
            self.done_at = now_ns();
            self.lost_at = c.lost;
        }
    }

    fn block(&mut self, s: &Shared, l: &mut [f32], r: &mut [f32], sc: Option<(&[f32], &[f32])>) {
        let n = l.len();
        let start = self.at;
        for (h, x) in self.history.iter_mut().zip([&*l, &*r]) {
            let first = n.min(HISTORY - start);
            h[start..start + first].copy_from_slice(&x[..first]);
            h[..n - first].copy_from_slice(&x[first..]);
        }
        self.at = (start + n) % HISTORY;
        let played = self.exchange(s, l, r, sc);
        let heard = played && self.prime == 0;
        if played {
            self.prime = self.prime.saturating_sub(n);
        }
        // The usual case: the plugin's sound, untouched.
        if heard && self.wet >= 1.0 && self.step_left <= 0.0 {
            if let (Some(&a), Some(&b)) = (l.last(), r.last()) {
                self.last = [a, b];
            }
            return;
        }
        let silent = s.instrument.load(Relaxed);
        let delay = s.latency.load(Relaxed).min(HISTORY - n);
        let ago = (start + HISTORY - delay) % HISTORY;
        let dry = |h: &[f32], i: usize| if silent { 0.0 } else { h[(ago + i) % HISTORY] };
        if !heard && self.wet > 0.0 {
            // The plugin's sound ends here without warning. Start where it stopped.
            for c in 0..2 {
                let step = self.last[c] - dry(&self.history[c], 0);
                self.step[c] = if step.is_finite() { step } else { 0.0 };
            }
            self.step_left = 1.0;
            self.wet = 0.0;
        }
        let rate = 1.0 / self.fade;
        for i in 0..n {
            if heard {
                self.wet = (self.wet + rate).min(1.0);
            }
            for (c, x) in [&mut *l, &mut *r].into_iter().enumerate() {
                let d = dry(&self.history[c], i);
                let w = if heard { x[i] } else { d };
                x[i] = d + (w - d) * self.wet + self.step[c] * self.step_left;
            }
            self.step_left = (self.step_left - rate).max(0.0);
        }
        if n > 0 {
            self.last = [l[n - 1], r[n - 1]];
        }
    }

    /// One block to the plugin and back. False when it did not come back: `l` and `r` are then
    /// unchanged.
    fn exchange(&mut self, s: &Shared, l: &mut [f32], r: &mut [f32], sc: Option<(&[f32], &[f32])>) -> bool {
        let Some(p) = &self.process else {
            self.midi.clear();
            return false;
        };
        if p.dead.load(Acquire) {
            // Its notes died with it.
            self.midi.clear();
            return false;
        }
        let sent = p.sent.load(Relaxed);
        if p.map.done.load(Acquire) != sent {
            // Still at an earlier block. The watcher was told then.
            s.late.fetch_add(1, Relaxed);
            return false;
        }
        let n = l.len();
        // SAFETY: the last block is done, so the buffers are ours until the next request. They
        // hold MAX_FRAMES and MAX_MIDI entries.
        unsafe {
            let put = |c, x: &[f32]| std::ptr::copy_nonoverlapping(x.as_ptr(), p.map.channel(c), n);
            put(0, l);
            put(1, r);
            if let Some((a, b)) = sc {
                put(2, a);
                put(3, b);
            }
            std::ptr::copy_nonoverlapping(self.midi.as_ptr(), p.map.midi(), self.midi.len());
        }
        let clock = CLOCK.get();
        p.map.midi_len.store(self.midi.len() as u32, Relaxed);
        p.map.frames.store(n as u32, Relaxed);
        p.map.sidechain.store(sc.is_some().into(), Relaxed);
        p.map.priority.store(clock.priority, Relaxed);
        self.midi.clear();
        let now = now_ns();
        let end = if clock.end == 0 {
            now + NO_CLOCK
        } else {
            // In a later piece, part of what follows the first one is already behind us.
            let past = if self.done_at > clock.last_end {
                now - self.done_at
            } else {
                0
            };
            let after = (self.after + self.after / 4).saturating_sub(past);
            // No more than half a period: a plugin too heavy for the period then misses blocks
            // alone, instead of making the whole mix late. A piece has its share of the period.
            let period = clock.period * n as u64 / clock.frames.max(n) as u64;
            let least = (self.usual * PATIENCE).clamp(period / 10, period / 2);
            clock.end.saturating_sub(after).max(now + least)
        };
        let id = sent.wrapping_add(1);
        p.sent_at.store(now, Release);
        p.sent.store(id, Release);
        p.map.request.store(id, Release);
        futex_wake(&p.map.request);
        loop {
            let done = p.map.done.load(Acquire);
            if done == id {
                break;
            }
            let time = now_ns();
            if p.dead.load(Acquire) || time >= end {
                let mut c = CLOCK.get();
                c.lost += time - now;
                CLOCK.set(c);
                s.late.fetch_add(1, Relaxed);
                watcher().wake();
                return false;
            }
            futex_wait(&p.map.done, done, Some(Duration::from_nanos(end - time)));
        }
        // Rises at once and falls slowly.
        let took = now_ns() - now;
        self.usual = took.max(self.usual - self.usual / 64);
        // SAFETY: the plugin's process is done with the buffers.
        unsafe {
            std::ptr::copy_nonoverlapping(p.map.channel(0), l.as_mut_ptr(), n);
            std::ptr::copy_nonoverlapping(p.map.channel(1), r.as_mut_ptr(), n);
        }
        true
    }
}
