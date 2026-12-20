//! Look-ahead peak limiter. Spec: `fx-dynamics-rack` sections 2.2 and 2.3.
use crate::dsp::gain::db_to_lin;

/// Stereo-linked look-ahead peak limiter: input gain, a delay line of [`lookahead`] samples, a
/// gain that falls linearly over that window and recovers exponentially, and a hard clamp at the
/// ceiling. Plain state; the device wraps it in a mutex.
#[derive(Debug, Default)]
pub struct Limiter {
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    /// Per-slot `max(|buf_l[i]|, |buf_r[i]|)`, padded to a multiple of 8 with zeros for fast rescan.
    abs_buf: Vec<f32>,
    pos: usize,
    /// Linked peak-hold value.
    hold: f32,
    /// Samples since `hold` was last raised or rescanned.
    cnt: usize,
    /// Gain applied to the delayed signal.
    env: f32,
    sr: f32,
    /// Cached `(gain_db, ceiling_db, release_ms)` bit patterns and derived `(g_in, c, rel)`.
    cached_key: [u32; 3],
    cached_val: [f32; 3],
    cache_valid: bool,
}

/// Look-ahead (and latency) in samples: `max(1, floor(0.0015 * sr))`.
pub fn lookahead(sr: f64) -> usize {
    ((sr * 0.0015).floor() as usize).max(1)
}

impl Limiter {
    /// An unprepared limiter. It passes audio through unchanged until [`Limiter::prepare`] is
    /// called (a choice: the device loader always prepares before processing).
    pub fn new() -> Limiter {
        Limiter {
            env: 1.0,
            ..Default::default()
        }
    }

    /// Allocates zeroed delay lines for `sr` and clears the whole limiter state.
    pub fn prepare(&mut self, sr: f64) {
        let n = lookahead(sr);
        self.buf_l = vec![0.0; n];
        self.buf_r = vec![0.0; n];
        self.abs_buf = vec![0.0; n.next_multiple_of(8)];
        self.pos = 0;
        self.cnt = 0;
        self.hold = 0.0;
        self.env = 1.0;
        self.sr = sr as f32;
        self.cache_valid = false;
    }

    /// Delay of the output in samples (0 before `prepare`).
    pub fn latency(&self) -> usize {
        self.buf_l.len()
    }

    /// Gain currently applied (1.0 = no reduction).
    pub fn env(&self) -> f32 {
        self.env
    }

    /// Processes `min(l.len(), r.len())` samples in place. Realtime safe.
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32], gain_db: f32, ceiling_db: f32, release_ms: f32) {
        let n_delay = self.buf_l.len();
        if n_delay == 0 {
            return;
        }
        let key = [gain_db.to_bits(), ceiling_db.to_bits(), release_ms.to_bits()];
        let [g_in, c, rel] = if self.cache_valid && self.cached_key == key {
            self.cached_val
        } else {
            let v = [
                db_to_lin(gain_db),
                db_to_lin(ceiling_db),
                (-1.0 / (release_ms * 0.001 * self.sr)).exp(),
            ];
            self.cached_key = key;
            self.cached_val = v;
            self.cache_valid = true;
            v
        };
        let step = 1.0 / n_delay as f32;
        let rel_add = 1.0 - rel;
        let mut pos = self.pos;
        let mut hold = self.hold;
        let mut hold_t = if hold > c { c / hold } else { 1.0 };
        let mut cnt = self.cnt;
        let mut env = self.env;
        let buf_l = &mut self.buf_l[..n_delay];
        let buf_r = &mut self.buf_r[..n_delay];
        let abs_buf = self.abs_buf.as_mut_slice();

        for (yl, yr) in l.iter_mut().zip(r.iter_mut()) {
            // A non-finite sample (NaN or ±inf from upstream, or a product that overflowed) is
            // read as silence before it touches any state: `NaN.max(-c)` would otherwise turn it
            // into full-scale DC, and a NaN or inf in the delay line, the held peak or the
            // envelope would stay there. Only finite values enter the state, so the limiter
            // needs no recovery step of its own.
            let xl = finite_or_zero(*yl * g_in);
            let xr = finite_or_zero(*yr * g_in);
            let dl = buf_l[pos];
            let dr = buf_r[pos];
            let a = xl.abs().max(xr.abs());
            buf_l[pos] = xl;
            buf_r[pos] = xr;
            abs_buf[pos] = a;
            pos += 1;
            if pos == n_delay {
                pos = 0;
            }

            if a >= hold {
                hold = a;
                hold_t = if hold > c { c / hold } else { 1.0 };
                cnt = 0;
            } else {
                cnt += 1;
                if cnt > n_delay {
                    // The held peak has left the window: take the largest sample still in it.
                    hold = max_slice(abs_buf);
                    hold_t = if hold > c { c / hold } else { 1.0 };
                    cnt = 0;
                }
            }

            let d_abs = dl.abs().max(dr.abs());
            let t = if d_abs <= hold {
                hold_t
            } else if d_abs > c {
                c / d_abs
            } else {
                1.0
            };
            env = if env > t {
                (env - step).max(t)
            } else {
                (rel_add + env * rel).min(t)
            };
            // max/min rather than clamp: a NaN ceiling from a bad state must not panic.
            *yl = (dl * env).max(-c).min(c);
            *yr = (dr * env).max(-c).min(c);
        }
        self.pos = pos;
        self.hold = hold;
        self.cnt = cnt;
        self.env = env;
    }
}

