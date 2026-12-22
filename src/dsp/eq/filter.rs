use super::{Filter, Shape};
use arrayvec::ArrayVec;
use rustfft::num_complex::Complex64 as C;
use std::f64::consts::{PI, SQRT_2, TAU};

// Flat Tilt has 18 real roots. All other shapes have at most 16.
type Roots = ArrayVec<C, 18>;
type Pair = ArrayVec<C, 2>;
pub(super) type Sections = ArrayVec<Biquad, 9>;

pub(super) fn amp(db: f64) -> f64 {
    10f64.powf(db / 20.)
}

pub(super) struct Prototype {
    zeros: Roots,
    poles: Roots,
    k: f64,
    hz: f64,
}

fn butter(n: usize, q: f64) -> Roots {
    let mut p = Roots::new();
    for i in 0..n / 2 {
        let d = ((2 * i + 1) as f64 * PI / (2 * n) as f64).sin() / if i == 0 { q } else { 1. };
        let r = C::from(d * d - 1.).sqrt();
        p.extend([-d + r, -d - r]);
    }
    if n % 2 == 1 {
        p.push(C::from(-1.));
    }
    p
}

fn brick() -> (Roots, Roots, f64) {
    let mut z = Roots::new();
    for x in [
        6.319630102603,
        2.267236840419,
        1.545615528077,
        1.291125613768,
        1.185795035442,
        1.146028246965,
    ] {
        z.extend([C::new(0., x), C::new(0., -x)]);
    }
    let mut p = Roots::new();
    for (a, b) in [
        (-0.398207021498, 0.206794182493),
        (-0.309099036306, 0.560375001377),
        (-0.197644641308, 0.792845328363),
        (-0.110453349995, 0.922640544851),
        (-0.053436615368, 0.987676933783),
        (-0.015718619795, 1.014243134434),
    ] {
        p.extend([C::new(a, b), C::new(a, -b)]);
    }
    (z, p, 3.1622776601684e-5)
}

fn shelf(n: usize, gain: f64, q: f64) -> (Roots, Roots, f64) {
    let mut p = butter(n, q);
    let s = amp(gain * 0.5 / n as f64);
    let z = p.iter().map(|r| r * s).collect();
    for r in &mut p {
        *r /= s;
    }
    (z, p, 1.)
}

impl Filter {
    pub(super) fn prototype(self) -> Prototype {
        use Shape::*;
        let n = (self.slope / 6.).round().clamp(1., 16.) as usize;
        let m = (self.slope / 12.).round().clamp(1., 8.) as usize;
        let qn = ((self.q / 0.025).ln() / 1600f64.ln()).clamp(0., 1.);
        let qs = (5. * qn - 2.5).exp2();
        let bw = SQRT_2 / self.q;
        let (mut zeros, mut poles, mut k) = match self.shape {
            Bell => shelf(m, self.gain, 1.),
            LowShelf | HighShelf => shelf(n, self.gain, qs),
            TiltShelf => shelf(n, 2. * self.gain, qs),
            LowCut | HighCut if self.slope.is_infinite() => brick(),
            LowCut | HighCut => (Roots::new(), butter(n, self.q), 1.),
            Notch | BandPass => (Roots::new(), butter(m, 1.), 1.),
            AllPass => {
                let p = butter(m, 1.);
                (p.iter().map(|r| -r.conj()).collect(), p, 1.)
            }
            FlatTilt => {
                let s = amp(self.gain / 1000f64.log2());
                let frequencies = (-10..8).map(|i| -2f64.powi(i));
                (
                    frequencies.clone().map(|x| C::from(x / s)).collect(),
                    frequencies.map(|x| C::from(x * s)).collect(),
                    1.,
                )
            }
        };
        let degree = poles.len() - zeros.len();
        if matches!(self.shape, LowCut | HighShelf | TiltShelf | Notch) {
            let product = |roots: &Roots| roots.iter().map(|r| -r).product::<C>();
            k *= (product(&zeros) / product(&poles)).re;
            for r in zeros.iter_mut().chain(&mut poles) {
                *r = 1. / *r;
            }
            if self.shape == TiltShelf {
                k /= amp(self.gain);
            }
        }
        if matches!(self.shape, Bell | BandPass | Notch | AllPass) {
            for roots in [&mut poles, &mut zeros] {
                for i in 0..roots.len() {
                    let a = roots[i] * (bw * 0.5);
                    let b = (a * a - 1.).sqrt();
                    roots[i] = a + b;
                    roots.push(a - b);
                }
            }
            if self.shape == Notch {
                for _ in 0..degree {
                    zeros.extend([C::i(), -C::i()]);
                }
            } else {
                k *= bw.powi(degree as i32);
                zeros.extend((0..degree).map(|_| C::default()));
            }
        } else if self.shape == LowCut {
            zeros.extend((0..degree).map(|_| C::default()));
        }
        let mut h = Prototype {
            zeros,
            poles,
            k,
            hz: self.hz,
        };
        if self.shape == FlatTilt {
            h.k /= h.magnitude(self.hz);
        }
        h
    }

