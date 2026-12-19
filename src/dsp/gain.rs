//! Gain, pan, ramp and fader laws shared by the engine, the rack, the MIDI mappings and the UI.
//! Spec: `engine` (gain, pan, ramp) and `midi` section 2.5 (fader curve).

/// dB to linear factor. Everything at or below -70 dB is silence.
#[inline]
pub fn db_to_lin(db: f32) -> f32 {
    if db <= -70.0 {
        0.0
    } else if db == 0.0 {
        1.0
    } else {
        10f32.powf(db / 20.0)
    }
}

/// Pan gains `(left, right)`. Centre is unity on both sides; a side never exceeds 1.
pub fn pan_gains(pan: f32) -> (f32, f32) {
    if pan == 0.0 {
        return (1.0, 1.0);
    }
    let th = (pan.clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
    let s2 = std::f32::consts::SQRT_2;
    ((s2 * th.cos()).min(1.0), (s2 * th.sin()).min(1.0))
}

/// Multiplies `x` by a gain that moves in a straight line from `cur` towards `target` over the
/// block: sample k gets `cur + k * (target - cur) / len`. If the two are equal the gain is
/// constant, and a constant gain of exactly 1 leaves the samples untouched.
pub fn ramp(x: &mut [f32], cur: f32, target: f32) {
    if cur == target {
        if cur != 1.0 {
            for v in x.iter_mut() {
                *v *= cur;
            }
        }
        return;
    }
    let step = (target - cur) / x.len() as f32;
    for (k, v) in x.iter_mut().enumerate() {
        *v *= cur + k as f32 * step;
    }
}

/// Fader curve break points as `(position, dB)`.
pub const FADER: [(f32, f32); 7] = [
    (0.0, -70.0),
    (0.12, -48.0),
    (0.24, -36.0),
    (0.42, -24.0),
    (0.62, -12.0),
    (0.85, 0.0),
    (1.0, 6.0),
];

/// Position where the fader reads 0 dB. Send knobs stop here.
pub const FADER_UNITY: f32 = 0.85;

/// Fader position (0..=1) to dB. Positions at or below 0 give -70 dB; positions above 1
/// continue along the last segment.
pub fn fader_db(p: f32) -> f32 {
    if p <= 0.0 {
        return -70.0;
    }
    // The first segment whose upper end reaches `p`, else the last one.
    let k = (1..7).find(|&i| p <= FADER[i].0).unwrap_or(6);
    let (p0, d0) = FADER[k - 1];
    let (p1, d1) = FADER[k];
    d0 + (d1 - d0) * (p - p0) / (p1 - p0)
}

/// dB to fader position, the inverse of [`fader_db`], clamped to 0..=1.
pub fn fader_pos(db: f32) -> f32 {
    if db <= -70.0 {
        return 0.0;
    }
    if db >= 6.0 {
        return 1.0;
    }
    for i in 1..7 {
        let (p0, d0) = FADER[i - 1];
        let (p1, d1) = FADER[i];
        if db <= d1 {
            return p0 + (p1 - p0) * (db - d0) / (d1 - d0);
        }
    }
    1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn laws() {
        assert_eq!(db_to_lin(-70.0), 0.0);
        assert!((db_to_lin(0.0) - 1.0).abs() < 1e-6);
        assert!((db_to_lin(6.0) - 1.9952623).abs() < 1e-5);
        assert_eq!(pan_gains(0.0), (1.0, 1.0));
        let (l, r) = pan_gains(1.0);
        assert!(l.abs() < 1e-6 && (r - 1.0).abs() < 1e-6);
        assert!((fader_db(0.85)).abs() < 1e-5);
        assert!((fader_db(1.0) - 6.0).abs() < 1e-5);
        assert!((fader_db(0.06) + 59.0).abs() < 1e-4);
        for db in [-60.0, -48.0, -30.0, -12.0, -3.0, 0.0, 3.0, 6.0] {
            assert!((fader_db(fader_pos(db)) - db).abs() < 1e-3);
        }
    }

    #[test]
    fn ramp_reaches_almost_target() {
        let mut x = [1.0f32; 4];
        ramp(&mut x, 0.0, 1.0);
        assert_eq!(x, [0.0, 0.25, 0.5, 0.75]);
    }
}
