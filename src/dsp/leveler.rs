//! RL-2A. A linked feedback detector drives five opto cells. Only the detector
//! sees the HF control, and only the output stage sees make-up gain.
mod tables;

use std::f64::consts::{PI, SQRT_2};
use tables::{GAIN, HF, LIGHT, PEAK, TUBE};

/// Knobs in percent and the Comp/Limit switch.
#[derive(Clone, Copy)]
pub struct Settings {
    pub peak: f32,
    pub gain: f32,
    pub hf: f32,
    pub mix: f32,
    pub limit: bool,
}

fn taper(percent: f32, table: &[f32; 37], bottom: f32) -> f32 {
    let x = percent * 0.36 - 2.0;
    if x < 0.0 {
        return ((x + 2.0) * 0.5).clamp(0.0, 1.0) * bottom;
    }
    let i = (x as usize).min(35);
    let db = table[i] + (x - i as f32).min(1.0) * (table[i + 1] - table[i]);
    10.0_f32.powf(db / 20.0)
}

impl Settings {
    fn targets(self) -> [f32; 3] {
        [
            taper(self.peak, &PEAK, 0.08759917) * 0.979_151_7,
            taper(self.gain, &GAIN, 0.07968013),
            self.mix * 0.01,
        ]
    }
}

struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
}

impl Biquad {
    // Bilinear transform of (high * s² + b*s + 1)/(s² + a*s + 1).
    fn new(sr: f64, hz: f64, b: f64, high: f64, a: f64) -> Self {
        // Keep the 5.6 kHz shelf below Nyquist even on low-rate devices.
        let k = (PI * (hz / sr).min(0.49)).tan();
        let k2 = k * k;
        let d = 1.0 + a * k + k2;
        Self {
            b: [k2 + b * k + high, 2.0 * (k2 - high), k2 - b * k + high].map(|v| (v / d) as f32),
            a: [2.0 * (k2 - 1.0), 1.0 - a * k + k2].map(|v| (v / d) as f32),
        }
    }

    fn hf(sr: f64, h: f64) -> Self {
        let j = HF.partition_point(|row| row[0] <= h).clamp(1, HF.len() - 1);
        let (lo, hi) = (HF[j - 1], HF[j]);
        let t = (h - lo[0]) / (hi[0] - lo[0]);
        let f = |i: usize| lo[i] * (hi[i] / lo[i]).powf(t);
        let centre = f(1);
        Self::new(sr, centre, f(2) / centre, 1.0, f(3) / centre)
    }

    fn run(&self, x: f32, state: &mut [f32; 2]) -> f32 {
        let y = self.b[0] * x + state[0];
        *state = [self.b[1] * x - self.a[0] * y + state[1], self.b[2] * x - self.a[1] * y];
        y
    }
}

fn light(d: f32) -> f32 {
    // The exponent selects an octave and the top five mantissa bits select a segment.
    let bits = d.to_bits();
    if bits < 0x3980_0000 {
        return 0.0;
    }
    let i = (((bits - 0x3980_0000) >> 18) as usize).min(639);
    let t = (bits & 0x3ffff) as f32 / 262144.0;
    LIGHT[i] + t * (LIGHT[i + 1] - LIGHT[i])
}

struct Cell {
    charge: f32,
    attack: f32,
    capacity: f32,
    decay: f32,
    nonlinear: f32,
}

impl Cell {
    fn bank(sr: f64) -> [Self; 5] {
        [
            (3.2165, 1481.69, 134.49266006307704, 9.99932e-7),
            (0.739867, 3025.2, 21.12075156082354, 1.0e-6),
            (0.243274, 929.426, 4.655840286054827, 6.00121),
            (0.445177, 379.75, 0.6175126590095097, 3.54041),
            (5.52074, 784.559, 148.87576466314624, 9.99907e-7),
        ]
        .map(|(a, e, d, c)| Self {
            charge: 0.0,
            attack: (a / sr) as f32,
            capacity: e,
            decay: (d / sr) as f32,
            nonlinear: (c / sr) as f32,
        })
    }

