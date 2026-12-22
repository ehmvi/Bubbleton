use super::Editor;
use crate::dsp::eq::{Band, Place, SLOPES, Settings, Shape};
use eframe::egui::Ui;

#[derive(Clone, Copy)]
pub(super) enum Edit {
    Shape(Shape),
    Slope(f64),
    Place(Place),
    Dynamic(bool),
    Spectral(bool),
    On(bool),
    Auto(bool),
    External(bool),
}

impl Edit {
    pub(super) fn apply(self, b: &mut Band) {
        match self {
            Self::Shape(shape) => b.f.shape = shape,
            Self::Slope(slope) => b.f.slope = slope,
            Self::Place(place) => b.place = place,
            Self::Dynamic(on) => {
                b.dynamic = on;
                if on && b.range == 0. {
                    b.range = -6.;
                }
            }
            Self::Spectral(on) => {
                b.spectral = on;
                if on && !b.dynamic {
                    Self::Dynamic(true).apply(b);
                }
            }
            Self::On(on) => b.on = on,
            Self::Auto(on) => b.auto = on,
            Self::External(on) => b.external = on,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum List {
    Shape,
    Slope,
    Placement,
}

fn shape_label(shape: Shape) -> &'static str {
    [
        "Bell",
        "Low Shelf",
        "Low Cut",
        "High Shelf",
        "High Cut",
        "Notch",
        "Band Pass",
        "Tilt Shelf",
        "Flat Tilt",
        "All Pass",
    ][shape as usize]
}

fn slope_label(slope: f64) -> String {
    if slope.is_infinite() {
        "Brickwall".into()
    } else {
        format!("{slope} dB/oct")
    }
}

impl List {
    pub(super) fn label(self, b: Band) -> String {
        match self {
            Self::Shape => shape_label(b.f.shape).into(),
            Self::Slope => slope_label(b.f.slope),
            Self::Placement => format!("{:?}", b.place),
        }
    }

    pub(super) fn choices(self, ui: &mut Ui, b: Band) -> Option<Edit> {
        let mut choice = None;
        let mut item = |selected, label: String, edit| {
            if ui.selectable_label(selected, label).clicked() {
                choice = Some(edit);
                ui.close();
            }
        };
        match self {
            Self::Shape => {
                for v in Shape::ALL {
                    item(v == b.f.shape, shape_label(v).into(), Edit::Shape(v));
                }
            }
            Self::Slope => {
                for v in SLOPES {
                    item(v == b.f.slope, slope_label(v), Edit::Slope(v));
                }
            }
            Self::Placement => {
                for v in [Place::Stereo, Place::Left, Place::Right, Place::Mid, Place::Side] {
                    item(v == b.place, format!("{v:?}"), Edit::Place(v));
                }
            }
        }
        choice
    }
}

impl Editor {
    pub(super) fn menu(&mut self, ui: &mut Ui, s: &mut Settings, i: usize) {
        let targets = self.targets(i);
        let Some(&b) = s.bands.get(i) else { return };
        let mut edit = None;
        for (name, list) in [
            ("Shape", List::Shape),
            ("Slope", List::Slope),
            ("Stereo placement", List::Placement),
        ] {
            ui.menu_button(name, |ui| edit = list.choices(ui, b));
        }
        for (name, change) in [
            (
                if b.dynamic { "Make static" } else { "Make dynamic" },
                Edit::Dynamic(!b.dynamic),
            ),
            (
                if b.spectral {
                    "Spectral off"
                } else {
                    "Spectral dynamics"
                },
                Edit::Spectral(!b.spectral),
            ),
            (if b.on { "Bypass" } else { "Turn on" }, Edit::On(!b.on)),
        ] {
            if ui.button(name).clicked() {
                edit = Some(change);
                ui.close();
            }
        }
        if let Some(edit) = edit {
            for &j in targets.iter() {
                if let Some(b) = s.bands.get_mut(j) {
                    edit.apply(b);
                }
            }
        }
        if ui.button("Delete").clicked() {
            self.delete(s, &targets);
            ui.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turning_dynamics_or_spectral_on_gives_a_range() {
        let mut b = Band::default();
        Edit::Spectral(true).apply(&mut b);
        assert!(b.spectral && b.dynamic);
        assert_eq!(b.range, -6.);
        b.range = 4.;
        Edit::Dynamic(false).apply(&mut b);
        Edit::Dynamic(true).apply(&mut b);
        assert_eq!(b.range, 4.);
        Edit::Slope(f64::INFINITY).apply(&mut b);
        assert_eq!(slope_label(b.f.slope), "Brickwall");
        assert_eq!(List::Slope.label(Band::default()), "12 dB/oct");
        assert_eq!(List::Shape.label(b), "Bell");
        assert_eq!(shape_label(Shape::FlatTilt), "Flat Tilt");
    }
}
