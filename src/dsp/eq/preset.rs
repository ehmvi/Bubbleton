//! Import the binary and text variants of FabFilter Pro-Q presets.
use super::{Band, Filter, MAX_BANDS, Mode, Place, Settings, Shape};
use std::{collections::HashMap, path::Path};

const LOW: f64 = 19.973288782425794;
const HIGH: f64 = 20031.738309706838;
const SHORT: &str = "This Pro-Q 3 preset is cut short.";

fn mode(v: f64) -> Mode {
    [Mode::ZeroLatency, Mode::NaturalPhase, Mode::LinearPhase][(v.round() as usize).min(2)]
}
fn place(v: f64) -> Place {
    [Place::Left, Place::Right, Place::Stereo, Place::Mid, Place::Side][(v.round() as usize).min(4)]
}
fn shape(v: f64) -> Shape {
    Shape::ALL[(v.round() as usize).min(9)]
}
fn q(v: f64) -> f64 {
    0.025 * 1600f64.powf(v.clamp(0., 1.))
}
fn hz(v: f64) -> f64 {
    v.exp2().clamp(10., 30000.)
}

fn slope(v: f64) -> f64 {
    if v >= 9.5 {
        f64::INFINITY
    } else if v >= 7. {
        48. + 24. * (v.min(9.) - 7.)
    } else if v >= 6. {
        36. + 12. * (v - 6.)
    } else {
        6. * v.max(0.)
    }
}
fn threshold(v: f64) -> f64 {
    if v >= 0.25 {
        60. * v.min(0.99) - 60.
    } else if v >= 0.125 {
        168. * (v - 0.125) - 66.
    } else {
        192. * v - 90.
    }
}
fn output(v: f64) -> f64 {
    if v >= -0.5 {
        36. * v
    } else if v >= -0.75 {
        47.04 * (v + 0.5) - 18.
    } else {
        360. * (v + 0.75) - 29.76
    }
}

fn binary(data: &[u8]) -> Result<Settings, String> {
    let Some(bytes) = data.get(12..12 + 320 * 4) else {
        return Err(SHORT.into());
    };
    let mut values = [0.; 320];
    for (v, raw) in values.iter_mut().zip(bytes.as_chunks::<4>().0) {
        let x = f32::from_le_bytes(*raw);
        if x.is_finite() {
            *v = f64::from(x);
        }
    }
    let mut s = Settings {
        mode: mode(values[312]),
        resolution: (values[313].round() as usize).min(4),
        scale: 100. * values[314],
        output: output(values[315]),
        pan: values[316].clamp(-1., 1.),
        invert: values[318] >= 0.5,
        auto_gain: values[319] >= 0.5,
        ..Settings::default()
    };
    for v in values[..312].as_chunks::<13>().0.iter().filter(|v| v[0] >= 0.5) {
        s.bands.push(Band {
            on: v[1] >= 0.5,
            place: place(v[10]),
            f: Filter {
                hz: hz(v[2]),
                gain: v[3],
                q: q(v[7]),
                shape: shape(v[8]),
                slope: slope(v[9].round().clamp(0., 9.) + 1.),
            },
            range: v[4],
            dynamic: v[5] >= 0.5 && v[4] != 0.,
            threshold: threshold(v[6]),
            auto: v[6] >= 0.999,
            sc_lo: LOW,
            sc_hi: HIGH,
            ..Band::default()
        });
    }
    Ok(s)
}

fn text(src: &str) -> Settings {
    let params: HashMap<_, _> = src
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let v = value.trim().parse::<f64>().ok()?;
            v.is_finite().then_some((key.trim(), v))
        })
        .collect();
    let get = |key: &str, default| params.get(key).copied().unwrap_or(default);
    let mut s = Settings {
        mode: mode(get("Processing Mode", 0.)),
        resolution: (get("Processing Resolution", 1.).round() as usize).min(4),
        scale: 100. * get("Gain Scale", 1.),
        output: output(get("Output Level", 0.)),
        pan: get("Output Pan", 0.).clamp(-1., 1.),
        auto_gain: get("Auto Gain", 0.) >= 0.5,
        invert: get("Output Invert Phase", 0.) >= 0.5,
        ..Settings::default()
    };
    for i in 1..=MAX_BANDS {
        let field = |name: &str| params.get(format!("Band {i} {name}").as_str()).copied();
        let value = |name: &str, default| field(name).unwrap_or(default);
        let flag = |name: &str| value(name, 0.) >= 0.5;
        if !flag("Used") {
            continue;
        }
        let Some(freq) = field("Frequency") else { continue };
        let on = value("Enabled", 1.) >= 0.5;
        let range = value("Dynamic Range", 0.);
        let t = value("Threshold", 1.);
        s.bands.push(Band {
            on,
            place: place(value("Stereo Placement", 2.)),
            f: Filter {
                hz: hz(freq),
                gain: value("Gain", 0.),
                q: q(value("Q", 0.5)),
                shape: shape(value("Shape", 0.)),
                slope: slope(value("Slope", 2.)),
            },
            dynamic: on && range != 0. && flag("Dynamics Enabled"),
            range,
            threshold: threshold(t),
            auto: t >= 0.999,
            attack: value("Attack", 50.),
            release: value("Release", 50.),
            external: flag("External Side Chain"),
            sc_free: flag("Side Chain Filtering"),
            sc_lo: field("Side Chain Low Frequency").map_or(LOW, hz),
            sc_hi: field("Side Chain High Frequency").map_or(HIGH, hz),
            spectral: flag("Spectral Enabled"),
            density: value("Spectral Density", 50.),
            solo: false,
        });
    }
    s
}