    fn step(&mut self, light: f32) -> f32 {
        // Semi-implicit Euler. The two slow cells discharge faster when heavily charged.
        let x = self.charge;
        let rise = self.attack * light;
        let fall = self.decay + self.nonlinear * x;
        self.charge += (rise * (self.capacity - x) - x * fall) / (1.0 + rise + fall);
        self.charge
    }
}

const fn parabola(x: f64) -> f64 {
    x - 0.0087 * x * x
}

const fn residual(j: usize) -> f64 {
    if j >= 55 && j <= 65 {
        return 0.0;
    }
    let i = if j > 90 { 90 } else { j };
    TUBE[i] as f64 - parabola((i as f64 - 60.0) / 10.0)
}

const fn curve(x: f64) -> f64 {
    // Catmull-Rom interpolation of only the departure from the small-signal law.
    let u = (x + 6.0) * 10.0;
    let j = u as usize;
    let t = u - j as f64;
    let (a, b, c, d) = (
        residual(j.saturating_sub(1)),
        residual(j),
        residual(j + 1),
        residual(j + 2),
    );
    let cubic = 3.0 * (b - c) + d - a;
    let quadratic = 2.0 * a - 5.0 * b + 4.0 * c - d;
    parabola(x) + b + 0.5 * ((cubic * t + quadratic) * t + c - a) * t
}

// Tube response and its integral at 1/256 intervals from -6 to +3.
static SHAPER: [(f64, f64); 2305] = {
    let mut table = [(curve(-6.0), 0.0); 2305];
    let mut i = 1;
    while i < table.len() {
        let y = curve(i as f64 / 256.0 - 6.0);
        let (prev, area) = table[i - 1];
        table[i] = (y, area + (prev + y) / 512.0);
        i += 1;
    }
    table
};

fn lookup(x: f64) -> (f64, f64, f64) {
    let u = (x + 6.0) * 256.0;
    let i = (u as usize).min(SHAPER.len() - 1);
    let (y, area) = SHAPER[i];
    let slope = if (0.0..2304.0).contains(&u) {
        (SHAPER[i + 1].0 - y) * 256.0
    } else {
        0.0
    };
    let dx = (u - i as f64) / 256.0;
    (y + slope * dx, area + dx * (y + 0.5 * slope * dx), slope)
}

fn shape(v: f32, prev: f32) -> f32 {
    if v.abs() < 0.5 && prev.abs() < 0.5 {
        return v - 0.0087 * v * v;
    }
    let delta = v as f64 - prev as f64;
    let (y, area, slope) = lookup(v as f64);
    if delta.abs() < 0.001 {
        return y as f32;
    }
    // First-order antiderivative antialiasing with a slope correction.
    let (_, last, last_slope) = lookup(prev as f64);
    ((area - last) / delta + 0.5 * delta * slope.min(last_slope)) as f32
}

#[derive(Default)]
struct Channel {
    filters: [[f32; 2]; 3],
    input: f32,
    drive: f32,
    dc: f32,
}

struct Coefficients {
    filters: [Biquad; 3],
    hf: f32,
    pre: [f32; 2],
    dc: f32,
}

impl Channel {
    fn process(&mut self, sample: &mut f32, coeff: &Coefficients, gain: f32, makeup: f32, mix: f32) -> f32 {
        let x = if sample.is_normal() { *sample } else { 0.0 };
        let mut sc = coeff.filters[0].run(x, &mut self.filters[0]);
        sc = coeff.filters[1].run(sc, &mut self.filters[1]);
        if coeff.hf > 0.0 {
            sc = coeff.filters[2].run(sc, &mut self.filters[2]);
        }

        let drive = (coeff.pre[0] * x + coeff.pre[1] * self.input) * gain * makeup;
        let y = shape(drive, self.drive);
        self.input = x;
        self.drive = drive;
        self.dc += (y - self.dc) * coeff.dc;
        let out = x + mix * ((y - self.dc) - x);
        *sample = if out.is_normal() { out } else { 0.0 };
        sc.abs()
    }

