use super::{Engine, MAX_BANDS};
use crate::{dsp::tuner::MonoRing, util::AtomicF32};
use rustfft::{Fft, FftPlanner, num_complex::Complex32};
use std::sync::Arc;

/// Single audio writer, independent readers for the tile and editor.
pub struct Measurements {
    ring: MonoRing,
    live: [AtomicF32; MAX_BANDS],
    peak: AtomicF32,
}

impl Default for Measurements {
    fn default() -> Self {
        Self {
            ring: MonoRing::new(),
            live: std::array::from_fn(|_| AtomicF32::new(0.)),
            peak: AtomicF32::new(0.),
        }
    }
}

impl Measurements {
    /// Publish processed audio and dynamic offsets once per callback.
    pub fn publish(&self, e: &Engine, l: &[f32], r: &[f32]) {
        let n = l.len().min(r.len());
        self.ring.push_stereo(&l[..n], &r[..n]);
        let peak = l[..n].iter().chain(&r[..n]).fold(0f32, |p, x| p.max(x.abs()));
        self.peak.raise(peak);
        for (i, v) in self.live.iter().enumerate() {
            v.set(e.live_gain(i));
        }
    }

    /// Reset at a stream restart or sample rate change.
    pub fn clear(&self) {
        self.ring.clear();
        self.peak.set(0.);
        for v in &self.live {
            v.set(0.);
        }
    }

    /// Dynamic gain in dB for each band index. Unused entries are zero.
    pub fn live_gains(&self) -> [f32; MAX_BANDS] {
        std::array::from_fn(|i| self.live[i].get())
    }

    /// Highest absolute output sample across both channels since the last read.
    pub fn take_peak_db(&self) -> f32 {
        20. * self.peak.swap(0.).max(1e-6).log10()
    }

    /// Copy the latest post-EQ mono samples, if available.
    pub fn copy_latest(&self, dst: &mut [f32]) -> bool {
        self.ring.copy_latest(dst)
    }
}

/// UI-owned spectrum. Keep one per window to reuse FFT plans and display history.
pub struct Analyzer {
    /// Low, Medium, High and Maximum, indexed from zero.
    pub resolution: usize,
    /// Very Slow through Very Fast, indexed from zero.
    pub speed: usize,
    /// Display tilt in dB/octave about 1 kHz.
    pub tilt: f32,
    /// Hold a second line at the loudest value of each column.
    pub freeze: bool,
    plan: Option<Arc<dyn Fft<f32>>>,
    /// Hann, for the size of `plan`.
    window: Vec<f32>,
    input: Vec<f32>,
    bins: Vec<Complex32>,
    scratch: Vec<Complex32>,
    shown: Vec<f32>,
    peaks: Vec<f32>,
}

impl Default for Analyzer {
    fn default() -> Self {
        Self {
            resolution: 2,
            speed: 2,
            tilt: 4.5,
            freeze: false,
            plan: None,
            window: Vec::new(),
            input: Vec::new(),
            bins: Vec::new(),
            scratch: Vec::new(),
            shown: Vec::new(),
            peaks: Vec::new(),
        }
    }
}

impl Analyzer {
    /// Held levels in dB, empty when Freeze is off.
    pub fn peaks(&self) -> &[f32] {
        &self.peaks
    }

    /// One value in dB per graph frequency, or an empty slice while the ring fills.
    /// Call from the UI with the time since the last paint in seconds.
    pub fn update(&mut self, meters: &Measurements, sr: f64, hz: &[f64], dt: f32) -> &[f32] {
        let n = 2048 << self.resolution.min(3);
        if self.input.len() != n {
            self.input.resize(n, 0.);
            self.bins.resize(n, Complex32::default());
            let plan = FftPlanner::new().plan_fft_forward(n);
            self.scratch
                .resize(plan.get_inplace_scratch_len(), Complex32::default());
            self.plan = Some(plan);
            self.window = (0..n)
                .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / n as f32).cos())
                .collect();
        }
        if !self.freeze || self.peaks.len() != hz.len() {
            self.peaks.clear();
        }
        if !meters.copy_latest(&mut self.input) {
            return &[];
        }
        for ((v, x), w) in self.bins.iter_mut().zip(&self.input).zip(&self.window) {
            *v = Complex32::from(x * w);
        }
        if let Some(plan) = &self.plan {
            plan.process_with_scratch(&mut self.bins, &mut self.scratch);
        }
        self.shown.resize(hz.len(), -120.);
        let fall = [8., 15., 30., 60., 120.][self.speed.min(4)] * dt.clamp(0., 0.1);
        for (i, &f) in hz.iter().enumerate() {
            let bin = |x: f64| x * n as f64 / sr;
            let lo = bin(f / 1.01).floor() as usize;
            let hi = (bin(hz.get(i + 1).copied().unwrap_or(f * 1.01)).ceil() as usize).min(n / 2);
            let max = self
                .bins
                .get(lo..=hi)
                .unwrap_or_default()
                .iter()
                .fold(0f32, |p, x| p.max(x.norm()));
            let level = 20. * (max * 4. / n as f32).max(1e-7).log10() + self.tilt * (f.max(1.) as f32 / 1000.).log2();
            self.shown[i] = level.max(self.shown[i] - fall);
        }
        if self.freeze {
            self.peaks.resize(hz.len(), f32::NEG_INFINITY);
            for (p, v) in self.peaks.iter_mut().zip(&self.shown) {
                *p = p.max(*v);
            }
        }
        &self.shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::eq::{Prepared, Settings};

    #[test]
    fn fft_calibration_decay_and_hold() {
        let m = Measurements::default();
        let e = Engine::new(Prepared::new(Settings::default(), 48000.));
        let mut a = Analyzer {
            freeze: true,
            tilt: 0.,
            ..Analyzer::default()
        };
        let wave: Vec<_> = (0..16384)
            .map(|i| (std::f32::consts::TAU * i as f32 / 32.).sin())
            .collect();
        let silence = vec![0.; wave.len()];
        assert!(!m.copy_latest(&mut [0.; 128]));
        m.publish(&e, &wave, &silence);
        assert!(m.take_peak_db().abs() < 1e-6);
        assert_eq!(m.take_peak_db(), -120.);
        for res in 0..4 {
            a.resolution = res;
            let y = a.update(&m, 48000., &[1500.], 0.1);
            assert!((y[0] + 6.0206).abs() < 0.001);
        }
        m.publish(&e, &silence, &silence);
        assert!((a.update(&m, 48000., &[1500.], 1.)[0] + 9.0206).abs() < 0.001);
        assert!((a.peaks()[0] + 6.0206).abs() < 0.001);
        a.freeze = false;
        a.update(&m, 48000., &[1500.], 0.1);
        assert!(a.peaks().is_empty());
    }
}
