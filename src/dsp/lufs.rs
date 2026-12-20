//! Short-term loudness meter (K-weighting, 100 ms blocks, 3 s window, ungated).
//! Spec: `engine` section 2.13 (LUFS).

/// Number of 100 ms blocks in the window (3 s).
pub const RING: usize = 30;

/// Biquad coefficients `[b0, b1, b2, a1, a2]` (a0 already divided out where the spec says so).
type Coefs = [f64; 5];

/// Bilinear prewarp `tan(w)` for a corner at `w = π·f0/fs` radians.
///
/// The bilinear design is stable for exactly `0 < w < π/2`, i.e. a corner below Nyquist; at
/// `w ≥ π/2` (rates up to twice the corner: 3364 Hz for the shelf, 76 Hz for the high-pass) the
/// tangent turns negative or infinite and a pole leaves the unit circle. A corner above 0.9 of
/// Nyquist is therefore designed at 0.9 of Nyquist, which keeps the poles well inside the circle
/// near the edge too and changes nothing at real rates (above 3738 Hz). The floor keeps `k²`
/// representable next to 1 (else a pole rounds onto the circle at DC) at rates above 100 MHz,
/// and also serves negative rates; NaN (no rate) takes the ceiling.
fn prewarp(w: f64) -> f64 {
    const W_MIN: f64 = 1e-6;
    const W_MAX: f64 = 0.45 * std::f64::consts::PI;
    (if w.is_nan() { W_MAX } else { w.clamp(W_MIN, W_MAX) }).tan()
}

/// K-weighting stage 1 (high shelf) for sample rate `fs`. Stable at every `fs` (see [`prewarp`]).
pub fn shelf_coefs(fs: f64) -> Coefs {
    let k = prewarp(5284.078578647628 / fs);
    let q = 0.7071752369554196;
    let vh = 1.5848647011308556;
    let vb = 1.2587209302325617;
    let a0 = 1.0 + k / q + k * k;
    [
        (vh + vb * k / q + k * k) / a0,
        2.0 * (k * k - vh) / a0,
        (vh - vb * k / q + k * k) / a0,
        2.0 * (k * k - 1.0) / a0,
        (1.0 - k / q + k * k) / a0,
    ]
}

/// K-weighting stage 2 (RLB high-pass) for sample rate `fs`. The numerator is not normalised.
/// Stable at every `fs` (see [`prewarp`]).
pub fn highpass_coefs(fs: f64) -> Coefs {
    let k = prewarp(119.8061151453059 / fs);
    let q = 0.5003270373238773;
    let a0 = 1.0 + k / q + k * k;
    [1.0, -2.0, 1.0, 2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0]
}

/// Precomputed 4-sample lookahead coefficients for a 2nd-order IIR denominator `1 + a1*z^-1 + a2*z^-2`.
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy, Debug)]
struct Lookahead {
    /// Impulse response `[h1, h2, h3]` (`h0 = 1`).
    h: [f64; 3],
    /// Zero-input response weights on `y[-1]` for samples `0..4`.
    c1: [f64; 4],
    /// Zero-input response weights on `y[-2]` for samples `0..4`.
    c2: [f64; 4],
}

#[cfg(target_arch = "x86_64")]
impl Lookahead {
    fn from_poles(a1: f64, a2: f64) -> Lookahead {
        let h1 = -a1;
        let h2 = -a1 * h1 - a2;
        let h3 = -a1 * h2 - a2 * h1;
        let c1_0 = -a1;
        let c2_0 = -a2;
        let c1_1 = -a1 * c1_0 - a2;
        let c2_1 = -a1 * c2_0;
        let c1_2 = -a1 * c1_1 - a2 * c1_0;
        let c2_2 = -a1 * c2_1 - a2 * c2_0;
        let c1_3 = -a1 * c1_2 - a2 * c1_1;
        let c2_3 = -a1 * c2_2 - a2 * c2_1;
        Lookahead {
            h: [h1, h2, h3],
            c1: [c1_0, c1_1, c1_2, c1_3],
            c2: [c2_0, c2_1, c2_2, c2_3],
        }
    }
}

