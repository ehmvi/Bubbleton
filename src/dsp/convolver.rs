//! Zero-latency partitioned convolution for the IR Loader. Spec: `fx-ir` section 2.4.
//!
//! Taps 0..128 run as a direct-form FIR. The rest is covered by up to three uniformly
//! partitioned FFT stages (block 64, 512, 4096). A stage of block `B` starts at tap `2B`, which
//! leaves one block of time to compute each frame, so the result is exact linear convolution
//! with no added latency. Each stage spreads its FFT work evenly over its block.
//!
//! Left and right are packed into one complex FFT (left = real part, right = imaginary part).
use parking_lot::Mutex;
use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::sync::{Arc, OnceLock};

const HEAD: usize = 128;
const CHUNK: usize = 64;

fn cached_fft(n: usize) -> (Arc<dyn Fft<f32>>, Arc<dyn Fft<f32>>) {
    static PLANNER: OnceLock<Mutex<FftPlanner<f32>>> = OnceLock::new();
    let mut p = PLANNER.get_or_init(|| Mutex::new(FftPlanner::new())).lock();
    (p.plan_fft_forward(n), p.plan_fft_inverse(n))
}

#[inline]
fn has_avx2_fma() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// One uniformly partitioned FFT stage with split real/imag spectra (padded to 8 floats).
struct Stage {
    /// Block size; FFT size is `2 * b`.
    b: usize,
    /// Number of partitions.
    p: usize,
    /// Bins per partition, padded up to a multiple of 8 (`>= b + 1`).
    stride: usize,
    /// Partition spectra (pre-scaled by `0.5 / (2b)`), split real/imag.
    h_l_re: Vec<f32>,
    h_l_im: Vec<f32>,
    h_r_re: Vec<f32>,
    h_r_im: Vec<f32>,
    /// Frequency-domain delay line of unscaled input spectra (`2 * X`), `p` slots of `stride`.
    fdl_l_re: Vec<f32>,
    fdl_l_im: Vec<f32>,
    fdl_r_re: Vec<f32>,
    fdl_r_im: Vec<f32>,
    /// Slot the next frame is written to.
    slot: usize,
    acc_l_re: Vec<f32>,
    acc_l_im: Vec<f32>,
    acc_r_re: Vec<f32>,
    acc_r_im: Vec<f32>,
    /// The frame being worked on (size `2b`).
    frame: Vec<Complex32>,
    scratch: Vec<Complex32>,
    out_front_l: Vec<f32>,
    out_front_r: Vec<f32>,
    out_back_l: Vec<f32>,
    out_back_r: Vec<f32>,
    steps_done: usize,
    fwd: Arc<dyn Fft<f32>>,
    inv: Arc<dyn Fft<f32>>,
}

impl Stage {
    fn new(b: usize, start: usize, end: usize, h_l: &[f32], h_r: &[f32]) -> Stage {
        let n = 2 * b;
        let p = (end - start).div_ceil(b);
        let stride = (b + 1).next_multiple_of(8);
        let (fwd, inv) = cached_fft(n);
        let scratch_len = fwd.get_inplace_scratch_len().max(inv.get_inplace_scratch_len());
        let mut st = Stage {
            b,
            p,
            stride,
            h_l_re: vec![0.0; p * stride],
            h_l_im: vec![0.0; p * stride],
            h_r_re: vec![0.0; p * stride],
            h_r_im: vec![0.0; p * stride],
            fdl_l_re: vec![0.0; p * stride],
            fdl_l_im: vec![0.0; p * stride],
            fdl_r_re: vec![0.0; p * stride],
            fdl_r_im: vec![0.0; p * stride],
            slot: 0,
            acc_l_re: vec![0.0; stride],
            acc_l_im: vec![0.0; stride],
            acc_r_re: vec![0.0; stride],
            acc_r_im: vec![0.0; stride],
            frame: vec![Complex32::default(); n],
            scratch: vec![Complex32::default(); scratch_len],
            out_front_l: vec![0.0; b],
            out_front_r: vec![0.0; b],
            out_back_l: vec![0.0; b],
            out_back_r: vec![0.0; b],
            steps_done: 0,
            fwd,
            inv,
        };
        let tap = |h: &[f32], i: usize| if i < end { h.get(i).copied().unwrap_or(0.0) } else { 0.0 };
        // Input spectra are stored unscaled (2 * X), so scaling H by 0.5 / n cancels both the
        // 0.5 in input split and the 1 / n of the inverse FFT.
        let h_scale = 0.25 / n as f32;
        for part in 0..p {
            let first = start + part * b;
            for (j, z) in st.frame.iter_mut().enumerate() {
                *z = if j < b {
                    Complex32::new(tap(h_l, first + j), tap(h_r, first + j))
                } else {
                    Complex32::default()
                };
            }
            st.fwd.process_with_scratch(&mut st.frame, &mut st.scratch);
            let off = part * stride;
            split_soa_scaled(
                &st.frame,
                b,
                h_scale,
                &mut st.h_l_re[off..off + stride],
                &mut st.h_l_im[off..off + stride],
                &mut st.h_r_re[off..off + stride],
                &mut st.h_r_im[off..off + stride],
            );
        }
        st.reset();
        st
    }

