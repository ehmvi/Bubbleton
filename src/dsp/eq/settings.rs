use serde::{Deserialize, Deserializer, Serialize};

/// Maximum number of bands in one instance.
pub const MAX_BANDS: usize = 100;
/// Selectable slopes in dB/octave. Imported presets may interpolate these values.
pub const SLOPES: [f64; 13] = [6., 12., 18., 24., 30., 36., 42., 48., 60., 72., 84., 96., f64::INFINITY];

/// Filter family. A future shape falls back to a Bell without losing other bands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shape {
    LowShelf = 1,
    LowCut,
    HighShelf,
    HighCut,
    Notch,
    BandPass,
    TiltShelf,
    FlatTilt,
    AllPass,
    #[default]
    #[serde(other)]
    Bell = 0,
}

impl Shape {
    /// Menu and preset index order.
    pub const ALL: [Self; 10] = [
        Self::Bell,
        Self::LowShelf,
        Self::LowCut,
        Self::HighShelf,
        Self::HighCut,
        Self::Notch,
        Self::BandPass,
        Self::TiltShelf,
        Self::FlatTilt,
        Self::AllPass,
    ];

    /// Shapes that respond to Gain Scale and dynamics.
    pub fn has_gain(self) -> bool {
        matches!(
            self,
            Self::Bell | Self::LowShelf | Self::HighShelf | Self::TiltShelf | Self::FlatTilt
        )
    }
}

/// Channel selection in signal order. A future placement falls back to Stereo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Place {
    Left = 1,
    Right,
    Mid,
    Side,
    #[default]
    #[serde(other)]
    Stereo = 0,
}

impl Place {
    pub(super) fn weight(self) -> f64 {
        if self == Self::Stereo { 1. } else { 0.5 }
    }
}

/// Natural Phase shares the Zero Latency signal path. A future mode falls back to Zero Latency.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    NaturalPhase = 1,
    LinearPhase,
    #[default]
    #[serde(other)]
    ZeroLatency = 0,
}

/// Analog filter parameters. Frequency in Hz, gain in dB and slope in dB/octave.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    pub shape: Shape,
    pub hz: f64,
    pub gain: f64,
    pub q: f64,
    #[serde(deserialize_with = "slope")]
    pub slope: f64,
}

fn slope<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(Option::<f64>::deserialize(d)?.unwrap_or(f64::INFINITY))
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            shape: Shape::Bell,
            hz: 1000.,
            gain: 0.,
            q: 1.,
            slope: 12.,
        }
    }
}

/// One saved band. Attack, release and density store knob positions in percent.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Band {
    pub on: bool,
    pub f: Filter,
    pub place: Place,
    pub dynamic: bool,
    pub range: f64,
    pub threshold: f64,
    pub auto: bool,
    pub attack: f64,
    pub release: f64,
    pub sc_free: bool,
    pub sc_lo: f64,
    pub sc_hi: f64,
    pub external: bool,
    pub spectral: bool,
    pub density: f64,
    pub solo: bool,
}

impl Default for Band {
    fn default() -> Self {
        Self {
            on: true,
            f: Filter::default(),
            place: Place::Stereo,
            dynamic: false,
            range: 0.,
            threshold: -30.,
            auto: true,
            attack: 50.,
            release: 50.,
            sc_free: false,
            sc_lo: 20.,
            sc_hi: 20000.,
            external: false,
            spectral: false,
            density: 50.,
            solo: false,
        }
    }
}

impl Band {
    /// Whether a detector can change the gain of this band.
    pub fn is_dynamic(&self) -> bool {
        self.on && self.dynamic && self.f.shape.has_gain() && self.range != 0.
    }

    /// Static filter with Gain Scale applied.
    pub fn scaled(&self, scale: f64) -> Filter {
        let mut f = self.f;
        if f.shape.has_gain() {
            f.gain *= scale / 100.;
        }
        f
    }

    fn clamp_values(&mut self) {
        let f = &mut self.f;
        f.hz = bounded(f.hz, 10., 30000., 1000.);
        f.gain = bounded(f.gain, -30., 30., 0.);
        f.q = bounded(f.q, 0.025, 40., 1.);
        if f.slope != f64::INFINITY {
            f.slope = bounded(f.slope, 0., 96., 12.);
        }
        self.range = bounded(self.range, -30., 30., 0.);
        self.threshold = bounded(self.threshold, -90., 0., -30.);
        self.sc_lo = bounded(self.sc_lo, 10., 30000., 20.);
        self.sc_hi = bounded(self.sc_hi, 10., 30000., 20000.);
        for v in [&mut self.attack, &mut self.release, &mut self.density] {
            *v = bounded(*v, 0., 100., 50.);
        }
    }
}

fn bounded(x: f64, lo: f64, hi: f64, default: f64) -> f64 {
    if x.is_finite() { x.clamp(lo, hi) } else { default }
}