/// `x`, or 0 when `x` is NaN or infinite.
#[inline]
fn finite_or_zero(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

#[inline]
fn max_slice(a: &[f32]) -> f32 {
    let mut m = [0.0f32; 8];
    for c in a.as_chunks::<8>().0 {
        for i in 0..8 {
            if c[i] > m[i] {
                m[i] = c[i];
            }
        }
    }
    m[0].max(m[1])
        .max(m[2].max(m[3]))
        .max(m[4].max(m[5]).max(m[6].max(m[7])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(len: usize, amp: f32, freq: f32, sr: f32) -> Vec<f32> {
        (0..len)
            .map(|i| amp * (std::f32::consts::TAU * freq * i as f32 / sr).sin())
            .collect()
    }

    #[test]
    fn lookahead_length() {
        assert_eq!(lookahead(44100.0), 66);
        assert_eq!(lookahead(48000.0), 72);
        assert_eq!(lookahead(96000.0), 144);
        assert_eq!(lookahead(100.0), 1);
        let mut lim = Limiter::new();
        lim.prepare(48000.0);
        assert_eq!(lim.latency(), 72);
    }

    #[test]
    fn never_exceeds_ceiling() {
        for (ceiling_db, gain_db) in [(-0.3f32, 0.0f32), (-6.0, 12.0), (-24.0, 24.0), (0.0, 6.0)] {
            let c = db_to_lin(ceiling_db);
            for sr in [44100.0f64, 48000.0, 96000.0] {
                let mut lim = Limiter::new();
                lim.prepare(sr);
                let mut l = sine(8192, 4.0, 997.0, sr as f32);
                let mut r = sine(8192, 3.0, 55.0, sr as f32);
                // Impulses, one channel at a time, and a burst at the end.
                l[1000] = 20.0;
                r[3000] = -15.0;
                for v in &mut l[6000..6010] {
                    *v = 8.0;
                }
                for chunk in (0..l.len()).step_by(256) {
                    let e = (chunk + 256).min(l.len());
                    lim.process(&mut l[chunk..e], &mut r[chunk..e], gain_db, ceiling_db, 100.0);
                }
                assert!(l.iter().chain(&r).all(|v| v.abs() <= c), "ceiling {ceiling_db} sr {sr}");
            }
        }
    }

    #[test]
    fn envelope_alone_keeps_peaks_under_ceiling() {
        // The linear fall must finish before the peak leaves the delay line, so the clamp is only
        // a safety net: check dl * env directly.
        let mut lim = Limiter::new();
        lim.prepare(48000.0);
        let c = db_to_lin(-0.3);
        let input = sine(4096, 3.0, 440.0, 48000.0);
        let n = lim.latency();
        for i in 0..input.len() {
            let (mut l, mut r) = ([input[i]], [0.0]);
            lim.process(&mut l, &mut r, 0.0, -0.3, 50.0);
            if i >= n {
                assert!((input[i - n] * lim.env()).abs() <= c * 1.000_001, "sample {i}");
            }
        }
    }

    #[test]
    fn quiet_signal_is_only_delayed() {
        let sr = 44100.0;
        let mut lim = Limiter::new();
        lim.prepare(sr);
        let n = lookahead(sr);
        let input_l = sine(2000, 0.9, 440.0, sr as f32);
        let input_r = sine(2000, -0.5, 1234.0, sr as f32);
        let (mut l, mut r) = (input_l.clone(), input_r.clone());
        lim.process(&mut l, &mut r, 0.0, -0.3, 100.0);
        assert!(l[..n].iter().chain(&r[..n]).all(|&v| v == 0.0));
        assert_eq!(&l[n..], &input_l[..2000 - n]);
        assert_eq!(&r[n..], &input_r[..2000 - n]);
    }

    #[test]
    fn gain_applies() {
        let mut lim = Limiter::new();
        lim.prepare(48000.0);
        let input = sine(1000, 0.1, 300.0, 48000.0);
        let (mut l, mut r) = (input.clone(), input.clone());
        lim.process(&mut l, &mut r, 12.0, -0.3, 100.0);
        let g = 10f32.powf(12.0 / 20.0);
        for i in 72..1000 {
            assert_eq!(l[i], input[i - 72] * g);
            assert_eq!(r[i], input[i - 72] * g);
        }
    }

    #[test]
    fn attack_and_release_follow_the_formula() {
        let sr = 48000.0;
        let n = 72usize;
        let release_ms = 20.0f32;
        let rel = (-1.0 / (release_ms * 0.001 * sr as f32)).exp();
        let mut lim = Limiter::new();
        lim.prepare(sr);
        let mut env = Vec::new();
        let mut out = Vec::new();
        for i in 0..2000 {
            let (mut l, mut r) = ([if i == 0 { 2.0 } else { 0.0 }], [0.0]);
            lim.process(&mut l, &mut r, 0.0, 0.0, release_ms);
            env.push(lim.env());
            out.push(l[0]);
        }
        // Linear fall of 1/N per sample to the target 1/2, reached after N/2 samples.
        for (i, &e) in env.iter().enumerate().take(36) {
            assert!((e - (1.0 - (i + 1) as f32 / n as f32)).abs() < 1e-5, "fall {i}");
        }
        assert!(env[36..=n].iter().all(|&e| e == 0.5));
        // The impulse leaves the delay line at sample N, scaled to the ceiling exactly.
        assert_eq!(out[n], 1.0);
        assert!(out.iter().enumerate().all(|(i, &v)| i == n || v == 0.0));
        // The hold is rescanned at sample N + 1 (age > N); then 1 - env shrinks by `rel` per sample.
        let mut expect = 0.5f32;
        for (k, &e) in env.iter().enumerate().skip(n + 1) {
            expect = 1.0 - (1.0 - expect) * rel;
            assert!((e - expect).abs() < 1e-5, "release {k}: {e} vs {expect}");
        }
        assert!(env[n + 1 + 960] > 1.0 - 0.5 * (-1.0f32).exp() - 1e-4);
    }

    #[test]
    fn prepare_resets_state() {
        let mut lim = Limiter::new();
        lim.prepare(48000.0);
        let (mut l, mut r) = ([5.0f32; 64], [5.0f32; 64]);
        lim.process(&mut l, &mut r, 0.0, -0.3, 100.0);
        assert!(lim.env() < 1.0);
        lim.prepare(44100.0);
        assert_eq!(lim.env(), 1.0);
        let (mut l, mut r) = ([0.1f32; 100], [0.1f32; 100]);
        lim.process(&mut l, &mut r, 0.0, -0.3, 100.0);
        assert!(l[..66].iter().all(|&v| v == 0.0));
        assert!(l[66..].iter().all(|&v| v == 0.1));
    }

    #[test]
    fn gain_reduction_is_ceiling_over_peak() {
        // A steady 2.0 against a 0 dB ceiling settles at env = 1/2 (-6.02 dB of reduction) once
        // the linear fall of 1/N per sample is done.
        let mut lim = Limiter::new();
        lim.prepare(48000.0);
        let (mut l, mut r) = ([2.0f32; 40], [0.0f32; 40]);
        lim.process(&mut l, &mut r, 0.0, 0.0, 100.0);
        assert_eq!(lim.env(), 0.5);
        // With input gain: 0.25 * (+12 dB) against -6 dB.
        let mut lim = Limiter::new();
        lim.prepare(48000.0);
        let (mut l, mut r) = ([0.0f32; 400], [0.25f32; 400]);
        lim.process(&mut l, &mut r, 12.0, -6.0, 100.0);
        let want = db_to_lin(-6.0) / (0.25 * db_to_lin(12.0));
        assert!((lim.env() - want).abs() < 1e-6);
        assert!(r[300..].iter().all(|v| (v - db_to_lin(-6.0)).abs() < 1e-6));
    }

    #[test]
    fn release_time_scales_with_sample_rate() {
        // Same Release in ms: after `release_ms` of silence past the rescan, 1 - env has shrunk
        // by e at every rate, i.e. twice as many samples at 96 kHz as at 48 kHz.
        for sr in [48000.0f64, 96000.0] {
            let n = lookahead(sr);
            let mut lim = Limiter::new();
            lim.prepare(sr);
            let (mut l, mut r) = ([4.0f32], [0.0f32]);
            lim.process(&mut l, &mut r, 0.0, 0.0, 100.0);
            let mut zl = vec![0.0f32; n];
            let mut zr = vec![0.0f32; n];
            lim.process(&mut zl, &mut zr, 0.0, 0.0, 100.0);
            assert_eq!(lim.env(), 0.25);
            let tau = (0.1 * sr) as usize;
            let mut zl = vec![0.0f32; tau + 1];
            let mut zr = vec![0.0f32; tau + 1];
            lim.process(&mut zl, &mut zr, 0.0, 0.0, 100.0);
            let left = 1.0 - lim.env();
            assert!((left - 0.75 * (-1.0f32).exp()).abs() < 1e-3, "sr {sr}: {left}");
            // Back to unity (within 0.01 dB) after about 9 time constants.
            let mut zl = vec![0.0f32; 8 * tau];
            let mut zr = vec![0.0f32; 8 * tau];
            lim.process(&mut zl, &mut zr, 0.0, 0.0, 100.0);
            assert!(lim.env() > db_to_lin(-0.01));
        }
    }

    #[test]
    fn block_size_does_not_matter() {
        let input = sine(3000, 2.5, 220.0, 48000.0);
        let run = |block: usize| {
            let mut lim = Limiter::new();
            lim.prepare(48000.0);
            let (mut l, mut r) = (input.clone(), input.clone());
            let buf_ptr = lim.buf_l.as_ptr();
            for (cl, cr) in l.chunks_mut(block).zip(r.chunks_mut(block)) {
                lim.process(cl, cr, 0.0, -0.3, 30.0);
            }
            // The delay lines are never reallocated while processing.
            assert_eq!(lim.buf_l.as_ptr(), buf_ptr);
            l
        };
        let whole = run(3000);
        assert_eq!(run(1), whole);
        assert_eq!(run(4096), whole);
        assert_eq!(run(64), whole);
    }

    #[test]
    fn unequal_lengths_use_the_shorter() {
        let mut lim = Limiter::new();
        lim.prepare(48000.0);
        let (mut l, mut r) = ([1.0f32; 10], [1.0f32; 4]);
        lim.process(&mut l, &mut r, 0.0, -0.3, 100.0);
        assert!(l[..4].iter().all(|&v| v == 0.0));
        assert!(l[4..].iter().all(|&v| v == 1.0));
    }

    #[test]
    fn unprepared_passes_through() {
        let mut lim = Limiter::new();
        let (mut l, mut r) = ([3.0f32; 4], [-3.0f32; 4]);
        lim.process(&mut l, &mut r, 6.0, -0.3, 100.0);
        assert_eq!((l, r), ([3.0; 4], [-3.0; 4]));
    }

    #[test]
    fn nan_input_does_not_become_full_scale_dc() {
        let mut lim = Limiter::new();
        lim.prepare(48000.0);
        let n = lim.latency();
        let (mut l, mut r) = (vec![f32::NAN; 2 * n], vec![0.0f32; 2 * n]);
        lim.process(&mut l, &mut r, 0.0, -0.3, 100.0);
        assert!(l[n..].iter().all(|v| v.is_nan() || *v == 0.0), "{:?}", &l[n..n + 4]);
    }

    #[test]
    fn non_finite_input_reads_as_silence() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX] {
            let mut lim = Limiter::new();
            lim.prepare(48000.0);
            let n = lim.latency();
            // f32::MAX overflows to inf under +24 dB of input gain.
            let (mut l, mut r) = (vec![bad; 3 * n], vec![0.25f32; 3 * n]);
            lim.process(&mut l, &mut r, 24.0, -0.3, 100.0);
            assert!(l.iter().all(|&v| v == 0.0), "{bad}: {:?}", &l[n..n + 4]);
            assert!(r.iter().all(|v| v.is_finite()), "{bad}");
            assert!((0.0..=1.0).contains(&lim.env()), "{bad}");
        }
    }

    #[test]
    fn recovers_after_a_nan_burst() {
        let sr = 48000.0;
        let n = lookahead(sr);
        let input = sine(4000, 0.5, 440.0, sr as f32);
        let mut lim = Limiter::new();
        lim.prepare(sr);
        let (mut l, mut r) = (vec![f32::NAN; 500], vec![f32::INFINITY; 500]);
        lim.process(&mut l, &mut r, 0.0, -0.3, 100.0);
        assert!(l.iter().chain(&r).all(|&v| v == 0.0));
        assert_eq!((lim.hold, lim.env()), (0.0, 1.0));
        // A quiet signal then passes exactly as through a fresh limiter: nothing of the burst
        // is left in the delay line, the held peak or the envelope.
        let (mut l, mut r) = (input.clone(), input.clone());
        lim.process(&mut l, &mut r, 0.0, -0.3, 100.0);
        assert!(l[..n].iter().all(|&v| v == 0.0));
        assert_eq!(&l[n..], &input[..input.len() - n]);
        assert_eq!(lim.env(), 1.0);
    }
}