    pub(super) fn design(self, sr: f64) -> Sections {
        let h = self.prototype();
        let poles = groups(&h.poles);
        let mut zeros = groups(&h.zeros);
        zeros.sort_by_key(|g| std::cmp::Reverse(g.len()));
        let mut assigned: [Pair; 9] = std::array::from_fn(|_| Pair::new());
        for z in zeros {
            let distance = |r: C| (r.norm().ln() - z[0].norm().max(1e-12).ln()).abs();
            let nearest = poles
                .iter()
                .enumerate()
                .filter(|(i, p)| assigned[*i].len() + z.len() <= p.len())
                .min_by_key(|(_, p)| (distance(p[0]) * 1e10).round() as i64);
            if let Some((i, _)) = nearest {
                assigned[i].extend(z);
            }
        }
        let w = TAU * self.hz / sr;
        let matched = self.slope >= 24.
            && matches!(
                self.shape,
                Shape::Bell | Shape::HighShelf | Shape::LowShelf | Shape::TiltShelf
            )
            && h.poles.iter().chain(&h.zeros).all(|r| r.im.abs() * w < 0.98 * PI);
        let mut sections: Sections = poles
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let mut num = poly(&assigned[i]);
                if i == 0 {
                    for x in &mut num {
                        *x *= h.k;
                    }
                }
                // Match both roots of steep gain sections. Fitting the
                // numerator independently can turn a narrow boost into a notch.
                if matched && p.len() == assigned[i].len() {
                    let mapped = |roots: &Pair| {
                        let x = (roots[0] * w).exp();
                        let y = roots.get(1).map_or(C::default(), |r| (r * w).exp());
                        [1., -(x + y).re, (x * y).re]
                    };
                    let a = mapped(p);
                    let b = mapped(&assigned[i]);
                    let g = num[0] / poly(p)[0] * a.iter().sum::<f64>() / b.iter().sum::<f64>();
                    return Biquad {
                        a: [a[1], a[2]],
                        b: b.map(|v| v * g),
                    };
                }
                // Poles past the clamp cannot be matched, the zeros of a gain
                // shape still can: map the zeros and fit the poles instead.
                if p[0].im.abs() * w >= 0.98 * PI
                    && self.shape.has_gain()
                    && assigned[i].len() == 2
                    && assigned[i][0].im.abs() * w < 0.98 * PI
                {
                    let inv = fit(&assigned[i], poly(p), w, false);
                    let scale = num[2] / inv.b[0];
                    return Biquad {
                        a: [inv.b[1] / inv.b[0], inv.b[2] / inv.b[0]],
                        b: [scale, inv.a[0] * scale, inv.a[1] * scale],
                    };
                }
                fit(p, num, w, self.shape == Shape::AllPass)
            })
            .collect();
        if self.shape == Shape::Bell && self.slope >= 24. {
            // Always add the section, unity when unused: a gliding band must
            // keep its section count, or its filter state would be reset.
            let mut shelf = Biquad {
                a: [0., 0.],
                b: [1., 0., 0.],
            };
            if matched {
                // The broad upper skirt can reach the first image. Restore the
                // analog magnitude at Nyquist and 80% of Nyquist with a shelf.
                let ratio =
                    |x: f64| h.magnitude(x * sr / 2.) / sections.iter().map(|b| b.magnitude(x * PI)).product::<f64>();
                let g = ratio(1.);
                let v = ratio(0.8).powi(2);
                let t = ((v - 1.) / (g * g - v)).sqrt() / (0.4 * PI).tan();
                if (1e-6..1e6).contains(&t) && (g - 1.).abs() > 1e-6 {
                    shelf = Biquad {
                        a: [(1. - t) / (1. + t), 0.],
                        b: [(1. + g * t) / (1. + t), (1. - g * t) / (1. + t), 0.],
                    };
                }
            }
            sections.push(shelf);
        }
        sections
    }
}