/// The device's complete JSON document. Resolution indexes Low through Maximum.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(deserialize_with = "bands")]
    pub bands: Vec<Band>,
    pub mode: Mode,
    #[serde(deserialize_with = "resolution")]
    pub resolution: usize,
    #[serde(deserialize_with = "scale")]
    pub scale: f64,
    #[serde(deserialize_with = "output")]
    pub output: f64,
    #[serde(deserialize_with = "pan")]
    pub pan: f64,
    pub auto_gain: bool,
    pub invert: bool,
    pub bypass: bool,
    pub spectral_hq: bool,
}

fn bands<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Band>, D::Error> {
    struct Bands;
    impl<'de> serde::de::Visitor<'de> for Bands {
        type Value = Vec<Band>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a list of EQ bands")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut bands = Vec::new();
            while bands.len() < MAX_BANDS {
                let Some(mut band) = seq.next_element::<Band>()? else {
                    return Ok(bands);
                };
                band.clamp_values();
                bands.push(band);
            }
            // Ignore oversized documents without allocating any additional records.
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(bands)
        }
    }
    d.deserialize_seq(Bands)
}
fn resolution<'de, D: Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    Ok(f64::deserialize(d)?.round().clamp(0., 4.) as usize)
}
fn scale<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(f64::deserialize(d)?.clamp(0., 200.))
}
fn output<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(f64::deserialize(d)?.clamp(-36., 36.))
}
fn pan<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(f64::deserialize(d)?.clamp(-1., 1.))
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            bands: Vec::new(),
            mode: Mode::ZeroLatency,
            resolution: 1,
            scale: 100.,
            output: 0.,
            pan: 0.,
            auto_gain: false,
            invert: false,
            bypass: false,
            spectral_hq: false,
        }
    }
}

impl Settings {
    /// Apply the same limits to UI edits as to saved state.
    pub fn sanitize(&mut self) {
        self.bands.truncate(MAX_BANDS);
        self.bands.iter_mut().for_each(Band::clamp_values);
        self.resolution = self.resolution.min(4);
        self.scale = bounded(self.scale, 0., 200., 100.);
        self.output = bounded(self.output, -36., 36., 0.);
        self.pan = bounded(self.pan, -1., 1., 0.);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_nested_document() {
        let bytes=br#"{"bands":[{"on":true,"f":{"shape":"Bell","hz":4960.0,"gain":1.83,"q":1.0,"slope":12.0},"place":"Stereo","dynamic":false,"range":0.0,"threshold":-30.0,"auto":true,"attack":50.0,"release":50.0,"sc_free":false,"sc_lo":20.0,"sc_hi":20000.0,"external":false,"spectral":false,"density":50.0,"solo":false}],"mode":"ZeroLatency","resolution":0,"scale":100.0,"output":0.0,"pan":0.0,"auto_gain":false,"invert":false,"bypass":false,"spectral_hq":false}"#;
        let s: Settings = serde_json::from_slice(bytes).unwrap();
        assert_eq!(s.bands[0].f.hz, 4960.);
        assert_eq!(s.bands[0].f.gain, 1.83);
        assert_eq!(serde_json::to_vec(&s).unwrap(), bytes);
    }

    #[test]
    fn tolerant_and_bounded() {
        let s:Settings=serde_json::from_str(r#"{"bands":[{},{"f":{"shape":"FutureShape","hz":0.1,"slope":null,"q":200.0},"range":-80.0},{"f":{"shape":"LowCut"}}],"resolution":-2,"scale":900,"output":99,"pan":-9}"#).unwrap();
        assert_eq!(s.bands[0], Band::default());
        assert_eq!(
            s.bands[1].f,
            Filter {
                hz: 10.,
                q: 40.,
                slope: f64::INFINITY,
                ..Filter::default()
            }
        );
        assert_eq!(s.bands[1].range, -30.);
        assert_eq!(s.bands[2].f.shape, Shape::LowCut);
        assert_eq!(s.bands[2].f.slope, 12.);
        assert_eq!((s.resolution, s.scale, s.output, s.pan), (0, 200., 36., -1.));
        assert_eq!(s, serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap());
        let oversized = serde_json::json!({"bands":vec![Band::default();101]});
        assert_eq!(serde_json::from_value::<Settings>(oversized).unwrap().bands.len(), 100);
    }

    #[test]
    fn future_place_and_mode_keep_the_other_bands() {
        let s: Settings = serde_json::from_str(
            r#"{"bands":[{"place":"Surround","range":-6.0},{"place":"Side"}],"mode":"FutureMode"}"#,
        )
        .unwrap();
        assert_eq!(s.mode, Mode::ZeroLatency);
        assert_eq!((s.bands[0].place, s.bands[0].range), (Place::Stereo, -6.));
        assert_eq!(s.bands[1].place, Place::Side);
    }
}