    fn valid(&mut self) -> bool {
        for v in self
            .filters
            .iter_mut()
            .flatten()
            .chain([&mut self.dc, &mut self.input, &mut self.drive])
        {
            if !v.is_finite() {
                return false;
            }
            if v.abs() < 1e-15 {
                *v = 0.0;
            }
        }
        true
    }
}

/// Filter, opto-cell and output-stage history of one stereo pair.
pub struct Leveler {
    sr: f64,
    coeff: Coefficients,
    channels: [Channel; 2],
    cells: [Cell; 5],
    gain: f32,
    previous: Option<[f32; 3]>,
    output: f32,
}

impl Leveler {
    /// Start with empty cells and unity gain.
    pub fn new(sr: f64) -> Self {
        let sr = if sr.is_finite() && sr > 0.0 { sr } else { 48000.0 };
        let rho = (sr / 48000.0).powi(2) * 0.0767;
        let a = rho / (rho + 1.0 + (2.0 * rho + 1.0).sqrt());
        Self {
            sr,
            coeff: Coefficients {
                filters: [
                    Biquad::new(sr, 139.9, 417.9 / 139.9, 1.0, 327.7 / 139.9),
                    Biquad::new(sr, 5600.0, 1.1783247444691292, 0.6942246017141191, SQRT_2),
                    Biquad::hf(sr, 0.0),
                ],
                hf: 0.0,
                pre: [(1.0 / (1.0 - a)) as f32, (-a / (1.0 - a)) as f32],
                dc: (1.0 - (-15.896458827164352 / sr).exp()) as f32,
            },
            channels: Default::default(),
            cells: Cell::bank(sr),
            gain: 1.0,
            previous: None,
            output: 0.0,
        }
    }