    fn reset(&mut self) {
        self.fdl_l_re.fill(0.0);
        self.fdl_l_im.fill(0.0);
        self.fdl_r_re.fill(0.0);
        self.fdl_r_im.fill(0.0);
        self.acc_l_re.fill(0.0);
        self.acc_l_im.fill(0.0);
        self.acc_r_re.fill(0.0);
        self.acc_r_im.fill(0.0);
        self.frame.fill(Complex32::default());
        self.out_front_l.fill(0.0);
        self.out_front_r.fill(0.0);
        self.out_back_l.fill(0.0);
        self.out_back_r.fill(0.0);
        self.slot = 0;
        // Nothing to compute before the first frame is loaded.
        self.steps_done = self.p + 3;
    }

    #[inline]
    fn total_steps(&self) -> usize {
        self.p + 3
    }

    /// One unit of work on the current frame: 0 = FFT, 1 = split and store, 2..p+1 = one
    /// partition multiply-accumulate, p+2 = inverse FFT into the back buffer.
    fn step(&mut self, use_avx2: bool) {
        let s = self.steps_done;
        let stride = self.stride;
        let p = self.p;
        if s == 0 {
            self.fwd.process_with_scratch(&mut self.frame, &mut self.scratch);
        } else if s == 1 {
            let off = self.slot * stride;
            split_soa_unscaled(
                &self.frame,
                self.b,
                &mut self.fdl_l_re[off..off + stride],
                &mut self.fdl_l_im[off..off + stride],
                &mut self.fdl_r_re[off..off + stride],
                &mut self.fdl_r_im[off..off + stride],
            );
            self.acc_l_re.fill(0.0);
            self.acc_l_im.fill(0.0);
            self.acc_r_re.fill(0.0);
            self.acc_r_im.fill(0.0);
        } else if s < p + 2 {
            let part = s - 2;
            let slot = (self.slot + p - part) % p;
            let xo = slot * stride;
            let ho = part * stride;
            cmac(
                use_avx2,
                &self.fdl_l_re[xo..xo + stride],
                &self.fdl_l_im[xo..xo + stride],
                &self.h_l_re[ho..ho + stride],
                &self.h_l_im[ho..ho + stride],
                &mut self.acc_l_re,
                &mut self.acc_l_im,
            );
            cmac(
                use_avx2,
                &self.fdl_r_re[xo..xo + stride],
                &self.fdl_r_im[xo..xo + stride],
                &self.h_r_re[ho..ho + stride],
                &self.h_r_im[ho..ho + stride],
                &mut self.acc_r_re,
                &mut self.acc_r_im,
            );
        } else {
            let b = self.b;
            let n = 2 * b;
            let (alr, ali) = (&self.acc_l_re, &self.acc_l_im);
            let (arr, ari) = (&self.acc_r_re, &self.acc_r_im);
            self.frame[0] = Complex32::new(alr[0] - ari[0], ali[0] + arr[0]);
            for k in 1..b {
                let (lr, li, rr, ri) = (alr[k], ali[k], arr[k], ari[k]);
                self.frame[k] = Complex32::new(lr - ri, li + rr);
                self.frame[n - k] = Complex32::new(lr + ri, rr - li);
            }
            self.frame[b] = Complex32::new(alr[b] - ari[b], ali[b] + arr[b]);
            self.inv.process_with_scratch(&mut self.frame, &mut self.scratch);
            for (j, z) in self.frame[b..n].iter().enumerate() {
                self.out_back_l[j] = z.re;
                self.out_back_r[j] = z.im;
            }
            self.slot = if self.slot + 1 == p { 0 } else { self.slot + 1 };
        }
        self.steps_done += 1;
    }

    /// Advances the stage until `self.steps_done >= target`, batching consecutive partition
    /// multiply-accumulates so the accumulator stays in registers across partitions.
    fn advance_to(&mut self, target: usize, use_avx2: bool) {
        let p = self.p;
        let mac_end = p + 2;
        while self.steps_done < target {
            let s = self.steps_done;
            if (2..mac_end).contains(&s) {
                let end = target.min(mac_end);
                let from_part = s - 2;
                let to_part = end - 2;
                self.mac_partitions(from_part, to_part, use_avx2);
                self.steps_done = end;
            } else {
                self.step(use_avx2);
            }
        }
    }

