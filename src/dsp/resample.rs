//! Offline Blackman-windowed sinc resampler shared by the IR Loader and IR Capture.
//! Spec: `fx-ir` section 2.5.
use std::f64::consts::PI;

/// Resamples one channel from rate `from` to rate `to`. Returns the input unchanged when the
/// rates are equal.
pub fn resample(x: &[f32], from: f64, to: f64) -> Vec<f32> {
    resample_max(x, from, to, usize::MAX)
}

/// [`resample`] that stops after `max_out` output samples: the work and the memory are bounded
/// by `max_out` whatever the input length and rate ratio (a file declaring a rate of a few Hz
/// would otherwise ask for gigabytes).
pub fn resample_max(x: &[f32], from: f64, to: f64, max_out: usize) -> Vec<f32> {
    let n = x.len();
    if n == 0 || max_out == 0 {
        return Vec::new();
    }
    if (from - to).abs() < 0.5 || !(from > 0.0 && to > 0.0) {
        return x[..n.min(max_out)].to_vec();
    }
    let r = to / from;
    let fc = r.min(1.0) * 0.97;
    let w = (32.0 / fc).ceil();
    let m_len = ((n as f64 * r).ceil()).min(max_out as f64) as usize;
    let post = from / to;
    if let Some((p, q)) = rational_ratio(from, to) {
        return resample_polyphase(x, p, q, fc, w, post, m_len);
    }
    if (w as usize) <= 512 {
        return resample_lut(x, r, fc, w, post, m_len);
    }
    resample_general(x, r, fc, w, post, m_len)
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// Exact reduced rational ratio `(to / g, from / g)` when both rates are positive integers and the
/// phase count fits in a small polyphase table (covers all standard audio rates).
fn rational_ratio(from: f64, to: f64) -> Option<(usize, usize)> {
    if from.fract() != 0.0 || to.fract() != 0.0 || from > 1e9 || to > 1e9 {
        return None;
    }
    let f = from as u64;
    let t = to as u64;
    if f == 0 || t == 0 {
        return None;
    }
    let g = gcd(f, t);
    let p = usize::try_from(t / g).ok()?;
    let q = usize::try_from(f / g).ok()?;
    (p <= 512).then_some((p, q))
}

/// Polyphase filter bank for rational rate ratios `to / from = p / q`.
fn resample_polyphase(x: &[f32], p: usize, q: usize, fc: f64, w: f64, post: f64, m_len: usize) -> Vec<f32> {
    let n = x.len();
    let wi = w as usize;
    let taps = 2 * wi + 1;
    let stride = taps.next_multiple_of(8);
    let mut table = vec![0.0f32; p * stride];

    let da = -PI / w;
    let (dsa, dca) = da.sin_cos();
    let du = -PI * fc;
    let (dsu, dcu) = du.sin_cos();
    let scale = fc * post;

    for ph in 0..p {
        let f = ph as f64 / p as f64;
        let row = &mut table[ph * stride..ph * stride + taps];
        // Tap j corresponds to k = base - wi + j, so d = wi + f - j.
        let d0 = wi as f64 + f;
        let (mut sa, mut ca) = (PI * d0 / w).sin_cos();
        let mut u = PI * fc * d0;
        let (mut su, mut cu) = u.sin_cos();
        let mut d = d0;
        for slot in row.iter_mut() {
            if d.abs() <= w {
                let win = 0.42 + 0.5 * ca + 0.08 * (2.0 * ca * ca - 1.0);
                let sinc = if u.abs() < 1e-9 { 1.0 } else { su / u };
                *slot = (win * sinc * scale) as f32;
            }
            let nca = ca * dca - sa * dsa;
            let nsa = sa * dca + ca * dsa;
            ca = nca;
            sa = nsa;
            let ncu = cu * dcu - su * dsu;
            let nsu = su * dcu + cu * dsu;
            cu = ncu;
            su = nsu;
            u += du;
            d -= 1.0;
        }
    }

    #[cfg(target_arch = "x86_64")]
    let use_avx2 = std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma");
    #[cfg(not(target_arch = "x86_64"))]
    let use_avx2 = false;

    let mut y = Vec::with_capacity(m_len);
    let q_div = q / p;
    let q_rem = q % p;
    let mut base = 0usize;
    let mut ph = 0usize;
    // Interior samples have x[base - wi .. base - wi + stride] fully in bounds.
    let safe_hi = n.saturating_sub(stride).saturating_add(wi);

    for _ in 0..m_len {
        let row = &table[ph * stride..ph * stride + stride];
        let val = if base >= wi && base <= safe_hi && stride <= n {
            let xs = &x[base - wi..base - wi + stride];
            if use_avx2 {
                #[cfg(target_arch = "x86_64")]
                // SAFETY: AVX2+FMA detected above; both slices have length `stride` (multiple of 8).
                unsafe {
                    dot_avx2(xs, row)
                }
                #[cfg(not(target_arch = "x86_64"))]
                {
                    dot_scalar(xs, row)
                }
            } else {
                dot_scalar(xs, row)
            }
        } else {
            let j_lo = wi.saturating_sub(base);
            let max_j = (n - 1 + wi).saturating_sub(base);
            if j_lo <= max_j && j_lo < taps {
                let j_hi = max_j.min(taps - 1);
                let x_lo = base + j_lo - wi;
                let len = j_hi - j_lo + 1;
                dot_scalar(&x[x_lo..x_lo + len], &row[j_lo..j_lo + len])
            } else {
                0.0
            }
        };
        y.push(val);
        base += q_div;
        ph += q_rem;
        if ph >= p {
            ph -= p;
            base += 1;
        }
    }
    y
}

/// Oversampled polyphase LUT with linear phase interpolation for arbitrary rate ratios
/// (`w <= 512`). Peak interpolation error is ~1e-6 (-120 dB).
fn resample_lut(x: &[f32], r: f64, fc: f64, w: f64, post: f64, m_len: usize) -> Vec<f32> {
    const PHASES: usize = 1024;
    let n = x.len();
    let wi = w as usize;
    let taps = 2 * wi + 1;
    let stride = taps.next_multiple_of(8);
    let mut tab = vec![0.0f32; (PHASES + 1) * stride];

    let da = -PI / w;
    let (dsa, dca) = da.sin_cos();
    let du = -PI * fc;
    let (dsu, dcu) = du.sin_cos();
    let scale = fc * post;

    for ph in 0..=PHASES {
        let f = ph as f64 / PHASES as f64;
        let row = &mut tab[ph * stride..ph * stride + taps];
        let d0 = wi as f64 + f;
        let (mut sa, mut ca) = (PI * d0 / w).sin_cos();
        let mut u = PI * fc * d0;
        let (mut su, mut cu) = u.sin_cos();
        let mut d = d0;
        for slot in row.iter_mut() {
            if d.abs() <= w {
                let win = 0.42 + 0.5 * ca + 0.08 * (2.0 * ca * ca - 1.0);
                let sinc = if u.abs() < 1e-9 { 1.0 } else { su / u };
                *slot = (win * sinc * scale) as f32;
            }
            let nca = ca * dca - sa * dsa;
            let nsa = sa * dca + ca * dsa;
            ca = nca;
            sa = nsa;
            let ncu = cu * dcu - su * dsu;
            let nsu = su * dcu + cu * dsu;
            cu = ncu;
            su = nsu;
            u += du;
            d -= 1.0;
        }
    }

    let mut diff = vec![0.0f32; PHASES * stride];
    for ph in 0..PHASES {
        let r0 = &tab[ph * stride..(ph + 1) * stride];
        let r1 = &tab[(ph + 1) * stride..(ph + 2) * stride];
        let rd = &mut diff[ph * stride..(ph + 1) * stride];
        for j in 0..taps {
            rd[j] = r1[j] - r0[j];
        }
    }

    #[cfg(target_arch = "x86_64")]
    let use_avx2 = std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma");
    #[cfg(not(target_arch = "x86_64"))]
    let use_avx2 = false;

    let inv_r = 1.0 / r;
    let safe_hi = n.saturating_sub(stride).saturating_add(wi);
    let mut y = Vec::with_capacity(m_len);

    for m in 0..m_len {
        let t = m as f64 * inv_r;
        let base = t.floor() as usize;
        let frac = t - base as f64;
        let scaled = frac * PHASES as f64;
        let ph = (scaled as usize).min(PHASES - 1);
        let alpha = (scaled - ph as f64) as f32;
        let off = ph * stride;
        let r0 = &tab[off..off + stride];
        let rd = &diff[off..off + stride];
        let val = if base >= wi && base <= safe_hi && stride <= n {
            let xs = &x[base - wi..base - wi + stride];
            if use_avx2 {
                #[cfg(target_arch = "x86_64")]
                // SAFETY: AVX2+FMA detected above; slices all have length `stride` (multiple of 8).
                unsafe {
                    dot_lerp_avx2(xs, r0, rd, alpha)
                }
                #[cfg(not(target_arch = "x86_64"))]
                {
                    dot_scalar(xs, r0) + alpha * dot_scalar(xs, rd)
                }
            } else {
                dot_scalar(xs, r0) + alpha * dot_scalar(xs, rd)
            }
        } else {
            let j_lo = wi.saturating_sub(base);
            let max_j = (n - 1 + wi).saturating_sub(base);
            if j_lo <= max_j && j_lo < taps {
                let j_hi = max_j.min(taps - 1);
                let x_lo = base + j_lo - wi;
                let len = j_hi - j_lo + 1;
                let xs = &x[x_lo..x_lo + len];
                dot_scalar(xs, &r0[j_lo..j_lo + len]) + alpha * dot_scalar(xs, &rd[j_lo..j_lo + len])
            } else {
                0.0
            }
        };
        y.push(val);
    }
    y
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn dot_lerp_avx2(x: &[f32], a: &[f32], d: &[f32], alpha: f32) -> f32 {
    use std::arch::x86_64::*;
    let len = x.len();
    let (px, pa, pd) = (x.as_ptr(), a.as_ptr(), d.as_ptr());
    let mut acc_a = _mm256_setzero_ps();
    let mut acc_d = _mm256_setzero_ps();
    let mut i = 0;
    while i + 8 <= len {
        unsafe {
            let vx = _mm256_loadu_ps(px.add(i));
            acc_a = _mm256_fmadd_ps(vx, _mm256_loadu_ps(pa.add(i)), acc_a);
            acc_d = _mm256_fmadd_ps(vx, _mm256_loadu_ps(pd.add(i)), acc_d);
        }
        i += 8;
    }
    let combined = _mm256_fmadd_ps(_mm256_set1_ps(alpha), acc_d, acc_a);
    let lo = _mm256_castps256_ps128(combined);
    let hi = _mm256_extractf128_ps(combined, 1);
    let s4 = _mm_add_ps(lo, hi);
    let shuf = _mm_movehdup_ps(s4);
    let s2 = _mm_add_ps(s4, shuf);
    let shuf2 = _mm_movehl_ps(s2, s2);
    _mm_cvtss_f32(_mm_add_ss(s2, shuf2))
}

/// Arbitrary-ratio fallback using constant-step angle recurrence (zero per-tap trig calls).
fn resample_general(x: &[f32], r: f64, fc: f64, w: f64, post: f64, m_len: usize) -> Vec<f32> {
    let last = (x.len() - 1) as f64;
    let da = -PI / w;
    let (dsa, dca) = da.sin_cos();
    let du = -PI * fc;
    let (dsu, dcu) = du.sin_cos();
    let scale = fc * post;
    let mut y = Vec::with_capacity(m_len);
    for m in 0..m_len {
        let t = m as f64 / r;
        let lo = (t - w).ceil().max(0.0);
        let hi = (t + w).floor().min(last);
        let mut acc = 0.0f64;
        if lo <= hi {
            let lo_u = lo as usize;
            let hi_u = hi as usize;
            let d0 = t - lo;
            let (mut sa, mut ca) = (PI * d0 / w).sin_cos();
            let mut u = PI * fc * d0;
            let (mut su, mut cu) = u.sin_cos();
            for &xk in &x[lo_u..=hi_u] {
                let win = 0.42 + 0.5 * ca + 0.08 * (2.0 * ca * ca - 1.0);
                let sinc = if u.abs() < 1e-9 { 1.0 } else { su / u };
                acc += win * sinc * xk as f64;
                let nca = ca * dca - sa * dsa;
                let nsa = sa * dca + ca * dsa;
                ca = nca;
                sa = nsa;
                let ncu = cu * dcu - su * dsu;
                let nsu = su * dcu + cu * dsu;
                cu = ncu;
                su = nsu;
                u += du;
            }
        }
        y.push((acc * scale) as f32);
    }
    y
}

#[inline]
fn dot_scalar(a: &[f32], b: &[f32]) -> f32 {
    let mut s = [0.0f32; 8];
    let (ca, ra) = a.as_chunks::<8>();
    let (cb, rb) = b.as_chunks::<8>();
    for (xa, xb) in ca.iter().zip(cb) {
        for i in 0..8 {
            s[i] += xa[i] * xb[i];
        }
    }
    let mut sum = (s[0] + s[1]) + (s[2] + s[3]) + (s[4] + s[5]) + (s[6] + s[7]);
    for (&xa, &xb) in ra.iter().zip(rb) {
        sum += xa * xb;
    }
    sum
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn dot_avx2(a: &[f32], b: &[f32]) -> f32 {
    use std::arch::x86_64::*;
    let len = a.len().min(b.len());
    let mut acc0 = _mm256_setzero_ps();
    let mut acc1 = _mm256_setzero_ps();
    let mut i = 0;
    let pa = a.as_ptr();
    let pb = b.as_ptr();
    while i + 16 <= len {
        unsafe {
            let va0 = _mm256_loadu_ps(pa.add(i));
            let vb0 = _mm256_loadu_ps(pb.add(i));
            acc0 = _mm256_fmadd_ps(va0, vb0, acc0);
            let va1 = _mm256_loadu_ps(pa.add(i + 8));
            let vb1 = _mm256_loadu_ps(pb.add(i + 8));
            acc1 = _mm256_fmadd_ps(va1, vb1, acc1);
        }
        i += 16;
    }
    acc0 = _mm256_add_ps(acc0, acc1);
    while i + 8 <= len {
        unsafe {
            let va = _mm256_loadu_ps(pa.add(i));
            let vb = _mm256_loadu_ps(pb.add(i));
            acc0 = _mm256_fmadd_ps(va, vb, acc0);
        }
        i += 8;
    }
    let lo = _mm256_castps256_ps128(acc0);
    let hi = _mm256_extractf128_ps(acc0, 1);
    let s4 = _mm_add_ps(lo, hi);
    let shuf = _mm_movehdup_ps(s4);
    let s2 = _mm_add_ps(s4, shuf);
    let shuf2 = _mm_movehl_ps(s2, s2);
    _mm_cvtss_f32(_mm_add_ss(s2, shuf2))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize, f: f64, sr: f64) -> Vec<f32> {
        (0..n).map(|i| (2.0 * PI * f * i as f64 / sr).sin() as f32).collect()
    }

    /// Amplitude and phase-free frequency estimate of `y` against a sine of frequency `f`,
    /// using a least-squares fit on the middle part of the signal.
    fn fit(y: &[f32], f: f64, sr: f64) -> f64 {
        let (a, b) = (y.len() / 4, 3 * y.len() / 4);
        let (mut s, mut c) = (0.0, 0.0);
        for (i, v) in y.iter().enumerate().take(b).skip(a) {
            let ph = 2.0 * PI * f * i as f64 / sr;
            s += *v as f64 * ph.sin();
            c += *v as f64 * ph.cos();
        }
        2.0 * (s * s + c * c).sqrt() / (b - a) as f64
    }

    #[test]
    fn output_length_is_bounded() {
        // 2000 frames declared at 1 Hz would give 96 million samples.
        let x = vec![0.5f32; 2000];
        let t = std::time::Instant::now();
        let y = resample_max(&x, 1.0, 48000.0, 48000 * 20);
        assert_eq!(y.len(), 48000 * 20);
        assert!(t.elapsed().as_secs() < 10);
        assert_eq!(resample_max(&x, 48000.0, 48000.0, 10).len(), 10);
        assert_eq!(resample_max(&[0.0; 1000], 96000.0, 48000.0, usize::MAX).len(), 500);
        // The bounded result is the start of the unbounded one.
        let s: Vec<f32> = (0..300).map(|i| (i as f32 * 0.1).sin()).collect();
        assert_eq!(
            resample_max(&s, 44100.0, 48000.0, 100),
            resample(&s, 44100.0, 48000.0)[..100]
        );
    }

    #[test]
    fn equal_rates_copy() {
        let x = vec![0.1, -0.5, 0.25];
        assert_eq!(resample(&x, 48000.0, 48000.2), x);
        assert!(resample(&[], 44100.0, 48000.0).is_empty());
    }

    #[test]
    fn output_length() {
        // ceil(n * r) in f64, as specified: 441 * (48000 / 44100) = 480.00000000000006.
        assert_eq!(resample(&[0.0; 441], 44100.0, 48000.0).len(), 481);
        assert_eq!(resample(&[0.0; 100], 48000.0, 96000.0).len(), 200);
        assert_eq!(resample(&[0.0; 1000], 96000.0, 48000.0).len(), 500);
        assert_eq!(resample(&[0.0; 1001], 96000.0, 48000.0).len(), 501);
        assert_eq!(resample(&[0.0; 3], 48000.0, 192000.0).len(), 12);
    }

    #[test]
    fn sine_up_44k_to_48k() {
        // The 1/r factor at the end scales the signal by from/to (spec 2.5).
        let x = sine(8820, 1000.0, 44100.0);
        let y = resample(&x, 44100.0, 48000.0);
        let amp = fit(&y, 1000.0, 48000.0);
        assert!((amp - 44100.0 / 48000.0).abs() < 1e-3, "{amp}");
        // A wrong frequency would give a much smaller fit.
        assert!(fit(&y, 1010.0, 48000.0) < 0.1);
    }

    #[test]
    fn sine_down_96k_to_48k() {
        let x = sine(19200, 3000.0, 96000.0);
        let y = resample(&x, 96000.0, 48000.0);
        let amp = fit(&y, 3000.0, 48000.0);
        assert!((amp - 2.0).abs() < 2e-3, "{amp}");
        assert!(fit(&y, 3030.0, 48000.0) < 0.2);
    }

    #[test]
    fn downsampling_removes_content_above_nyquist() {
        let x = sine(19200, 30000.0, 96000.0);
        let y = resample(&x, 96000.0, 48000.0);
        let mid = &y[y.len() / 4..3 * y.len() / 4];
        let peak = mid.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak < 1e-3, "{peak}");
    }
}