/// Short-term loudness of one stereo strip. Allocation-free after `new`.
#[derive(Clone, Debug)]
pub struct Lufs {
    shelf: Coefs,
    hp: Coefs,
    #[cfg(target_arch = "x86_64")]
    shelf_la: Lookahead,
    #[cfg(target_arch = "x86_64")]
    hp_la: Lookahead,
    /// Direct Form I states `[L, R]`: shelf input history, shelf output (= hp input) history,
    /// and hp output history (`*1` = previous sample, `*2` = two samples ago).
    sx1: [f64; 2],
    sx2: [f64; 2],
    sy1: [f64; 2],
    sy2: [f64; 2],
    hy1: [f64; 2],
    hy2: [f64; 2],
    /// True while all filter states are zero (allows skipping biquads on known silence).
    silent: bool,
    #[cfg(target_arch = "x86_64")]
    use_avx2: bool,
    ring: [f64; RING],
    idx: usize,
    acc: f64,
    count: usize,
    block_len: usize,
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn has_avx2_fma() -> bool {
    std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
}

impl Lufs {
    pub fn new(fs: f64) -> Lufs {
        let shelf = shelf_coefs(fs);
        let hp = highpass_coefs(fs);
        Lufs {
            #[cfg(target_arch = "x86_64")]
            shelf_la: Lookahead::from_poles(shelf[3], shelf[4]),
            #[cfg(target_arch = "x86_64")]
            hp_la: Lookahead::from_poles(hp[3], hp[4]),
            shelf,
            hp,
            sx1: [0.0; 2],
            sx2: [0.0; 2],
            sy1: [0.0; 2],
            sy2: [0.0; 2],
            hy1: [0.0; 2],
            hy2: [0.0; 2],
            silent: true,
            #[cfg(target_arch = "x86_64")]
            use_avx2: has_avx2_fma(),
            ring: [0.0; RING],
            idx: 0,
            acc: 0.0,
            count: 0,
            block_len: ((fs / 10.0).floor() as usize).max(1),
        }
    }

    fn zero_state(&mut self) {
        self.sx1 = [0.0; 2];
        self.sx2 = [0.0; 2];
        self.sy1 = [0.0; 2];
        self.sy2 = [0.0; 2];
        self.hy1 = [0.0; 2];
        self.hy2 = [0.0; 2];
        self.silent = true;
    }

    /// Clears filter states, the block accumulator and the ring (as after a rebuild).
    pub fn reset(&mut self) {
        self.zero_state();
        self.ring = [0.0; RING];
        self.idx = 0;
        self.acc = 0.0;
        self.count = 0;
    }

    #[inline]
    fn finish_block(&mut self) -> f32 {
        let mean = self.acc / self.block_len as f64;
        // A NaN or infinite sample would stay in the filter states for ever: such a
        // block counts as silence and the filters start again.
        if !mean.is_finite() {
            self.zero_state();
            self.ring[self.idx] = 0.0;
        } else {
            self.ring[self.idx] = mean;
        }
        self.idx = if self.idx + 1 == RING { 0 } else { self.idx + 1 };
        self.acc = 0.0;
        self.count = 0;
        self.value()
    }

    /// Feeds post-fader samples. Returns the newest short-term loudness if at least one 100 ms
    /// block completed during this call: `10·log10(mean) − 0.691`, or −inf when the 30-block
    /// mean square is not above 1e-10.
    pub fn process(&mut self, l: &[f32], r: &[f32]) -> Option<f32> {
        let len = l.len().min(r.len());
        if len == 0 {
            return None;
        }
        self.silent = false;
        let mut out = None;
        let mut off = 0;
        while off < len {
            let chunk = (len - off).min(self.block_len - self.count);
            self.acc += self.run_chunk(&l[off..off + chunk], &r[off..off + chunk]);
            self.count += chunk;
            off += chunk;
            if self.count == self.block_len {
                out = Some(self.finish_block());
            }
        }
        out
    }

