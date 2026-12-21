use super::{Band, Settings, filter::Prototype};

/// A cached analog curve for drawing many points without redesigning the filter.
pub struct Response(Option<Prototype>);

impl Response {
    /// Per-band response, including the live offset for plain dynamic bands.
    pub fn band(b: &Band, scale: f64, live_db: f64) -> Self {
        Self::with_offset(b, scale, if b.is_dynamic() && !b.spectral { live_db } else { 0. })
    }

    /// The other edge of the dynamic range, including for spectral bands.
    pub fn extreme(b: &Band, scale: f64) -> Self {
        Self::with_offset(b, scale, if b.is_dynamic() { b.range } else { 0. })
    }

    fn with_offset(b: &Band, scale: f64, db: f64) -> Self {
        Self(b.on.then(|| {
            let mut f = b.scaled(scale);
            f.gain += db;
            f.prototype()
        }))
    }

    fn raw(&self, hz: f64) -> f64 {
        self.0.as_ref().map_or(0., |h| 20. * h.magnitude(hz).log10())
    }

    /// Graph ordinate, with a −120 dB floor.
    pub fn db(&self, hz: f64) -> f64 {
        self.raw(hz).max(-120.)
    }
}

impl Settings {
    /// Graph or tile curve in dB. Pass an empty live slice for the static curve.
    pub fn summed_response(&self, hz: &[f64], live: &[f32]) -> Vec<f64> {
        let mut sum = vec![self.output; hz.len()];
        for (i, b) in self.bands.iter().enumerate().filter(|(_, b)| b.on) {
            let h = Response::band(b, self.scale, live.get(i).copied().unwrap_or_default() as f64);
            for (x, f) in sum.iter_mut().zip(hz) {
                *x += b.place.weight() * h.db(*f);
            }
        }
        sum
    }

    /// Static compensation before Output. Only the combined response is floored.
    pub fn auto_gain_db(&self) -> f64 {
        if !self.auto_gain {
            return 0.;
        }
        let mut sum = [0.; 64];
        for b in self.bands.iter().filter(|b| b.on) {
            let h = Response::band(b, self.scale, 0.);
            for (i, x) in sum.iter_mut().enumerate() {
                *x += b.place.weight() * h.raw(20. * 1000f64.powf(i as f64 / 63.));
            }
        }
        -sum.iter().map(|x| x.max(-120.)).sum::<f64>() / 64.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::eq::{Filter, Place, Shape};

    #[test]
    fn compensation_is_static_and_weighted() {
        // Log-symmetric sampling about the shelf corner averages half its gain.
        let b = Band {
            place: Place::Left,
            dynamic: true,
            range: -6.,
            f: Filter {
                shape: Shape::LowShelf,
                hz: 20. * 1000f64.sqrt(),
                gain: 8.,
                ..Filter::default()
            },
            ..Band::default()
        };
        let settings = Settings {
            bands: vec![b],
            auto_gain: true,
            scale: 150.,
            output: 3.,
            ..Settings::default()
        };
        assert!((settings.auto_gain_db() + 3.).abs() < 1e-10);
        assert!((settings.summed_response(&[b.f.hz], &[-4.])[0] - 5.).abs() < 1e-10);
        assert!((Response::extreme(&b, 150.).db(b.f.hz) - 3.).abs() < 1e-10);
    }
}