    /// Process in place. Returns end-of-block gain in dB and rectified output level (linear).
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32], settings: Settings) -> (f32, f32) {
        let n = l.len().min(r.len());
        if n != 0 {
            self.block(&mut l[..n], &mut r[..n], settings);
        }
        (20.0 * self.gain.max(1e-5).log10(), self.output)
    }

    fn block(&mut self, l: &mut [f32], r: &mut [f32], settings: Settings) {
        let n = l.len();
        if self.coeff.hf != settings.hf {
            self.coeff.hf = settings.hf;
            self.coeff.filters[2] = Biquad::hf(self.sr, settings.hf as f64 / 100.0);
        }
        let (feed, scale, k) = if settings.limit {
            (0.0600702, 0.6794, 0.00000999506)
        } else {
            (0.0220292, 0.66937, 0.00752723)
        };
        let target = settings.targets();
        let mut values = self.previous.replace(target).unwrap_or(target);
        let steps: [f32; 3] = std::array::from_fn(|i| (target[i] - values[i]) / n as f32);
        let (mut sum_l, mut sum_r) = (0.0_f64, 0.0_f64);
        let [left, right] = &mut self.channels;
        for (i, (l, r)) in l.iter_mut().zip(r).enumerate() {
            if i + 1 == n {
                values = target;
            } else {
                for j in 0..3 {
                    values[j] += steps[j];
                }
            }
            let [peak, makeup, mix] = values;
            let sl = left.process(l, &self.coeff, self.gain, makeup, mix);
            let sr = right.process(r, &self.coeff, self.gain, makeup, mix);
            sum_l += l.abs() as f64;
            sum_r += r.abs() as f64;

            // Both channels use the previous gain. Feedback affects the next sample.
            let intensity = light(sl.max(sr) * peak * scale * (self.gain * (1.0 - feed) + feed));
            let sum: f32 = self.cells.iter_mut().map(|c| c.step(intensity)).sum();
            self.gain = (1.0 + k * sum) / (1.0 + (1.0 + k) * sum);
        }
        for cell in &mut self.cells {
            if cell.charge.abs() < 1e-15 {
                cell.charge = 0.0;
            }
        }
        let vu = (sum_l.max(sum_r) * PI / (2.0 * n as f64)) as f32;
        self.output += (vu - self.output) * (1.0 - (-(n as f64) / (0.065 * self.sr)).exp()) as f32;
        if !self.output.is_finite() {
            self.output = 0.0;
        }
        if !self.gain.is_finite() || !left.valid() || !right.valid() {
            // The VU meter is not part of the processing state a reset rebuilds.
            let output = self.output;
            *self = Self::new(self.sr);
            self.output = output;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMP: Settings = Settings {
        peak: 50.0,
        gain: 30.0,
        hf: 0.0,
        mix: 100.0,
        limit: false,
    };

    fn tone(dsp: &mut Leveler, settings: Settings, hz: f64, amplitude: f32, ms: usize) -> f32 {
        let n = (dsp.sr * ms as f64 / 1000.0).round() as usize;
        let mut l: Vec<_> = (0..n)
            .map(|i| amplitude * (2.0 * PI * hz * i as f64 / dsp.sr).sin() as f32)
            .collect();
        dsp.process(&mut l, &mut vec![0.0; n], settings).0
    }

    #[test]
    fn tapers_and_fade_to_zero() {
        let [peak, makeup, _] = Settings { peak: 25.0, ..COMP }.targets();
        assert!((20.0 * makeup.log10() - 5.527).abs() < 0.001);
        assert!((peak - 1.2614).abs() < 0.001);
        for (table, bottom, top) in [(&GAIN, 0.07968013, 37.706), (&PEAK, 0.08759917, 38.25)] {
            assert_eq!(taper(0.0, table, bottom), 0.0);
            assert!((taper(1.0 / 0.36, table, bottom) - bottom * 0.5).abs() < 1e-6);
            assert!((taper(2.0 / 0.36, table, bottom) - bottom).abs() < 1e-5);
            assert!((20.0 * taper(100.0, table, bottom).log10() - top).abs() < 1e-5);
        }
        let mut d = Leveler::new(48000.0);
        let mut l = [1.0; 64];
        d.process(&mut l, &mut [0.0; 64], Settings { gain: 0.0, ..COMP });
        assert_eq!(l, [0.0; 64]);
        assert!(d.gain < 1.0);
        assert_eq!(
            tone(
                &mut Leveler::new(48000.0),
                Settings { peak: 0.0, ..COMP },
                1000.0,
                1.0,
                50
            ),
            0.0
        );
    }

    fn near(actual: f32, db: f32, tolerance: f32) {
        assert!((actual - db).abs() < tolerance, "{actual} vs {db}");
    }

    #[test]
    fn sidechain_response() {
        let d = Leveler::new(48000.0);
        let response = |b: &Biquad, hz: f64| {
            let omega = 2.0 * PI * hz / d.sr;
            let mag =
                |[a, b, c]: [f32; 3]| ((a + c) as f64 * omega.cos() + b as f64).hypot((a - c) as f64 * omega.sin());
            (20.0 * (mag(b.b) / mag([1.0, b.a[0], b.a[1]])).log10()) as f32
        };
        near(response(&d.coeff.filters[0], 139.9), 2.11, 0.01);
        near(response(&d.coeff.filters[1], 0.0), 0.0, 0.001);
        near(response(&d.coeff.filters[1], 24000.0), -3.17, 0.01);
        near(response(&Biquad::hf(d.sr, 1.0), 302.2), -15.40, 0.01);
        let centre = (863.7_f64 * 688.6).sqrt();
        let db = 10.0_f32 * (2340.9_f32 * 1529.8 / (5202.1 * 5400.8)).log10();
        near(response(&Biquad::hf(d.sr, 0.15), centre), db, 0.001);
    }

    #[test]
    fn comp_and_limit_settled_reduction() {
        near(
            tone(
                &mut Leveler::new(48000.0),
                Settings { peak: 25.0, ..COMP },
                1000.0,
                0.3,
                2000,
            ),
            -2.33,
            0.02,
        );
        for (amplitude, comp, limit) in [
            (0.03, -0.012, -0.013),
            (0.1, -4.096, -4.349),
            (0.3, -11.671, -12.604),
            (1.0, -20.299, -23.010),
        ] {
            for (limit, db) in [(false, comp), (true, limit)] {
                near(
                    tone(
                        &mut Leveler::new(48000.0),
                        Settings { limit, ..COMP },
                        1000.0,
                        amplitude,
                        2000,
                    ),
                    db,
                    0.005,
                );
            }
        }
    }

    #[test]
    fn burst_attack_and_program_dependent_release() {
        for sr in [44100.0, 48000.0, 96000.0] {
            // A 1 kHz burst crosses 90% of the final 18.71 dB reduction between 5 and 10 ms.
            for (ms, db) in [(1, -12.88), (5, -16.44), (10, -17.12)] {
                near(tone(&mut Leveler::new(sr), COMP, 1000.0, 0.8, ms), db, 0.05);
            }
            // Compare the rapid drop in the first 50 ms with the residual charge
            // after 1 and 3 seconds, for short and sustained excitation.
            for (ms, expected) in [
                (10, [-17.12, -11.90, -6.11, -1.87, -0.55, -0.13]),
                (2000, [-18.71, -15.97, -11.50, -5.30, -1.28, -0.24]),
            ] {
                let mut d = Leveler::new(sr);
                near(tone(&mut d, COMP, 1000.0, 0.8, ms), expected[0], 0.02);
                for (elapsed, db) in [10, 40, 150, 800, 2000].into_iter().zip(&expected[1..]) {
                    near(tone(&mut d, COMP, 0.0, 0.0, elapsed), *db, 0.02);
                }
            }
        }
    }

    #[test]
    fn hf_increases_reduction_for_highs_relative_to_lows() {
        let reduction = |hf, hz| -tone(&mut Leveler::new(48000.0), Settings { hf, ..COMP }, hz, 0.3, 2000);
        let (low, high) = (reduction(0.0, 100.0), reduction(0.0, 16000.0));
        let (low_hf, high_hf) = (reduction(100.0, 100.0), reduction(100.0, 16000.0));
        // HF is a dip, not a boost. The high tone keeps nearly all its drive.
        near(low, 12.975, 0.005);
        near(high, 8.746, 0.005);
        near(high_hf, 8.651, 0.005);
        near(low_hf, 3.508, 0.005);
        assert!(high_hf - low_hf > high - low + 8.0);
    }

    #[test]
    fn tube_curve_and_antiderivative() {
        for (x, y) in [
            (-8.0, -1.8433),
            (-3.0, -1.7287),
            (-1.0, -0.9988),
            (0.0, 0.0),
            (1.0, 0.9864),
            (1.5, 1.3873),
            (4.0, 1.4437),
        ] {
            near(shape(x, x), y, 1e-5);
        }
        near(shape(0.25, 0.0), 0.25 - 0.0087 * 0.25 * 0.25, 1e-7);
        // Numerically integrate the continuous curve independently of the lookup grid.
        let average = (0..10000).map(|i| curve(-2.0 + (i as f64 + 0.5) * 0.0004)).sum::<f64>() / 10000.0;
        near((shape(2.0, -2.0) + shape(-2.0, 2.0)) * 0.5, average as f32, 1e-6);
        near(shape(4.0, 3.5), 1.4437, 1e-6);
    }

    #[test]
    fn pre_emphasis_and_dc_blocker_on_a_step() {
        for sr in [44100.0, 48000.0, 96000.0] {
            let mut d = Leveler::new(sr);
            let frames = (sr * 0.05) as usize;
            let mut l = vec![0.1; frames + 2];
            let mut r = vec![0.0; l.len()];
            let settings = Settings { peak: 0.0, ..COMP };
            d.process(&mut l, &mut r, settings);
            // The first sample sees the FIR's leading coefficient. From the
            // second sample on, the constant drive leaves just the DC decay.
            let rho = (sr / 48000.0).powi(2) * 0.0767;
            let a = (rho + 1.0 - (2.0 * rho + 1.0).sqrt()) / rho;
            let pole = -2.0 * PI * 2.53;
            let drive = 0.1 * 10.0_f64.powf(5.527 / 20.0) / (1.0 - a);
            near(l[0], (parabola(drive) * (pole / sr).exp()) as f32, 1e-6);
            near(l[frames + 1] / l[1], (pole * 0.05).exp() as f32, 1e-5);
        }
    }

    #[test]
    fn dry_meter_and_linear_mix_ramp() {
        let dry = Settings {
            mix: 0.0,
            gain: 0.0,
            ..COMP
        };
        let mut d = Leveler::new(48000.0);
        let mut l = [0.1; 3120];
        let mut r = [-0.5; 3120];
        let (gr, vu) = d.process(&mut l, &mut r, dry);
        assert!(gr < 0.0);
        near(vu, std::f32::consts::FRAC_PI_4 * (1.0 - (-1.0_f32).exp()), 1e-6);
        assert_eq!(l, [0.1; 3120]);
        assert_eq!(r, [-0.5; 3120]);
        d.process(&mut l[..4], &mut r[..4], Settings { mix: 100.0, ..dry });
        assert_eq!(r[..4], [-0.375, -0.25, -0.125, 0.0]);
    }

    #[test]
    fn stereo_link_zero_latency_and_constant_settings_across_blocks() {
        let input: Vec<_> = (0..1024).map(|i| (i as f32 * 0.4).cos()).collect();
        let run = |block, side| {
            let mut d = Leveler::new(48000.0);
            let mut l = input.clone();
            let mut r = vec![side; input.len()];
            for (l, r) in l.chunks_mut(block).zip(r.chunks_mut(block)) {
                d.process(l, r, Settings { hf: 32.0, ..COMP });
            }
            (l, r, d.gain)
        };
        let (l, r, g) = run(1024, 0.01);
        assert!(l[0] > 0.5);
        assert!(g < 0.3 && r[500] < 0.01);
        assert_eq!(run(37, 0.01), (l, r, g));
        assert_eq!(run(64, 0.0).2, g);
    }

    #[test]
    fn silence_bad_input_and_reset() {
        let mut d = Leveler::new(48000.0);
        let mut l = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::from_bits(1), 0.0];
        let mut r = [0.0; 5];
        assert_eq!(d.process(&mut l, &mut r, COMP), (0.0, 0.0));
        assert_eq!(l, r);
        assert_eq!(r, [0.0; 5]);
        tone(&mut d, COMP, 1000.0, 0.5, 100);
        let meter = d.output;
        assert!(meter > 0.1);
        d.channels[1].filters[2][0] = f32::NAN;
        let (_, vu) = d.process(&mut [0.5; 5], &mut r, COMP);
        assert!(d.previous.is_none());
        assert_eq!(d.gain, 1.0);
        // The meter is not part of the rebuilt state: it keeps its reading.
        assert!(vu > 0.9 * meter && d.output == vu, "{vu} after {meter}");
        d.process(&mut [0.5; 5], &mut r, COMP);
        assert!(d.gain < 1.0);
        assert_eq!(r, [0.0; 5]);
    }
}