    /// Feeds `n` samples of exact silence (e.g. a muted strip). Once the filter tail has decayed
    /// below -360 dB, advances the 100 ms ring without running the biquads.
    pub fn process_silence(&mut self, mut n: usize) -> Option<f32> {
        if n == 0 {
            return None;
        }
        let mut out = None;
        if !self.silent {
            const ZEROS: [f32; 128] = [0.0; 128];
            while n > 0 && !self.silent {
                let k = n.min(ZEROS.len());
                if let Some(v) = self.process(&ZEROS[..k], &ZEROS[..k]) {
                    out = Some(v);
                }
                n -= k;
                let max_z = self
                    .sx1
                    .iter()
                    .chain(&self.sx2)
                    .chain(&self.sy1)
                    .chain(&self.sy2)
                    .chain(&self.hy1)
                    .chain(&self.hy2)
                    .fold(0.0f64, |m, &v| m.max(v.abs()));
                if max_z <= 1e-18 {
                    self.zero_state();
                }
            }
        }
        if n > 0 {
            let total = self.count + n;
            if total < self.block_len {
                self.count = total;
            } else {
                let blocks = total / self.block_len;
                self.count = total - blocks * self.block_len;
                // First completed block may hold leftover energy from before silence started.
                let first_mean = if self.acc.is_finite() {
                    self.acc / self.block_len as f64
                } else {
                    0.0
                };
                self.acc = 0.0;
                self.ring[self.idx] = first_mean;
                self.idx = if self.idx + 1 == RING { 0 } else { self.idx + 1 };
                for _ in 1..blocks.min(RING + 1) {
                    self.ring[self.idx] = 0.0;
                    self.idx = if self.idx + 1 == RING { 0 } else { self.idx + 1 };
                }
                if blocks > RING + 1 {
                    self.idx = (self.idx + (blocks - (RING + 1))) % RING;
                }
                out = Some(self.value());
            }
        }
        out
    }

    #[cfg(not(target_arch = "x86_64"))]
    #[inline]
    fn run_chunk(&mut self, l: &[f32], r: &[f32]) -> f64 {
        self.run_scalar(l, r)
    }

    #[cfg(target_arch = "x86_64")]
    #[inline]
    fn run_chunk(&mut self, l: &[f32], r: &[f32]) -> f64 {
        let mut acc = 0.0f64;
        let mut i = 0;
        if self.use_avx2 && l.len() >= 4 {
            let n4 = l.len() & !3;
            // SAFETY: AVX2+FMA detected at construction; `n4 <= l.len() == r.len()`.
            // Processing L then R keeps live YMM registers well below 16 (zero spills).
            acc = unsafe {
                run_channel_avx2(
                    &self.shelf,
                    &self.shelf_la,
                    &self.hp_la,
                    &mut self.sx1[0],
                    &mut self.sx2[0],
                    &mut self.sy1[0],
                    &mut self.sy2[0],
                    &mut self.hy1[0],
                    &mut self.hy2[0],
                    &l[..n4],
                ) + run_channel_avx2(
                    &self.shelf,
                    &self.shelf_la,
                    &self.hp_la,
                    &mut self.sx1[1],
                    &mut self.sx2[1],
                    &mut self.sy1[1],
                    &mut self.sy2[1],
                    &mut self.hy1[1],
                    &mut self.hy2[1],
                    &r[..n4],
                )
            };
            i = n4;
        }
        if i < l.len() {
            acc += self.run_scalar(&l[i..], &r[i..]);
        }
        acc
    }

    fn run_scalar(&mut self, l: &[f32], r: &[f32]) -> f64 {
        let [sb0, sb1, sb2, sa1, sa2] = self.shelf;
        let [_, _, _, ha1, ha2] = self.hp;
        let (mut sx1l, mut sx1r) = (self.sx1[0], self.sx1[1]);
        let (mut sx2l, mut sx2r) = (self.sx2[0], self.sx2[1]);
        let (mut sy1l, mut sy1r) = (self.sy1[0], self.sy1[1]);
        let (mut sy2l, mut sy2r) = (self.sy2[0], self.sy2[1]);
        let (mut hy1l, mut hy1r) = (self.hy1[0], self.hy1[1]);
        let (mut hy2l, mut hy2r) = (self.hy2[0], self.hy2[1]);
        let mut acc = 0.0f64;
        for (&xl, &xr) in l.iter().zip(r) {
            let x0 = xl as f64 + 1e-20;
            let s0 = sb0 * x0 + sb1 * sx1l + sb2 * sx2l - sa1 * sy1l - sa2 * sy2l;
            let y0 = s0 - 2.0 * sy1l + sy2l - ha1 * hy1l - ha2 * hy2l;
            sx2l = sx1l;
            sx1l = x0;
            sy2l = sy1l;
            sy1l = s0;
            hy2l = hy1l;
            hy1l = y0;

            let x1 = xr as f64 + 1e-20;
            let s1 = sb0 * x1 + sb1 * sx1r + sb2 * sx2r - sa1 * sy1r - sa2 * sy2r;
            let y1 = s1 - 2.0 * sy1r + sy2r - ha1 * hy1r - ha2 * hy2r;
            sx2r = sx1r;
            sx1r = x1;
            sy2r = sy1r;
            sy1r = s1;
            hy2r = hy1r;
            hy1r = y1;

            acc += y0 * y0 + y1 * y1;
        }
        self.sx1 = [sx1l, sx1r];
        self.sx2 = [sx2l, sx2r];
        self.sy1 = [sy1l, sy1r];
        self.sy2 = [sy2l, sy2r];
        self.hy1 = [hy1l, hy1r];
        self.hy2 = [hy2l, hy2r];
        acc
    }