/// Decode an FFP document. An unknown signature leaves both settings and status unchanged.
pub fn parse_pro_q(bytes: &[u8]) -> Result<Option<Settings>, String> {
    if bytes.starts_with(b"FQ3p") {
        return binary(bytes).map(Some);
    }
    let src = String::from_utf8_lossy(bytes);
    Ok(src.contains("Signature=FQ4p").then(|| text(&src)))
}

/// Read a preset on the control thread, returning the replacement and its status text.
pub fn load_pro_q(path: &Path) -> Result<Option<(Settings, String)>, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    Ok(parse_pro_q(&bytes)?.map(|s| (s, format!("Loaded {stem}"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pro_q_3() {
        let mut bytes = b"FQ3p".to_vec();
        bytes.resize(12, 0);
        let mut v = [0f32; 320];
        v[13..26].copy_from_slice(&[1., 0., 10., 2., -6., 1., 0.125, 0.5, 2., 9., 3., 0., 0.]);
        v[312..].copy_from_slice(&[2., 3., 1.5, -0.75, 2., 0., 1., 1.]);
        bytes.extend(v.iter().flat_map(|x| x.to_le_bytes()));
        let s = parse_pro_q(&bytes).unwrap().unwrap();
        assert_eq!(s.bands.len(), 1);
        let b = s.bands[0];
        assert!(!b.on && b.dynamic && !b.auto);
        assert_eq!(
            (b.threshold, b.range, b.f.hz, b.f.gain, b.f.q),
            (-66., -6., 1024., 2., 1.)
        );
        assert_eq!(
            (b.place, b.f.shape, b.f.slope),
            (Place::Mid, Shape::LowCut, f64::INFINITY)
        );
        assert_eq!(
            (b.sc_lo, b.sc_hi, b.attack, b.release, b.density),
            (LOW, HIGH, 50., 50., 50.)
        );
        assert_eq!((s.mode, s.resolution, s.scale, s.pan), (Mode::LinearPhase, 3, 150., 1.));
        assert!((s.output + 29.76).abs() < 1e-10);
        assert!(s.invert && s.auto_gain && !s.spectral_hq && !s.bypass);
        bytes.pop();
        assert_eq!(parse_pro_q(&bytes), Err(SHORT.into()));
    }

    #[test]
    fn pro_q_4() {
        let file = b"Signature=FQ4p\r\nBand 1 Used=1\r\nBand 2 Used=1\nBand 2 Frequency= 9\r\nBand 2 Slope=7.25
Band 2 Shape=3
Band 2 Stereo Placement=4
Band 2 Dynamic Range=-9
Band 2 Dynamics Enabled=1
Band 2 Threshold=0.25
Band 2 External Side Chain=1
Band 2 Side Chain Filtering=1
Band 2 Side Chain Low Frequency=5
Band 2 Side Chain High Frequency=12
Band 2 Spectral Enabled=1
Band 2 Spectral Density=70
Band 2 Attack=25
Band 2 Release=75
Band 100 Used=1
Band 100 Frequency=20
Band 100 Gain=invalid
Processing Mode=1
Gain Scale=0.5
Output Level=0.25
Output Pan=-0.2
Output Invert Phase=1";
        let s = parse_pro_q(file).unwrap().unwrap();
        assert_eq!(s.bands.len(), 2);
        let b = s.bands[0];
        assert_eq!(
            (b.f.hz, b.f.shape, b.place, b.f.slope),
            (512., Shape::HighShelf, Place::Side, 54.)
        );
        assert!(b.dynamic && b.external && b.sc_free && b.spectral && !b.auto);
        assert_eq!(
            (b.sc_lo, b.sc_hi, b.threshold, b.density, b.attack, b.release),
            (32., 4096., -45., 70., 25., 75.)
        );
        let b = s.bands[1];
        assert!(b.on && b.auto);
        assert_eq!(
            b.f,
            Filter {
                hz: 30000.,
                ..Filter::default()
            }
        );
        assert_eq!(
            (s.mode, s.resolution, s.scale, s.output, s.pan, s.invert),
            (Mode::NaturalPhase, 1, 50., 9., -0.2, true)
        );
        assert_eq!(parse_pro_q(b"Signature=FQ4p"), Ok(Some(Settings::default())));
        assert_eq!(parse_pro_q(b"invalid"), Ok(None));
    }

    #[test]
    fn table_boundaries() {
        assert_eq!(
            [0., 0.5, 6.5, 7.5, 8.5, 9., 9.5].map(slope),
            [0., 3., 42., 60., 84., 96., f64::INFINITY]
        );
        assert_eq!(threshold(0.), -90.);
        assert!((threshold(1.) + 0.6).abs() < 1e-10);
        assert!((output(-1.) + 119.76).abs() < 1e-10);
    }
}
