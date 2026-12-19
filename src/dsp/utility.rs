//! Utility: gain, width, balance, mono, phase, mute. Spec: `fx-dynamics-rack` section 2.4.
use crate::dsp::gain::{db_to_lin, pan_gains};

/// Per-sample coefficient of the one-pole filter that smooths the gain and balance factors.
pub const SMOOTH: f32 = 0.002;

/// Parameter values for one block, already decoded (toggles are `value >= 0.5`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub gain_db: f32,
    /// Percent, 0..=200.
    pub width: f32,
    /// -1 (left) ..= 1 (right).
    pub balance: f32,
    pub mono: bool,
    pub phase_l: bool,
    pub phase_r: bool,
    pub mute: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            gain_db: 0.0,
            width: 100.0,
            balance: 0.0,
            mono: false,
            phase_l: false,
            phase_r: false,
            mute: false,
        }
    }
}

/// Utility state: only the smoothed `(left, right)` gain. It starts at unity and is kept across
/// sample-rate changes (there is no `prepare`).
#[derive(Debug)]
pub struct Utility {
    s: (f32, f32),
    /// Cached `(gain_db, balance, mute)` -> target `(tl, tr)`.
    cached_key: (u32, u32, bool),
    cached_target: (f32, f32),
    cache_valid: bool,
}

impl Default for Utility {
    fn default() -> Utility {
        Utility::new()
    }
}

impl Utility {
    pub fn new() -> Utility {
        Utility {
            s: (1.0, 1.0),
            cached_key: (0, 0, false),
            cached_target: (1.0, 1.0),
            cache_valid: false,
        }
    }

    /// Current smoothed `(left, right)` gain.
    pub fn smoothed(&self) -> (f32, f32) {
        self.s
    }