    /// Loudness of the current ring contents.
    pub fn value(&self) -> f32 {
        let ms = self.ring.iter().sum::<f64>() / RING as f64;
        if ms > 1e-10 {
            (10.0 * ms.log10() - 0.691) as f32
        } else {
            f32::NEG_INFINITY
        }
    }
}

/// 4-sample AVX2+FMA lookahead cascade for one channel: processes 4 time samples in one YMM
/// register, breaking the per-sample IIR feedback chain to 1 FMA latency per 4 samples while
/// staying under 16 live YMM registers (no stack spills).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn run_channel_avx2(
    shelf: &Coefs,
    sla: &Lookahead,
    hla: &Lookahead,
    sx1: &mut f64,
    sx2: &mut f64,
    sy1: &mut f64,
    sy2: &mut f64,
    hy1: &mut f64,
    hy2: &mut f64,
    x_in: &[f32],
) -> f64 {
    use std::arch::x86_64::*;
    let zero = _mm256_setzero_pd();
    let bias = _mm256_set1_pd(1e-20);
    let neg2 = _mm256_set1_pd(-2.0);
    let sb0 = _mm256_set1_pd(shelf[0]);
    let sb1 = _mm256_set1_pd(shelf[1]);
    let sb2 = _mm256_set1_pd(shelf[2]);

    let sc1 = unsafe { _mm256_loadu_pd(sla.c1.as_ptr()) };
    let sc2 = unsafe { _mm256_loadu_pd(sla.c2.as_ptr()) };
    let hc1 = unsafe { _mm256_loadu_pd(hla.c1.as_ptr()) };
    let hc2 = unsafe { _mm256_loadu_pd(hla.c2.as_ptr()) };

    let mut x_prev = _mm256_set_pd(*sx1, *sx2, 0.0, 0.0);
    let mut s_prev = _mm256_set_pd(*sy1, *sy2, 0.0, 0.0);
    let mut y_prev = _mm256_set_pd(*hy1, *hy2, 0.0, 0.0);
    let mut acc = zero;

    let px = x_in.as_ptr();
    let n = x_in.len();
    let mut i = 0;

    while i + 4 <= n {
        let x = _mm256_add_pd(_mm256_cvtps_pd(unsafe { _mm_loadu_ps(px.add(i)) }), bias);

        // Shelf FIR: u = b0*x + b1*x[-1] + b2*x[-2].
        let x_m2 = _mm256_permute2f128_pd(x_prev, x, 0x21);
        let x_m1 = _mm256_shuffle_pd(x_m2, x, 0b0101);
        let u = _mm256_fmadd_pd(sb0, x, _mm256_fmadd_pd(sb1, x_m1, _mm256_mul_pd(sb2, x_m2)));
        x_prev = x;

        // Shelf zero-state prefix + feedback.
        let u2 = _mm256_permute2f128_pd(zero, u, 0x20);
        let u1 = _mm256_shuffle_pd(u2, u, 0b0101);
        let u3 = _mm256_shuffle_pd(zero, u2, 0b0000);
        let z = _mm256_fmadd_pd(
            _mm256_set1_pd(sla.h[2]),
            u3,
            _mm256_fmadd_pd(
                _mm256_set1_pd(sla.h[1]),
                u2,
                _mm256_fmadd_pd(_mm256_set1_pd(sla.h[0]), u1, u),
            ),
        );
        let sm1 = _mm256_permute4x64_pd(s_prev, 0xFF);
        let sm2 = _mm256_permute4x64_pd(s_prev, 0xAA);
        let s = _mm256_fmadd_pd(sc1, sm1, _mm256_fmadd_pd(sc2, sm2, z));

        // High-pass FIR: uh = s - 2*s[-1] + s[-2].
        let s_m2 = _mm256_permute2f128_pd(s_prev, s, 0x21);
        let s_m1 = _mm256_shuffle_pd(s_m2, s, 0b0101);
        let uh = _mm256_fmadd_pd(neg2, s_m1, _mm256_add_pd(s, s_m2));
        s_prev = s;

        // High-pass zero-state prefix + feedback.
        let uh2 = _mm256_permute2f128_pd(zero, uh, 0x20);
        let uh1 = _mm256_shuffle_pd(uh2, uh, 0b0101);
        let uh3 = _mm256_shuffle_pd(zero, uh2, 0b0000);
        let zh = _mm256_fmadd_pd(
            _mm256_set1_pd(hla.h[2]),
            uh3,
            _mm256_fmadd_pd(
                _mm256_set1_pd(hla.h[1]),
                uh2,
                _mm256_fmadd_pd(_mm256_set1_pd(hla.h[0]), uh1, uh),
            ),
        );
        let ym1 = _mm256_permute4x64_pd(y_prev, 0xFF);
        let ym2 = _mm256_permute4x64_pd(y_prev, 0xAA);
        let y = _mm256_fmadd_pd(hc1, ym1, _mm256_fmadd_pd(hc2, ym2, zh));
        y_prev = y;
        acc = _mm256_fmadd_pd(y, y, acc);

        i += 4;
    }

    let mut tmp = [0.0f64; 4];
    unsafe {
        _mm256_storeu_pd(tmp.as_mut_ptr(), x_prev);
        *sx2 = tmp[2];
        *sx1 = tmp[3];
        _mm256_storeu_pd(tmp.as_mut_ptr(), s_prev);
        *sy2 = tmp[2];
        *sy1 = tmp[3];
        _mm256_storeu_pd(tmp.as_mut_ptr(), y_prev);
        *hy2 = tmp[2];
        *hy1 = tmp[3];
    }
    let lo = _mm256_castpd256_pd128(acc);
    let hi = _mm256_extractf128_pd(acc, 1);
    let s2 = _mm_add_pd(lo, hi);
    let s1 = _mm_add_sd(s2, _mm_unpackhi_pd(s2, s2));
    _mm_cvtsd_f64(s1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_from_a_nan_sample() {
        let mut m = Lufs::new(48000.0);
        let s: Vec<f32> = (0..4800).map(|i| (i as f32 * 0.13).sin() * 0.1).collect();
        let mut bad = s.clone();
        bad[10] = f32::NAN;
        m.process(&bad, &bad);
        let mut v = None;
        for _ in 0..40 {
            v = m.process(&s, &s);
        }
        let v = v.unwrap();
        assert!(v.is_finite() && v > -40.0, "{v}");
    }

    /// |H(e^jw)|² of one biquad with coefficients `c` (a0 = 1).
    fn mag2(c: &Coefs, w: f64) -> f64 {
        let (c1, s1, c2, s2) = (w.cos(), w.sin(), (2.0 * w).cos(), (2.0 * w).sin());
        let nr = c[0] + c[1] * c1 + c[2] * c2;
        let ni = -(c[1] * s1 + c[2] * s2);
        let dr = 1.0 + c[3] * c1 + c[4] * c2;
        let di = -(c[3] * s1 + c[4] * s2);
        (nr * nr + ni * ni) / (dr * dr + di * di)
    }

    #[test]
    fn coefficients_48k_match_bs1770() {
        // Published BS.1770 / pyloudnorm values at 48 kHz.
        let s = shelf_coefs(48000.0);
        assert!((s[0] - 1.53512485958697).abs() < 1e-6);
        assert!((s[1] + 2.69169618940638).abs() < 1e-6);
        assert!((s[2] - 1.19839281085285).abs() < 1e-6);
        assert!((s[3] + 1.69065929318241).abs() < 1e-6);
        assert!((s[4] - 0.73248077421585).abs() < 1e-6);
        let h = highpass_coefs(48000.0);
        assert!((h[3] + 1.99004745483398).abs() < 1e-6);
        assert!((h[4] - 0.99007225036621).abs() < 1e-6);
    }

    #[test]
    fn silence_is_neg_inf() {
        let mut m = Lufs::new(48000.0);
        let z = [0.0f32; 4800];
        assert_eq!(m.process(&z, &z), Some(f32::NEG_INFINITY));
        assert_eq!(m.process(&z[..100], &z[..100]), None);
    }

    /// Full-scale 1 kHz sine on both channels. Expected:
    /// mean square per channel 0.5, sum of both = 1.0, times the K-weighting power gain at 1 kHz
    /// `G = |H_shelf|²·|H_hp|²`, so LUFS = 10·log10(G) − 0.691 ≈ +0.00 (G ≈ +0.69 dB at 1 kHz).
    #[test]
    fn full_scale_1k_stereo_sine() {
        let fs = 48000.0;
        let w = 2.0 * std::f64::consts::PI * 1000.0 / fs;
        let g = mag2(&shelf_coefs(fs), w) * mag2(&highpass_coefs(fs), w);
        let expected = 10.0 * g.log10() - 0.691;
        assert!(expected.abs() < 0.02, "expected {expected}");
        let mut m = Lufs::new(fs);
        let x: Vec<f32> = (0..48000 * 4).map(|n| (w * n as f64).sin() as f32).collect();
        let mut last = None;
        for c in x.chunks(256) {
            if let Some(v) = m.process(c, c) {
                last = Some(v);
            }
        }
        let v = last.unwrap() as f64;
        assert!((v - expected).abs() < 0.01, "measured {v}, expected {expected}");
    }

    #[test]
    fn block_len_and_ring() {
        let mut m = Lufs::new(44100.0);
        assert_eq!(m.block_len, 4410);
        // One loud block in an otherwise silent ring reads 1/30 of its power.
        let one = vec![1.0f32; 4410];
        m.process(&one, &one);
        let full = m.ring[0];
        assert!((m.value() as f64 - (10.0 * (full / 30.0).log10() - 0.691)).abs() < 1e-4);
    }

    #[test]
    fn stable_at_low_sample_rates() {
        let mut m = Lufs::new(2000.0);
        let x: Vec<f32> = (0..200).map(|i| 0.1 * (i as f32 * 0.3).sin()).collect();
        let v = m.process(&x, &x).unwrap();
        assert!(v < 0.0, "{v} LUFS");
    }

    /// Both poles strictly inside the unit circle (the biquad stability triangle).
    fn stable(c: &Coefs) -> bool {
        let [_, _, _, a1, a2] = *c;
        c.iter().all(|v| v.is_finite()) && a2.abs() < 1.0 && a1.abs() < 1.0 + a2
    }

    #[test]
    fn filters_are_stable_at_every_rate() {
        let odd = [0.0, -1.0, -48000.0, f64::NAN, f64::INFINITY, f64::MIN_POSITIVE, 1e300];
        for fs in (1..=1_000_000).map(f64::from).chain(odd) {
            assert!(stable(&shelf_coefs(fs)), "shelf at {fs} Hz: {:?}", shelf_coefs(fs));
            assert!(
                stable(&highpass_coefs(fs)),
                "high-pass at {fs} Hz: {:?}",
                highpass_coefs(fs)
            );
        }
    }

    #[test]
    fn loud_input_reads_finite_at_any_rate() {
        for fs in [1.0, 50.0, 76.0, 100.0, 1000.0, 2000.0, 3363.0, 3364.0, 3738.0, 8000.0] {
            let mut m = Lufs::new(fs);
            let x: Vec<f32> = (0..(4.0 * fs) as usize).map(|i| (i as f32 * 0.7).sin()).collect();
            let mut last = None;
            for c in x.chunks(64) {
                last = m.process(c, c).or(last);
            }
            let v = last.unwrap();
            assert!(v.is_finite() && v < 40.0, "{v} LUFS at {fs} Hz");
        }
    }
}