    fn mac_partitions(&mut self, from_part: usize, to_part: usize, use_avx2: bool) {
        let stride = self.stride;
        let p = self.p;
        // Batch at most 8 partitions per pass to keep active cache streams small while reducing
        // accumulator loads/stores by up to 8x.
        let mut part0 = from_part;
        while part0 < to_part {
            let part1 = (part0 + 8).min(to_part);
            let mut slots = [0usize; 8];
            let count = part1 - part0;
            let mut sl = (self.slot + p - part0) % p;
            for dst in &mut slots[..count] {
                *dst = sl * stride;
                sl = if sl == 0 { p - 1 } else { sl - 1 };
            }
            let h_base = part0 * stride;
            cmac_batch(
                use_avx2,
                stride,
                &slots[..count],
                h_base,
                &self.fdl_l_re,
                &self.fdl_l_im,
                &self.h_l_re,
                &self.h_l_im,
                &mut self.acc_l_re,
                &mut self.acc_l_im,
            );
            cmac_batch(
                use_avx2,
                stride,
                &slots[..count],
                h_base,
                &self.fdl_r_re,
                &self.fdl_r_im,
                &self.h_r_re,
                &self.h_r_im,
                &mut self.acc_r_re,
                &mut self.acc_r_im,
            );
            part0 = part1;
        }
    }

    fn finish(&mut self, use_avx2: bool) {
        self.advance_to(self.total_steps(), use_avx2);
    }
}

/// Splits the spectrum `z` of a packed signal (left real, right imaginary) into unscaled half
/// spectra (`2 * X`, bins `0..=b`) in split real/imag arrays.
fn split_soa_unscaled(
    z: &[Complex32],
    b: usize,
    l_re: &mut [f32],
    l_im: &mut [f32],
    r_re: &mut [f32],
    r_im: &mut [f32],
) {
    let n = 2 * b;
    let z0 = z[0];
    l_re[0] = z0.re + z0.re;
    l_im[0] = 0.0;
    r_re[0] = z0.im + z0.im;
    r_im[0] = 0.0;
    for k in 1..b {
        let a = z[k];
        let c = z[n - k];
        l_re[k] = a.re + c.re;
        l_im[k] = a.im - c.im;
        r_re[k] = a.im + c.im;
        r_im[k] = c.re - a.re;
    }
    let zb = z[b];
    l_re[b] = zb.re + zb.re;
    l_im[b] = 0.0;
    r_re[b] = zb.im + zb.im;
    r_im[b] = 0.0;
}