impl Prototype {
    pub(super) fn magnitude(&self, hz: f64) -> f64 {
        let s = C::new(0., hz / self.hz);
        let power = |rs: &Roots| rs.iter().map(|r| (s - r).norm_sqr()).product::<f64>();
        self.k.abs() * (power(&self.zeros) / power(&self.poles)).sqrt()
    }
}

fn groups(roots: &Roots) -> ArrayVec<Pair, 9> {
    let mut pairs = ArrayVec::new();
    let mut real = Roots::new();
    for &r in roots {
        let t = 1e-9 * r.norm().max(1e-9);
        if r.im > t {
            pairs.push(Pair::from([r, r.conj()]));
        } else if r.im.abs() <= t {
            real.push(C::from(r.re));
        }
    }
    real.sort_by(|x, y| x.re.abs().total_cmp(&y.re.abs()));
    for chunk in real.chunks(2) {
        pairs.push(chunk.iter().copied().collect());
    }
    // Equal-radius Butterworth sections must stay in prototype order. Use a
    // transitive key for both sorts so rounding noise cannot resolve a tie.
    pairs.sort_by_key(|p| (p[0].norm().max(1e-12).ln() * 1e10).round() as i64);
    pairs
}

fn poly(roots: &Pair) -> [f64; 3] {
    match roots.as_slice() {
        [x, y] => [(x * y).re, -(x + y).re, 1.],
        [x] => [-x.re, 1., 0.],
        _ => [1., 0., 0.],
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Biquad {
    pub a: [f64; 2],
    pub b: [f64; 3],
}

fn fit(p: &Pair, n: [f64; 3], w: f64, all_pass: bool) -> Biquad {
    let d = poly(p);
    let analog = |omega: f64| {
        let x = omega / w;
        let power = |[a, b, c]: [f64; 3]| (a - c * x * x).powi(2) + (b * x).powi(2);
        power(n) / power(d)
    };
    if p.len() == 1 {
        let zp = (p[0].re * w).max(-60.).exp();
        let dc = analog(0.).sqrt() * (1. - zp);
        let ny = analog(PI).sqrt() * (1. + zp);
        return Biquad {
            a: [-zp, 0.],
            b: if all_pass {
                [-zp, 1., 0.]
            } else {
                [(dc + ny) * 0.5, (dc - ny) * 0.5, 0.]
            },
        };
    }
    // A transformed pole can exceed Nyquist even for an in-band centre.
    // Scale both coordinates to retain its damping ratio.
    let map = |r: C| (r * w.min(0.98 * PI / r.im.abs())).exp();
    let z1 = map(p[0]);
    let z2 = map(p[1]);
    let a1 = -(z1 + z2).re;
    let a2 = (z1 * z2).re;
    let dc = (1. + a1 + a2).powi(2);
    let ny = (1. - a1 + a2).powi(2);
    let wp = d[0].sqrt() * w;
    let wz = (n[0] / n[2]).sqrt() * w;
    let grid = |limit: f64| (-8..=8).map(move |i| (wp * (i as f64 * 0.5).exp2()).clamp(1e-4, limit));
    // Evaluate the matched denominator directly to avoid cancellation near low resonances.
    let target = |omega: f64| {
        let (s, c) = omega.sin_cos();
        ((a1 + (1. + a2) * c).powi(2) + ((1. - a2) * s).powi(2)) * analog(omega)
    };
    let b = if all_pass {
        [a2, a1, 1.]
    } else if n[0] == 0. && n[1] == 0. {
        let x = wp.clamp(1e-4, 0.9 * PI);
        let g = target(x).sqrt() / (4. * (x * 0.5).sin().powi(2));
        [g, -2. * g, g]
    } else if n[0] > 0. && n[1] == 0. && n[2] > 0. && wz < 0.999 * PI {
        // Above a quarter of the rate much of the log grid clamps at Nyquist
        // and the fit drifts at low frequencies. Match the DC level instead.
        let g = if wz > 0.5 * PI {
            target(0.).sqrt() / (2. * (1. - wz.cos()))
        } else {
            let mut sum = 0.;
            let mut count = 0usize;
            for x in grid(PI).filter(|x| (x / wz).ln().abs() > 0.1) {
                sum += 0.5 * target(x).max(1e-300).ln() - (2. * (x.cos() - wz.cos())).abs().max(1e-300).ln();
                count += 1;
            }
            (sum / count.max(1) as f64).exp()
        };
        [g, -2. * wz.cos() * g, g]
    } else {
        // DC and Nyquist fix two terms of the squared magnitude. Fit the
        // remaining one by relative least squares, then factor the numerator.
        let b0 = dc * analog(0.);
        let b1 = ny * analog(PI);
        let (mut s1, mut s2) = (0., 0.);
        // The real poles of Flat Tilt can sit many octaves above the
        // signal. Include in-band points when the log grid collapses.
        for x in grid(0.995 * PI).chain([0.3 * PI, 0.5 * PI, 0.7 * PI].into_iter().filter(|_| wp > PI)) {
            let t = target(x);
            if t <= 1e-30 {
                continue;
            }
            let v = (0.5 * x).sin().powi(2);
            let u = 4. * v * (1. - v) / t;
            s1 += (1. - ((1. - v) * b0 + v * b1) / t) * u;
            s2 += u * u;
        }
        let b2 = if s2 > 0. { s1 / s2 } else { 0. };
        let mid = (b0.sqrt() + b1.sqrt()) * 0.5;
        let gain = (mid + (mid * mid + b2).max(0.).sqrt()) * 0.5;
        let sign = if n[0] < 0. { -1. } else { 1. };
        [gain, 0.5 * (b0.sqrt() - b1.sqrt()), -b2 / (4. * gain)].map(|x| x * sign)
    };
    Biquad { a: [a1, a2], b }
}

impl Biquad {
    pub(super) fn magnitude(self, w: f64) -> f64 {
        let z = C::from_polar(1., -w);
        let [b0, b1, b2] = self.b;
        let [a1, a2] = self.a;
        ((b0 + z * (b1 + z * b2)) / (1. + z * (a1 + z * a2))).norm()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::eq::{Band, SLOPES};
    use std::f64::consts::FRAC_1_SQRT_2;

    fn digital(f: Filter, sr: f64, hz: f64) -> f64 {
        f.design(sr).iter().map(|b| b.magnitude(TAU * hz / sr)).product()
    }

    #[test]
    fn matched_magnitude() {
        for sr in [44100., 48000.] {
            for shape in Shape::ALL {
                for slope in SLOPES {
                    let f = Filter {
                        shape,
                        slope,
                        hz: 1200.,
                        gain: 6.,
                        q: 1.,
                    };
                    let h = f.prototype();
                    for hz in [90., 650., 1350., 4000., 0.495 * sr] {
                        let db = |x: f64| 20. * x.max(1e-6).log10();
                        let diff = (db(digital(f, sr, hz)) - db(h.magnitude(hz))).abs();
                        assert!(diff < 1.0, "{f:?} at {hz} Hz, {sr}: {diff} dB");
                    }
                }
            }
        }
    }

    #[test]
    fn equal_radius_sections_keep_prototype_order() {
        let f = Filter {
            shape: Shape::HighShelf,
            slope: 96.,
            hz: 10000.,
            gain: 12.,
            q: 1.,
        };
        let h = f.prototype();
        for roots in [&h.poles, &h.zeros] {
            for (group, pair) in groups(roots).iter().zip(roots.chunks_exact(2)) {
                assert_eq!(group[0].re, pair[0].re);
            }
        }
        let resonant = Filter {
            q: 16.,
            slope: 48.,
            ..f
        };
        for hz in [8700., 9500., 10000., 10500.] {
            assert!((20. * (digital(resonant, 44100., hz) / resonant.prototype().magnitude(hz)).log10()).abs() < 1.);
        }
    }

    #[test]
    fn gliding_steep_bell_keeps_its_section_count() {
        // A change of count resets the cascade state mid-glide (runtime.rs).
        for slope in [24., 48., 96.] {
            let count = |hz, gain| {
                Filter {
                    shape: Shape::Bell,
                    slope,
                    hz,
                    gain,
                    q: 1.,
                }
                .design(48000.)
                .len()
            };
            let first = count(1000., -12.);
            for hz in [1000., 8000., 16000., 23000.] {
                for gain in [-12., -0.0001, 0., 0.0001, 6., 18.] {
                    assert_eq!(count(hz, gain), first, "{slope} dB/oct, {hz} Hz, {gain} dB");
                }
            }
        }
    }

    #[test]
    fn steep_gain_shapes_follow_the_analog_curve() {
        for sr in [44100., 48000.] {
            for shape in Shape::ALL.into_iter().filter(|s| s.has_gain()) {
                for slope in [24., 36., 48., 60., 72., 84., 96.] {
                    for hz in [1000., 4000., 8000., 10000.] {
                        for gain in [-12., 6., 12.] {
                            let f = Filter {
                                shape,
                                slope,
                                hz,
                                gain,
                                q: 1.,
                            };
                            let h = f.prototype();
                            let sections = f.design(sr);
                            for i in 1..=200 {
                                let probe = i as f64 * 100.;
                                let actual = sections.iter().map(|b| b.magnitude(TAU * probe / sr)).product::<f64>();
                                let error = 20. * (actual / h.magnitude(probe)).log10();
                                assert!(error.abs() < 1., "{f:?} at {probe} Hz, {sr}: {error} dB");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn ultrasonic_bands_never_fold_into_the_passband() {
        let error = |f: Filter, sr: f64, at: f64| 20. * (digital(f, sr, at) / f.prototype().magnitude(at)).log10();
        let filter = |shape, hz, gain, q, slope| Filter {
            shape,
            hz,
            gain,
            q,
            slope,
        };
        let bell = filter(Shape::Bell, 30000., 18., 40., 12.);
        let brick = filter(Shape::HighCut, 25000., 0., 1., f64::INFINITY);
        let cut = filter(Shape::HighCut, 30000., 0., 40., 12.);
        let shelf = filter(Shape::HighShelf, 19000., 12., 16., 12.);
        // Folded, these were -26.7, +11, +11, +16.4, -26 and +5.6 dB off. The
        // cuts keep a cramped edge near Nyquist, but nothing folds back.
        for (f, sr, at, tolerance) in [
            (bell, 44100., 14050., 0.5),
            (brick, 44100., 18900., 3.2),
            (brick, 48000., 18900., 3.2),
            (cut, 44100., 14300., 2.5),
            (shelf, 44100., 11400., 0.5),
            (bell, 48000., 18000., 0.5),
        ] {
            let e = error(f, sr, at);
            assert!(e.abs() < tolerance, "{f:?} at {sr}: {e} dB at {at} Hz");
        }
        // A folded resonance shows up well inside the band. Below 65% of
        // Nyquist, no band may boost beyond its analog curve (or unity) by 3 dB.
        let mut worst = 0f64;
        for sr in [44100., 48000.] {
            for shape in Shape::ALL {
                for hz in [0.45 * sr, 0.5 * sr, 25000., 30000.] {
                    for slope in [12., 48., 96., f64::INFINITY] {
                        for q in [1., 16., 40.] {
                            for gain in [-12., 18.] {
                                let f = filter(shape, hz, gain, q, slope);
                                assert!(
                                    f.design(sr)
                                        .iter()
                                        .all(|b| b.a.iter().chain(&b.b).all(|v| v.is_finite()))
                                );
                                for at in (1..).map(|i| i as f64 * 100.).take_while(|&at| at < 0.65 * sr / 2.) {
                                    let boost = digital(f, sr, at) / f.prototype().magnitude(at).max(1.);
                                    let db = 20. * boost.log10();
                                    worst = worst.max(db);
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(worst < 3., "{worst} dB");
    }

    #[test]
    fn treble_bell_matches_closed_form_at_nyquist() {
        for sr in [44100., 48000.] {
            let f = Filter {
                hz: 18000.,
                gain: 9.,
                q: 1.5,
                ..Filter::default()
            };
            let a = amp(f.gain);
            let x = 0.5 * sr / f.hz;
            let u = (1. - x * x).powi(2);
            let v = 2. * (x / f.q).powi(2);
            let expected = ((u + v * a) / (u + v / a)).sqrt();
            assert!((digital(f, sr, sr * 0.5) - expected).abs() < 1e-10);
        }
    }

    #[test]
    fn passband_and_stopband() {
        for shape in [Shape::LowCut, Shape::HighCut] {
            let f = Filter {
                shape,
                slope: f64::INFINITY,
                ..Filter::default()
            };
            let (pass, stop) = if shape == Shape::HighCut {
                (500., 2000.)
            } else {
                (2000., 500.)
            };
            assert!(digital(f, 48000., pass) > 0.97);
            assert!(digital(f, 48000., stop) < 0.00005);
        }
        let bell = Filter {
            gain: 12.,
            ..Filter::default()
        };
        assert!((bell.prototype().magnitude(1000.) - amp(12.)).abs() < 1e-10);
        let notch = Filter {
            shape: Shape::Notch,
            ..bell
        };
        assert!(digital(notch, 44100., 1000.) < 1e-10);
    }

    #[test]
    fn gain_scale() {
        for shape in Shape::ALL {
            let mut b = Band::default();
            b.f.shape = shape;
            b.f.gain = 4.;
            let expected = match shape {
                Shape::Bell | Shape::LowShelf | Shape::HighShelf | Shape::TiltShelf | Shape::FlatTilt => 6.,
                _ => 4.,
            };
            assert_eq!(b.scaled(150.).gain, expected);
        }
    }

    /// The shelf resonance is qs = 2^(5·qn − 2.5), 5.657 at Q = 40 (eq-filters.md §2.1): a 12 dB/oct
    /// low shelf is then A²(s² + 2dA·s + A²)/(A²s² + 2dA·s + 1) with d = sin(π/4)/qs, A⁴ = gain.
    #[test]
    fn shelf_resonance_at_full_q() {
        let f = Filter {
            shape: Shape::LowShelf,
            gain: 12.,
            hz: 1000.,
            q: 40.,
            slope: 12.,
            ..Filter::default()
        };
        let h = f.prototype();
        let qs = 2f64.powf(2.5);
        let (a, d) = (amp(3.), FRAC_1_SQRT_2 / qs);
        for w in [0.25, 0.5, 0.8, 0.9, 1., 1.1, 1.25, 2., 4.] {
            let s = C::new(0., w);
            let expected = a * a * (s * s + 2. * d * a * s + a * a) / (a * a * s * s + 2. * d * a * s + 1.);
            let got = h.magnitude(w * 1000.);
            assert!(
                (got / expected.norm() - 1.).abs() < 1e-9,
                "{w}: {got} {}",
                expected.norm()
            );
        }
    }

    /// A Tilt Shelf sits at −G below its frequency, 0 dB at it and +G above it (eq-filters.md §2.3).
    #[test]
    fn tilt_shelf_spans_plus_and_minus_gain() {
        for gain in [-9., 6., 15.] {
            let h = Filter {
                shape: Shape::TiltShelf,
                gain,
                hz: 1000.,
                ..Filter::default()
            }
            .prototype();
            let db = |hz| 20. * h.magnitude(hz).log10();
            assert!((db(0.1) + gain).abs() < 1e-3, "{gain}: {}", db(0.1));
            assert!(db(1000.).abs() < 1e-9);
            assert!((db(1e7) - gain).abs() < 1e-3, "{gain}: {}", db(1e7));
        }
    }

    /// Flat Tilt rises 2G/9.9658 dB per octave, so its total over 20 Hz–20 kHz is 2G
    /// (eq-filters.md §2.3).
    #[test]
    fn flat_tilt_slope() {
        for gain in [-12., 30.] {
            let hz = (20f64 * 20000.).sqrt();
            let h = Filter {
                shape: Shape::FlatTilt,
                gain,
                hz,
                ..Filter::default()
            }
            .prototype();
            let db = |hz| 20. * h.magnitude(hz).log10();
            assert!(db(hz).abs() < 1e-9);
            let slope = 2. * gain / 1000f64.log2();
            for octaves in -3..=3 {
                let at = db(hz * 2f64.powi(octaves));
                assert!((at - slope * octaves as f64).abs() < 0.01, "{gain} {octaves}: {at}");
            }
        }
    }
}