    /// Processes `min(l.len(), r.len())` samples in place. Realtime safe.
    ///
    /// Gain, mute and balance are smoothed per sample; phase, width and mono apply at once.
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32], p: &Settings) {
        let key = (p.gain_db.to_bits(), p.balance.to_bits(), p.mute);
        let (tl, tr) = if self.cache_valid && self.cached_key == key {
            self.cached_target
        } else {
            let g = if p.mute { 0.0 } else { db_to_lin(p.gain_db) };
            // Same equal-power law as the strip pan: unity at centre, a side never above 1.
            let (bl, br) = pan_gains(p.balance);
            let t = (g * bl, g * br);
            self.cached_key = key;
            self.cached_target = t;
            self.cache_valid = true;
            t
        };
        let w = p.width / 100.0;
        // At width 100 % without mono, M + S and M - S are L and R; using them directly keeps a
        // default Utility bit-transparent (the mid/side round trip can be off by one ulp).
        let plain = w == 1.0 && !p.mono;
        let (mut sl, mut sr) = self.s;
        let sign_l = if p.phase_l { -1.0f32 } else { 1.0f32 };
        let sign_r = if p.phase_r { -1.0f32 } else { 1.0f32 };
        let n = l.len().min(r.len());
        let (l, r) = (&mut l[..n], &mut r[..n]);

        // Settled gain fast path: either exact equality or f32 fixed point where another
        // smoothing step rounds to the same float (bit-identical, and fully vectorisable).
        let settled = (sl + (tl - sl) * SMOOTH == sl) && (sr + (tr - sr) * SMOOTH == sr);
        if settled {
            if plain {
                let gl = sl * sign_l;
                let gr = sr * sign_r;
                if gl != 1.0 {
                    for yl in l.iter_mut() {
                        *yl *= gl;
                    }
                }
                if gr != 1.0 {
                    for yr in r.iter_mut() {
                        *yr *= gr;
                    }
                }
            } else if p.mono {
                let hl = 0.5 * sl;
                let hr = 0.5 * sr;
                for (yl, yr) in l.iter_mut().zip(r.iter_mut()) {
                    let sum = *yl * sign_l + *yr * sign_r;
                    *yl = sum * hl;
                    *yr = sum * hr;
                }
            } else {
                let hw = 0.5 * w;
                let c_same = 0.5 + hw;
                let c_cross = 0.5 - hw;
                let a_ll = sign_l * c_same * sl;
                let a_lr = sign_r * c_cross * sl;
                let a_rl = sign_l * c_cross * sr;
                let a_rr = sign_r * c_same * sr;
                for (yl, yr) in l.iter_mut().zip(r.iter_mut()) {
                    let (xl, xr) = (*yl, *yr);
                    *yl = xl * a_ll + xr * a_lr;
                    *yr = xl * a_rl + xr * a_rr;
                }
            }
            return;
        }

        if plain {
            for (yl, yr) in l.iter_mut().zip(r.iter_mut()) {
                sl += (tl - sl) * SMOOTH;
                sr += (tr - sr) * SMOOTH;
                *yl = *yl * sign_l * sl;
                *yr = *yr * sign_r * sr;
            }
        } else if p.mono {
            for (yl, yr) in l.iter_mut().zip(r.iter_mut()) {
                sl += (tl - sl) * SMOOTH;
                sr += (tr - sr) * SMOOTH;
                let m = (*yl * sign_l + *yr * sign_r) * 0.5;
                *yl = m * sl;
                *yr = m * sr;
            }
        } else {
            let hw = 0.5 * w;
            for (yl, yr) in l.iter_mut().zip(r.iter_mut()) {
                sl += (tl - sl) * SMOOTH;
                sr += (tr - sr) * SMOOTH;
                let x_l = *yl * sign_l;
                let x_r = *yr * sign_r;
                let m = (x_l + x_r) * 0.5;
                let s = (x_l - x_r) * hw;
                *yl = (m + s) * sl;
                *yr = (m - s) * sr;
            }
        }
        self.s = (sl, sr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(len: usize, seed: u32) -> Vec<f32> {
        let mut x = seed;
        (0..len)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 8) as f32 / (1u32 << 23) as f32 - 1.0
            })
            .collect()
    }

    /// Runs `p` long enough for the smoothing to settle, then returns the output of a fresh
    /// input block.
    fn settled(p: &Settings, l: &[f32], r: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let mut u = Utility::new();
        let (mut zl, mut zr) = (vec![0.0; 48000], vec![0.0; 48000]);
        u.process(&mut zl, &mut zr, p);
        let (mut ol, mut or) = (l.to_vec(), r.to_vec());
        u.process(&mut ol, &mut or, p);
        (ol, or)
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() <= 1e-5 * (1.0 + b.abs())
    }

    #[test]
    fn defaults_are_bit_transparent() {
        // A new Utility starts at unity and the target is unity, so the smoothed gain never moves
        // and the output is the input from the first sample on.
        let (l, r) = (noise(4096, 1), noise(4096, 2));
        let mut u = Utility::new();
        let (mut ol, mut or) = (l.clone(), r.clone());
        u.process(&mut ol, &mut or, &Settings::default());
        assert_eq!((ol, or), (l, r));
        assert_eq!(u.smoothed(), (1.0, 1.0));
    }

    #[test]
    fn smoothing_settles_after_a_change() {
        // After a gain move and back, the one-pole filter approaches 1 but stalls just below it
        // in f32 (an increment under half an ulp rounds away): within 2e-5, i.e. -0.0002 dB.
        let mut u = Utility::new();
        let (mut l, mut r) = (vec![0.0; 10_000], vec![0.0; 10_000]);
        u.process(
            &mut l,
            &mut r,
            &Settings {
                gain_db: 6.0,
                ..Settings::default()
            },
        );
        let g = db_to_lin(6.0);
        assert!(close(u.smoothed().0, g) && close(u.smoothed().1, g));
        // One sample moves by 0.2 % of the distance.
        let mut u = Utility::new();
        let (mut l, mut r) = ([1.0f32], [1.0f32]);
        u.process(
            &mut l,
            &mut r,
            &Settings {
                mute: true,
                ..Settings::default()
            },
        );
        assert_eq!(l[0], 1.0 - SMOOTH);
        // Time constant about 500 samples: 1/e of the way left after 500.
        let mut u = Utility::new();
        let (mut l, mut r) = (vec![0.0; 500], vec![0.0; 500]);
        u.process(
            &mut l,
            &mut r,
            &Settings {
                mute: true,
                ..Settings::default()
            },
        );
        assert!((u.smoothed().0 - (-1.0f32).exp()).abs() < 1e-3);
        let (mut l, mut r) = (vec![0.0; 48000], vec![0.0; 48000]);
        let mut u = Utility::new();
        u.process(
            &mut l,
            &mut r,
            &Settings {
                gain_db: -12.0,
                ..Settings::default()
            },
        );
        u.process(&mut l, &mut r, &Settings::default());
        let (sl, sr) = u.smoothed();
        assert!(sl < 1.0 && sl > 1.0 - 2e-5 && sl == sr);
    }

    #[test]
    fn gain_and_mute() {
        let (l, r) = (noise(256, 3), noise(256, 4));
        let (ol, or) = settled(
            &Settings {
                gain_db: -6.0,
                ..Settings::default()
            },
            &l,
            &r,
        );
        let g = db_to_lin(-6.0);
        assert!(ol.iter().zip(&l).all(|(o, i)| close(*o, i * g)));
        assert!(or.iter().zip(&r).all(|(o, i)| close(*o, i * g)));
        let (ol, or) = settled(
            &Settings {
                mute: true,
                gain_db: 10.0,
                ..Settings::default()
            },
            &l,
            &r,
        );
        assert!(ol.iter().chain(&or).all(|v| v.abs() < 1e-30));
    }

    #[test]
    fn mono_and_width() {
        let (l, r) = (noise(256, 5), noise(256, 6));
        let mono = |p: Settings| {
            let (ol, or) = settled(&p, &l, &r);
            for i in 0..l.len() {
                let m = (l[i] + r[i]) * 0.5;
                assert!(close(ol[i], m) && close(or[i], m), "{p:?} {i}");
            }
        };
        mono(Settings {
            mono: true,
            ..Settings::default()
        });
        mono(Settings {
            width: 0.0,
            ..Settings::default()
        });
        let (ol, or) = settled(
            &Settings {
                width: 200.0,
                ..Settings::default()
            },
            &l,
            &r,
        );
        for i in 0..l.len() {
            let (m, s) = ((l[i] + r[i]) * 0.5, (l[i] - r[i]) * 0.5);
            assert!(close(ol[i], m + 2.0 * s) && close(or[i], m - 2.0 * s));
        }
        // Width changes are not smoothed.
        let mut u = Utility::new();
        let (mut ol, mut or) = ([1.0f32], [0.0f32]);
        u.process(
            &mut ol,
            &mut or,
            &Settings {
                width: 0.0,
                ..Settings::default()
            },
        );
        assert_eq!((ol[0], or[0]), (0.5, 0.5));
    }

    #[test]
    fn phase_invert_is_immediate() {
        let (l, r) = (noise(64, 7), noise(64, 8));
        let mut u = Utility::new();
        let (mut ol, mut or) = (l.clone(), r.clone());
        u.process(
            &mut ol,
            &mut or,
            &Settings {
                phase_l: true,
                ..Settings::default()
            },
        );
        assert!(ol.iter().zip(&l).all(|(o, i)| *o == -i));
        assert_eq!(or, r);
        let (mut ol, mut or) = (l.clone(), r.clone());
        u.process(
            &mut ol,
            &mut or,
            &Settings {
                phase_r: true,
                ..Settings::default()
            },
        );
        assert_eq!(ol, l);
        assert!(or.iter().zip(&r).all(|(o, i)| *o == -i));
    }

    #[test]
    fn gain_change_has_no_step() {
        // A jump from 0 dB to -12 dB on a DC input: each sample moves by 0.2 % of the remaining
        // distance, so no sample differs from the previous one by more than 0.002 * 0.75.
        let mut u = Utility::new();
        let (mut l, mut r) = (vec![1.0f32; 64], vec![1.0f32; 64]);
        u.process(&mut l, &mut r, &Settings::default());
        let (mut l2, mut r2) = (vec![1.0f32; 4096], vec![1.0f32; 4096]);
        u.process(
            &mut l2,
            &mut r2,
            &Settings {
                gain_db: -12.0,
                ..Settings::default()
            },
        );
        let target = db_to_lin(-12.0);
        let mut prev = l[63];
        for &v in &l2 {
            assert!(prev - v >= 0.0 && prev - v <= SMOOTH * (1.0 - target) + 1e-7);
            prev = v;
        }
        assert_eq!(l2, r2);
        // Same for a balance move and for mute.
        let mut u = Utility::new();
        let (mut l, mut r) = (vec![1.0f32; 1000], vec![1.0f32; 1000]);
        u.process(
            &mut l,
            &mut r,
            &Settings {
                balance: 1.0,
                mute: false,
                ..Settings::default()
            },
        );
        assert!(l.windows(2).all(|w| (w[0] - w[1]).abs() <= SMOOTH));
        assert!(r.iter().all(|&v| v == 1.0));
    }

    #[test]
    fn exact_first_samples() {
        // Smoothed gain is applied from the first sample: s1 = 1 + (t - 1) * 0.002.
        let mut u = Utility::new();
        let (mut l, mut r) = ([0.5f32, 0.5], [0.25f32, 0.25]);
        let p = Settings {
            gain_db: -6.0,
            ..Settings::default()
        };
        u.process(&mut l, &mut r, &p);
        let t = db_to_lin(-6.0);
        let s1 = 1.0 + (t - 1.0) * SMOOTH;
        let s2 = s1 + (t - s1) * SMOOTH;
        assert_eq!(l, [0.5 * s1, 0.5 * s2]);
        assert_eq!(r, [0.25 * s1, 0.25 * s2]);
        // Phase L + mono at unity gain: (-L + R) / 2 on both sides, exactly.
        let mut u = Utility::new();
        let (mut l, mut r) = ([0.5f32], [0.25f32]);
        u.process(
            &mut l,
            &mut r,
            &Settings {
                phase_l: true,
                mono: true,
                ..Settings::default()
            },
        );
        assert_eq!((l[0], r[0]), (-0.125, -0.125));
        // Width 50 %: M = 0.375, S = 0.0625.
        let mut u = Utility::new();
        let (mut l, mut r) = ([0.5f32], [0.25f32]);
        u.process(
            &mut l,
            &mut r,
            &Settings {
                width: 50.0,
                ..Settings::default()
            },
        );
        assert_eq!((l[0], r[0]), (0.4375, 0.3125));
    }

    #[test]
    fn block_size_does_not_matter() {
        let (l, r) = (noise(2048, 9), noise(2048, 10));
        let p = Settings {
            gain_db: 7.0,
            width: 130.0,
            balance: 0.3,
            ..Settings::default()
        };
        let run = |block: usize| {
            let mut u = Utility::new();
            let (mut ol, mut or) = (l.clone(), r.clone());
            for (cl, cr) in ol.chunks_mut(block).zip(or.chunks_mut(block)) {
                u.process(cl, cr, &p);
            }
            (ol, or)
        };
        let whole = run(2048);
        assert_eq!(run(1), whole);
        assert_eq!(run(4096), whole);
        assert_eq!(run(100), whole);
    }

    #[test]
    fn balance_law() {
        let (l, r) = (vec![1.0f32; 16], vec![1.0f32; 16]);
        let at = |b: f32| {
            let (ol, or) = settled(
                &Settings {
                    balance: b,
                    ..Settings::default()
                },
                &l,
                &r,
            );
            (ol[15], or[15])
        };
        let (cl, cr) = at(0.0);
        assert!(close(cl, 1.0) && close(cr, 1.0));
        let (ll, lr) = at(-1.0);
        assert!(close(ll, 1.0) && lr.abs() < 1e-5);
        let (rl, rr) = at(1.0);
        assert!(rl.abs() < 1e-5 && close(rr, 1.0));
        // Half left: right side gets sqrt(2) * sin(pi/8), the left one is clipped to 1.
        let (hl, hr) = at(-0.5);
        assert!(close(hl, 1.0) && close(hr, 2f32.sqrt() * (std::f32::consts::PI / 8.0).sin()));
    }
}