/// Like [`split_soa_unscaled`], multiplying every bin by `scale`.
fn split_soa_scaled(
    z: &[Complex32],
    b: usize,
    scale: f32,
    l_re: &mut [f32],
    l_im: &mut [f32],
    r_re: &mut [f32],
    r_im: &mut [f32],
) {
    split_soa_unscaled(z, b, l_re, l_im, r_re, r_im);
    for k in 0..=b {
        l_re[k] *= scale;
        l_im[k] *= scale;
        r_re[k] *= scale;
        r_im[k] *= scale;
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn cmac_batch(
    use_avx2: bool,
    stride: usize,
    x_offs: &[usize],
    h_base: usize,
    xr: &[f32],
    xi: &[f32],
    hr: &[f32],
    hi: &[f32],
    ar: &mut [f32],
    ai: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    if use_avx2 {
        // SAFETY: AVX2+FMA checked at construction; all offsets stay within `p * stride` and
        // `stride` is a multiple of 8.
        unsafe { cmac_batch_avx2(stride, x_offs, h_base, xr, xi, hr, hi, ar, ai) };
        return;
    }
    let _ = use_avx2;
    for (idx, &xo) in x_offs.iter().enumerate() {
        let ho = h_base + idx * stride;
        cmac(
            false,
            &xr[xo..xo + stride],
            &xi[xo..xo + stride],
            &hr[ho..ho + stride],
            &hi[ho..ho + stride],
            ar,
            ai,
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn cmac_batch_avx2(
    stride: usize,
    x_offs: &[usize],
    h_base: usize,
    xr: &[f32],
    xi: &[f32],
    hr: &[f32],
    hi: &[f32],
    ar: &mut [f32],
    ai: &mut [f32],
) {
    use std::arch::x86_64::*;
    let (pxr, pxi, phr, phi) = (xr.as_ptr(), xi.as_ptr(), hr.as_ptr(), hi.as_ptr());
    let (par, pai) = (ar.as_mut_ptr(), ai.as_mut_ptr());
    let mut k = 0;
    while k + 16 <= stride {
        unsafe {
            let mut ar0 = _mm256_loadu_ps(par.add(k));
            let mut ai0 = _mm256_loadu_ps(pai.add(k));
            let mut ar1 = _mm256_loadu_ps(par.add(k + 8));
            let mut ai1 = _mm256_loadu_ps(pai.add(k + 8));
            for (idx, &xo) in x_offs.iter().enumerate() {
                let ho = h_base + idx * stride + k;
                let xk = xo + k;
                let xr0 = _mm256_loadu_ps(pxr.add(xk));
                let xi0 = _mm256_loadu_ps(pxi.add(xk));
                let hr0 = _mm256_loadu_ps(phr.add(ho));
                let hi0 = _mm256_loadu_ps(phi.add(ho));
                ar0 = _mm256_fmadd_ps(xr0, hr0, ar0);
                ar0 = _mm256_fnmadd_ps(xi0, hi0, ar0);
                ai0 = _mm256_fmadd_ps(xr0, hi0, ai0);
                ai0 = _mm256_fmadd_ps(xi0, hr0, ai0);

                let xr1 = _mm256_loadu_ps(pxr.add(xk + 8));
                let xi1 = _mm256_loadu_ps(pxi.add(xk + 8));
                let hr1 = _mm256_loadu_ps(phr.add(ho + 8));
                let hi1 = _mm256_loadu_ps(phi.add(ho + 8));
                ar1 = _mm256_fmadd_ps(xr1, hr1, ar1);
                ar1 = _mm256_fnmadd_ps(xi1, hi1, ar1);
                ai1 = _mm256_fmadd_ps(xr1, hi1, ai1);
                ai1 = _mm256_fmadd_ps(xi1, hr1, ai1);
            }
            _mm256_storeu_ps(par.add(k), ar0);
            _mm256_storeu_ps(pai.add(k), ai0);
            _mm256_storeu_ps(par.add(k + 8), ar1);
            _mm256_storeu_ps(pai.add(k + 8), ai1);
        }
        k += 16;
    }
    while k + 8 <= stride {
        unsafe {
            let mut ar0 = _mm256_loadu_ps(par.add(k));
            let mut ai0 = _mm256_loadu_ps(pai.add(k));
            for (idx, &xo) in x_offs.iter().enumerate() {
                let ho = h_base + idx * stride + k;
                let xk = xo + k;
                let xr0 = _mm256_loadu_ps(pxr.add(xk));
                let xi0 = _mm256_loadu_ps(pxi.add(xk));
                let hr0 = _mm256_loadu_ps(phr.add(ho));
                let hi0 = _mm256_loadu_ps(phi.add(ho));
                ar0 = _mm256_fmadd_ps(xr0, hr0, ar0);
                ar0 = _mm256_fnmadd_ps(xi0, hi0, ar0);
                ai0 = _mm256_fmadd_ps(xr0, hi0, ai0);
                ai0 = _mm256_fmadd_ps(xi0, hr0, ai0);
            }
            _mm256_storeu_ps(par.add(k), ar0);
            _mm256_storeu_ps(pai.add(k), ai0);
        }
        k += 8;
    }
}

#[inline]
fn cmac(use_avx2: bool, xr: &[f32], xi: &[f32], hr: &[f32], hi: &[f32], ar: &mut [f32], ai: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    if use_avx2 {
        // SAFETY: AVX2+FMA checked at construction; all slices have identical multiple-of-8 length.
        unsafe { cmac_avx2(xr, xi, hr, hi, ar, ai) };
        return;
    }
    let _ = use_avx2;
    for k in 0..ar.len() {
        let (xrk, xik, hrk, hik) = (xr[k], xi[k], hr[k], hi[k]);
        ar[k] += xrk * hrk - xik * hik;
        ai[k] += xrk * hik + xik * hrk;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn cmac_avx2(xr: &[f32], xi: &[f32], hr: &[f32], hi: &[f32], ar: &mut [f32], ai: &mut [f32]) {
    use std::arch::x86_64::*;
    let len = ar.len();
    let (pxr, pxi, phr, phi) = (xr.as_ptr(), xi.as_ptr(), hr.as_ptr(), hi.as_ptr());
    let (par, pai) = (ar.as_mut_ptr(), ai.as_mut_ptr());
    let mut k = 0;
    while k + 8 <= len {
        unsafe {
            let vxr = _mm256_loadu_ps(pxr.add(k));
            let vxi = _mm256_loadu_ps(pxi.add(k));
            let vhr = _mm256_loadu_ps(phr.add(k));
            let vhi = _mm256_loadu_ps(phi.add(k));
            let mut var = _mm256_loadu_ps(par.add(k));
            let mut vai = _mm256_loadu_ps(pai.add(k));
            var = _mm256_fmadd_ps(vxr, vhr, var);
            var = _mm256_fnmadd_ps(vxi, vhi, var);
            vai = _mm256_fmadd_ps(vxr, vhi, vai);
            vai = _mm256_fmadd_ps(vxi, vhr, vai);
            _mm256_storeu_ps(par.add(k), var);
            _mm256_storeu_ps(pai.add(k), vai);
        }
        k += 8;
    }
}

/// Stereo zero-latency convolver. Building allocates; processing does not.
pub struct Convolver {
    len: usize,
    /// Head taps, time-reversed (`head[HEAD - 1]` = tap 0).
    head_l: [f32; HEAD],
    head_r: [f32; HEAD],
    /// First non-zero index in `head_l` / `head_r` (skips zero prefix for short IRs).
    head_start: usize,
    /// Contiguous history (`[0..HEAD]` past samples, `[HEAD..HEAD+chunk]` current chunk).
    hist_l: [f32; HEAD + CHUNK],
    hist_r: [f32; HEAD + CHUNK],
    stages: Vec<Stage>,
    ring_l: Vec<f32>,
    ring_r: Vec<f32>,
    ring_mask: usize,
    pos: u64,
    use_avx2: bool,
}

impl Convolver {
    /// Builds a convolver for the IR `h_l` / `h_r` (pass the same slice twice for a mono IR).
    /// A shorter channel is padded with zeros.
    pub fn new(h_l: &[f32], h_r: &[f32]) -> Convolver {
        let len = h_l.len().max(h_r.len());
        let mut head_l = [0.0; HEAD];
        let mut head_r = [0.0; HEAD];
        let head_n = len.min(HEAD);
        for j in 0..head_n {
            head_l[HEAD - 1 - j] = h_l.get(j).copied().unwrap_or(0.0);
            head_r[HEAD - 1 - j] = h_r.get(j).copied().unwrap_or(0.0);
        }
        let head_start = HEAD - head_n;
        let mut stages = Vec::new();
        if len > HEAD {
            let (mut b, mut start) = (64usize, HEAD);
            loop {
                let end = if 8 * b > 16384 || 32 * b >= len { len } else { 16 * b };
                stages.push(Stage::new(b, start, end, h_l, h_r));
                if end >= len {
                    break;
                }
                start = end;
                b *= 8;
            }
        }
        let ring = stages.last().map_or(HEAD, |s| (2 * s.b).next_power_of_two());
        Convolver {
            len,
            head_l,
            head_r,
            head_start,
            hist_l: [0.0; HEAD + CHUNK],
            hist_r: [0.0; HEAD + CHUNK],
            stages,
            ring_l: vec![0.0; ring],
            ring_r: vec![0.0; ring],
            ring_mask: ring - 1,
            pos: 0,
            use_avx2: has_avx2_fma(),
        }
    }

    /// IR length in samples.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Clears all history, as if no sample had been processed.
    pub fn reset(&mut self) {
        self.hist_l.fill(0.0);
        self.hist_r.fill(0.0);
        self.ring_l.fill(0.0);
        self.ring_r.fill(0.0);
        self.pos = 0;
        for s in &mut self.stages {
            s.reset();
        }
    }

    /// Audio thread. Convolves `l` and `r` in place, any length, and writes
    /// `input * dry + convolved * wet`.
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32], dry: f32, wet: f32) {
        let total = l.len().min(r.len());
        let mut off = 0;
        let mut yl = [0.0f32; CHUNK];
        let mut yr = [0.0f32; CHUNK];
        while off < total {
            let pos0 = self.pos as usize;
            // Never cross a 64-sample boundary, so stage boundaries only happen at i = 0.
            let chunk = (total - off).min(CHUNK - (pos0 & (CHUNK - 1)));
            let xl = &mut l[off..off + chunk];
            let xr = &mut r[off..off + chunk];
            // A non-finite sample reads as silence. In the FFT stages it would smear over a
            // whole frame, onto both channels (they share one complex frame), and stay in the
            // frequency-domain delay line for the length of the IR.
            for v in xl.iter_mut().chain(xr.iter_mut()) {
                if !v.is_finite() {
                    *v = 0.0;
                }
            }

            yl[..chunk].fill(0.0);
            yr[..chunk].fill(0.0);

            // 1. Stage boundaries (at k0 == 0, reading the ring before current input is written)
            //    and accumulating stage front buffers.
            for st in &mut self.stages {
                let b = st.b;
                let k0 = pos0 & (b - 1);
                if k0 == 0 {
                    st.finish(self.use_avx2);
                    std::mem::swap(&mut st.out_front_l, &mut st.out_back_l);
                    std::mem::swap(&mut st.out_front_r, &mut st.out_back_r);
                    let n = 2 * b;
                    let base = pos0.wrapping_sub(n) & self.ring_mask;
                    let first = (self.ring_l.len() - base).min(n);
                    for j in 0..first {
                        st.frame[j] = Complex32::new(self.ring_l[base + j], self.ring_r[base + j]);
                    }
                    for j in first..n {
                        st.frame[j] = Complex32::new(self.ring_l[j - first], self.ring_r[j - first]);
                    }
                    st.steps_done = 0;
                }
                let fl = &st.out_front_l[k0..k0 + chunk];
                let fr = &st.out_front_r[k0..k0 + chunk];
                for i in 0..chunk {
                    yl[i] += fl[i];
                    yr[i] += fr[i];
                }
                let k_end = k0 + chunk - 1;
                if k_end > 0 {
                    let target = k_end * st.total_steps() / b;
                    st.advance_to(target, self.use_avx2);
                }
            }

            // 2. Append chunk to ring (power-of-2 >= 128, so a chunk never wraps).
            if !self.stages.is_empty() {
                let ri = pos0 & self.ring_mask;
                self.ring_l[ri..ri + chunk].copy_from_slice(xl);
                self.ring_r[ri..ri + chunk].copy_from_slice(xr);
            }

            // 3. Direct-form FIR for the head taps (0..128) over the whole chunk at once.
            self.hist_l[HEAD..HEAD + chunk].copy_from_slice(xl);
            self.hist_r[HEAD..HEAD + chunk].copy_from_slice(xr);
            if self.head_start < HEAD {
                fir_add(
                    self.use_avx2,
                    &self.head_l[self.head_start..],
                    &self.hist_l[self.head_start + 1..],
                    &mut yl[..chunk],
                );
                fir_add(
                    self.use_avx2,
                    &self.head_r[self.head_start..],
                    &self.hist_r[self.head_start + 1..],
                    &mut yr[..chunk],
                );
            }
            self.hist_l.copy_within(chunk..HEAD + chunk, 0);
            self.hist_r.copy_within(chunk..HEAD + chunk, 0);

            // 4. Dry/wet mix.
            for i in 0..chunk {
                xl[i] = xl[i] * dry + yl[i] * wet;
                xr[i] = xr[i] * dry + yr[i] * wet;
            }
            self.pos += chunk as u64;
            off += chunk;
        }
    }
}

/// Adds `sum_{j} head[j] * hist[i + j]` into `out[i]` for `i in 0..out.len()`.
#[inline]
fn fir_add(use_avx2: bool, head: &[f32], hist: &[f32], out: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    if use_avx2 {
        // SAFETY: AVX2+FMA checked at construction; `hist.len() >= head.len() + out.len() - 1`.
        unsafe { fir_add_avx2(head, hist, out) };
        return;
    }
    let _ = use_avx2;
    let taps = head.len();
    let n = out.len();
    let mut i = 0;
    while i + 8 <= n {
        let mut acc = [
            out[i],
            out[i + 1],
            out[i + 2],
            out[i + 3],
            out[i + 4],
            out[i + 5],
            out[i + 6],
            out[i + 7],
        ];
        for j in 0..taps {
            let h = head[j];
            let x = &hist[i + j..i + j + 8];
            for k in 0..8 {
                acc[k] += h * x[k];
            }
        }
        out[i..i + 8].copy_from_slice(&acc);
        i += 8;
    }
    for (o, hrow) in out[i..].iter_mut().zip(hist[i..].windows(taps)) {
        let mut s = *o;
        for (&hj, &xj) in head.iter().zip(hrow) {
            s += hj * xj;
        }
        *o = s;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn fir_add_avx2(head: &[f32], hist: &[f32], out: &mut [f32]) {
    use std::arch::x86_64::*;
    let taps = head.len();
    let n = out.len();
    let ph = head.as_ptr();
    let px = hist.as_ptr();
    let po = out.as_mut_ptr();
    let mut i = 0;
    // 64 outputs at a time (8 YMM accumulators): one broadcast of head[j] serves the full chunk.
    while i + 64 <= n {
        unsafe {
            let mut a0 = _mm256_loadu_ps(po.add(i));
            let mut a1 = _mm256_loadu_ps(po.add(i + 8));
            let mut a2 = _mm256_loadu_ps(po.add(i + 16));
            let mut a3 = _mm256_loadu_ps(po.add(i + 24));
            let mut a4 = _mm256_loadu_ps(po.add(i + 32));
            let mut a5 = _mm256_loadu_ps(po.add(i + 40));
            let mut a6 = _mm256_loadu_ps(po.add(i + 48));
            let mut a7 = _mm256_loadu_ps(po.add(i + 56));
            for j in 0..taps {
                let h = _mm256_broadcast_ss(&*ph.add(j));
                let row = px.add(i + j);
                a0 = _mm256_fmadd_ps(h, _mm256_loadu_ps(row), a0);
                a1 = _mm256_fmadd_ps(h, _mm256_loadu_ps(row.add(8)), a1);
                a2 = _mm256_fmadd_ps(h, _mm256_loadu_ps(row.add(16)), a2);
                a3 = _mm256_fmadd_ps(h, _mm256_loadu_ps(row.add(24)), a3);
                a4 = _mm256_fmadd_ps(h, _mm256_loadu_ps(row.add(32)), a4);
                a5 = _mm256_fmadd_ps(h, _mm256_loadu_ps(row.add(40)), a5);
                a6 = _mm256_fmadd_ps(h, _mm256_loadu_ps(row.add(48)), a6);
                a7 = _mm256_fmadd_ps(h, _mm256_loadu_ps(row.add(56)), a7);
            }
            _mm256_storeu_ps(po.add(i), a0);
            _mm256_storeu_ps(po.add(i + 8), a1);
            _mm256_storeu_ps(po.add(i + 16), a2);
            _mm256_storeu_ps(po.add(i + 24), a3);
            _mm256_storeu_ps(po.add(i + 32), a4);
            _mm256_storeu_ps(po.add(i + 40), a5);
            _mm256_storeu_ps(po.add(i + 48), a6);
            _mm256_storeu_ps(po.add(i + 56), a7);
        }
        i += 64;
    }
    // 32 outputs at a time (4 YMM accumulators).
    while i + 32 <= n {
        unsafe {
            let mut a0 = _mm256_loadu_ps(po.add(i));
            let mut a1 = _mm256_loadu_ps(po.add(i + 8));
            let mut a2 = _mm256_loadu_ps(po.add(i + 16));
            let mut a3 = _mm256_loadu_ps(po.add(i + 24));
            for j in 0..taps {
                let h = _mm256_broadcast_ss(&*ph.add(j));
                let row = px.add(i + j);
                a0 = _mm256_fmadd_ps(h, _mm256_loadu_ps(row), a0);
                a1 = _mm256_fmadd_ps(h, _mm256_loadu_ps(row.add(8)), a1);
                a2 = _mm256_fmadd_ps(h, _mm256_loadu_ps(row.add(16)), a2);
                a3 = _mm256_fmadd_ps(h, _mm256_loadu_ps(row.add(24)), a3);
            }
            _mm256_storeu_ps(po.add(i), a0);
            _mm256_storeu_ps(po.add(i + 8), a1);
            _mm256_storeu_ps(po.add(i + 16), a2);
            _mm256_storeu_ps(po.add(i + 24), a3);
        }
        i += 32;
    }
    while i + 8 <= n {
        unsafe {
            let mut a0 = _mm256_loadu_ps(po.add(i));
            for j in 0..taps {
                let h = _mm256_broadcast_ss(&*ph.add(j));
                a0 = _mm256_fmadd_ps(h, _mm256_loadu_ps(px.add(i + j)), a0);
            }
            _mm256_storeu_ps(po.add(i), a0);
        }
        i += 8;
    }
    while i < n {
        let mut s = out[i];
        let mut j = 0;
        let mut acc = _mm256_setzero_ps();
        while j + 8 <= taps {
            unsafe {
                acc = _mm256_fmadd_ps(_mm256_loadu_ps(ph.add(j)), _mm256_loadu_ps(px.add(i + j)), acc);
            }
            j += 8;
        }
        let lo = _mm256_castps256_ps128(acc);
        let hi = _mm256_extractf128_ps(acc, 1);
        let s4 = _mm_add_ps(lo, hi);
        let shuf = _mm_movehdup_ps(s4);
        let s2 = _mm_add_ps(s4, shuf);
        let shuf2 = _mm_movehl_ps(s2, s2);
        s += _mm_cvtss_f32(_mm_add_ss(s2, shuf2));
        while j < taps {
            s += head[j] * hist[i + j];
            j += 1;
        }
        out[i] = s;
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Small deterministic generator (xorshift), values in -1..1.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            ((self.0 >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
        }
        fn vec(&mut self, n: usize, scale: f32) -> Vec<f32> {
            (0..n).map(|_| self.next() * scale).collect()
        }
    }

    fn direct(x: &[f32], h: &[f32]) -> Vec<f64> {
        (0..x.len())
            .map(|n| {
                let m = h.len().min(n + 1);
                (0..m).map(|j| h[j] as f64 * x[n - j] as f64).sum()
            })
            .collect()
    }

    fn run(conv: &mut Convolver, xl: &[f32], xr: &[f32], blocks: &mut dyn FnMut() -> usize) -> (Vec<f32>, Vec<f32>) {
        let mut l = xl.to_vec();
        let mut r = xr.to_vec();
        let mut i = 0;
        while i < l.len() {
            let n = blocks().min(l.len() - i);
            conv.process(&mut l[i..i + n], &mut r[i..i + n], 0.0, 1.0);
            i += n;
        }
        (l, r)
    }

    fn max_err(a: &[f32], b: &[f64]) -> f64 {
        a.iter().zip(b).map(|(x, y)| (*x as f64 - y).abs()).fold(0.0, f64::max)
    }

    #[test]
    fn stage_layout() {
        let lay = |len: usize| -> Vec<(usize, usize)> {
            let h = vec![0.0; len];
            Convolver::new(&h, &h).stages.iter().map(|s| (s.b, s.p)).collect()
        };
        assert_eq!(lay(128), vec![]);
        assert_eq!(lay(129), vec![(64, 1)]);
        assert_eq!(lay(2048), vec![(64, 30)]);
        assert_eq!(lay(2049), vec![(64, 14), (512, 3)]);
        assert_eq!(lay(16385), vec![(64, 14), (512, 14), (4096, 3)]);
        assert_eq!(lay(960_000), vec![(64, 14), (512, 14), (4096, 233)]);
    }

    #[test]
    fn matches_direct_convolution() {
        let mut rng = Rng(0x9e3779b97f4a7c15);
        for &len in &[1usize, 100, 128, 129, 1000, 5000, 20000] {
            let scale = 1.0 / (len as f32).sqrt();
            let hl = rng.vec(len, scale);
            let hr = rng.vec(len, scale);
            let n = len + 9000;
            let xl = rng.vec(n, 1.0);
            let xr = rng.vec(n, 1.0);
            let want_l = direct(&xl, &hl);
            let want_r = direct(&xr, &hr);
            let mut conv = Convolver::new(&hl, &hr);
            for &bs in &[1usize, 32, 64, 128, 512, 1000, 4096, 5000] {
                conv.reset();
                let (l, r) = run(&mut conv, &xl, &xr, &mut || bs);
                let e = max_err(&l, &want_l).max(max_err(&r, &want_r));
                assert!(e < 1e-4, "len {len} block {bs}: error {e}");
            }
            // Block sizes that change from call to call.
            let sizes = [1usize, 7, 64, 333, 4096, 2, 5000, 129, 31];
            let mut i = 0;
            conv.reset();
            let (l, r) = run(&mut conv, &xl, &xr, &mut || {
                i += 1;
                sizes[i % sizes.len()]
            });
            let e = max_err(&l, &want_l).max(max_err(&r, &want_r));
            assert!(e < 1e-4, "len {len} varying blocks: error {e}");
        }
    }

    #[test]
    fn mono_ir_on_both_sides() {
        let mut rng = Rng(42);
        let h = rng.vec(3000, 0.02);
        let xl = rng.vec(6000, 1.0);
        let xr = rng.vec(6000, 1.0);
        let mut conv = Convolver::new(&h, &h);
        let (l, r) = run(&mut conv, &xl, &xr, &mut || 256);
        assert!(max_err(&l, &direct(&xl, &h)) < 1e-4);
        assert!(max_err(&r, &direct(&xr, &h)) < 1e-4);
    }

    #[test]
    fn impulse_gives_ir_at_sample_zero() {
        let mut rng = Rng(7);
        let h = rng.vec(10000, 0.5);
        let mut l = vec![0.0; 12000];
        l[0] = 1.0;
        let mut r = l.clone();
        let mut conv = Convolver::new(&h, &h);
        for (cl, cr) in l.chunks_mut(128).zip(r.chunks_mut(128)) {
            conv.process(cl, cr, 0.0, 1.0);
        }
        for i in 0..12000 {
            let want = h.get(i).copied().unwrap_or(0.0);
            assert!((l[i] - want).abs() < 1e-5, "sample {i}: {} vs {want}", l[i]);
            assert!((r[i] - want).abs() < 1e-5);
        }
    }

    #[test]
    fn dry_wet_mix() {
        let h = [0.5f32];
        let mut conv = Convolver::new(&h, &h);
        let mut l = [1.0, 2.0];
        let mut r = [-1.0, 0.0];
        conv.process(&mut l, &mut r, 0.25, 2.0);
        assert_eq!(l, [1.25, 2.5]);
        assert_eq!(r, [-1.25, 0.0]);
    }

    #[test]
    fn non_finite_input_reads_as_silence() {
        // Three FFT stages and the direct head: a burst on the left only must not reach the
        // right (they share a complex frame), nor stay in any stage once it would have left.
        let mut rng = Rng(11);
        let h = rng.vec(20000, 0.01);
        let xl = rng.vec(30000, 1.0);
        let xr = rng.vec(30000, 1.0);
        let mut bad_l = xl.clone();
        for (i, v) in bad_l[1000..1300].iter_mut().enumerate() {
            *v = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY][i % 3];
        }
        let mut clean_l = xl.clone();
        clean_l[1000..1300].fill(0.0);
        let mut conv = Convolver::new(&h, &h);
        let (l, r) = run(&mut conv, &bad_l, &xr, &mut || 256);
        conv.reset();
        let (want_l, want_r) = run(&mut conv, &clean_l, &xr, &mut || 256);
        assert!(l.iter().chain(&r).all(|v| v.is_finite()));
        assert_eq!((l, r), (want_l, want_r));
    }

    #[test]
    fn fft_scratch_carries_nothing_between_calls() {
        // rustfft may leave anything in its scratch buffer; the stages reuse theirs on every
        // frame. Poisoned with NaN, it must not change a single output sample.
        let mut rng = Rng(5);
        let h = rng.vec(20000, 0.01);
        let xl = rng.vec(25088, 1.0);
        let xr = rng.vec(25088, 1.0);
        let mut conv = Convolver::new(&h, &h);
        let (want_l, want_r) = run(&mut conv, &xl, &xr, &mut || 512);
        conv.reset();
        let mut i = 0;
        let (mut l, mut r) = (xl.clone(), xr.clone());
        while i < l.len() {
            for st in &mut conv.stages {
                st.scratch.fill(Complex32::new(f32::NAN, f32::NAN));
            }
            conv.process(&mut l[i..i + 512], &mut r[i..i + 512], 0.0, 1.0);
            i += 512;
        }
        assert_eq!((l, r), (want_l, want_r));
    }
}
