//! Numeric controls keep knob positions in the model and type in displayed units.
use super::bars::{BAR_FONT, fits};
use crate::{
    model::Theme,
    ui::style::{col, mono, theme},
};
use eframe::egui::{
    self, Align2, Id, Key, Modifiers, PointerButton, Rect, Sense, Stroke, StrokeKind, TextEdit, Ui, text::CCursorRange,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Field {
    Frequency,
    Gain,
    Q,
    Threshold,
    Range,
    Attack,
    Release,
    Density,
    Scale,
    Output,
    Pan,
}
use Field::*;

fn parse(input: &str) -> Option<f64> {
    let lower = input.trim().to_ascii_lowercase();
    let mut value = lower.as_str();
    for label in [
        "gain scale",
        "output",
        "pan",
        "q",
        "thresh",
        "range",
        "attack",
        "release",
        "density",
    ] {
        if let Some(rest) = value.strip_prefix(label)
            && rest.starts_with([' ', ':', '\t'])
        {
            value = rest.trim_start_matches(':').trim();
            break;
        }
    }
    value = value
        .trim_end_matches("db")
        .trim_end_matches("ms")
        .trim_end_matches("hz")
        .trim_end_matches('%')
        .trim();
    match value {
        "c" => return Some(0.),
        "inf" | "-inf" => return Some(-1000.),
        _ => {}
    }
    let (number, k) = if let Some(v) = value.strip_suffix('k') {
        (v, 1000.)
    } else if let Some(v) = value.strip_suffix('l') {
        (v, -1.)
    } else {
        (value.strip_suffix('r').unwrap_or(value), 1.)
    };
    let v = number.trim().parse::<f64>().ok()? * k;
    (!v.is_nan()).then_some(v)
}

impl Field {
    fn bounds(self) -> (f64, f64) {
        match self {
            Frequency => (10., 30000.),
            Q => (0.025, 40.),
            Gain | Range => (-30., 30.),
            Threshold => (-90., 0.),
            Attack | Release | Density => (0., 100.),
            Scale => (0., 200.),
            Output => (-36., 36.),
            Pan => (-1., 1.),
        }
    }

    fn fraction(self, v: f64) -> f64 {
        let (lo, hi) = self.bounds();
        let v = v.clamp(lo, hi);
        if matches!(self, Frequency | Q) {
            (v / lo).ln() / (hi / lo).ln()
        } else {
            (v - lo) / (hi - lo)
        }
    }

    fn drag(self, v: f64, dy: f32, fine: bool) -> f64 {
        let k = if fine { 600. } else { 150. };
        let t = (self.fraction(v) - dy as f64 / k).clamp(0., 1.);
        let (lo, hi) = self.bounds();
        if matches!(self, Frequency | Q) {
            lo * (hi / lo).powf(t)
        } else {
            lo + t * (hi - lo)
        }
    }

    fn reset(self) -> f64 {
        match self {
            Frequency => 1000.,
            Q => 1.,
            Threshold => -30.,
            Attack | Release | Density => 50.,
            Scale => 100.,
            _ => 0.,
        }
    }

    fn typed(self, text: &str) -> Option<f64> {
        let value = parse(text)?;
        let (lo, hi) = self.bounds();
        Some(
            match self {
                Pan => value / 50.,
                Attack => 100. * (value.max(0.5) / 0.5).log(200.),
                Release => 100. * (value.max(10.) / 10.).log(100.),
                _ => value,
            }
            .clamp(lo, hi),
        )
    }

    fn displayed(self, v: f64) -> f64 {
        match self {
            Attack => 0.5 * 200f64.powf(v / 100.),
            Release => 10. * 100f64.powf(v / 100.),
            Pan => v * 50.,
            _ => v,
        }
    }

    fn label(self, v: f64, small: bool) -> String {
        let v = self.displayed(v);
        match self {
            Frequency if v >= 1000. => format!("{:.2} kHz", v / 1000.),
            Frequency if v < 100. => format!("{v:.1} Hz"),
            Frequency => format!("{v:.0} Hz"),
            Gain => format!("{v:+.2} dB"),
            Q if small => format!("Q: {v:.3}"),
            Q => format!("Q {v:.2}"),
            Threshold => format!("Thresh {v:.1} dB"),
            Range => format!("Range {v:+.1} dB"),
            Attack | Release => {
                let name = if self == Attack { "Attack" } else { "Release" };
                if v < 10. {
                    format!("{name} {v:.1} ms")
                } else {
                    format!("{name} {v:.0} ms")
                }
            }
            Density => format!("Density {v:.0}%"),
            Scale => format!("Gain Scale {v:.0}%"),
            Output => format!("Output {v:+.1} dB"),
            Pan => match v.round() as i32 {
                0 => "Pan C".into(),
                n if n < 0 => format!("Pan {}L", -n),
                n => format!("Pan {n}R"),
            },
        }
    }

    /// What a field `width` points wide shows: its label when that fits at the bars' one text
    /// size, else the label with its name shortened ("Thr -30.0 dB", "Rel 1000 ms").
    pub(super) fn caption(self, v: f64, small: bool, width: f32) -> String {
        let label = self.label(v, small);
        if fits(&label, width, BAR_FONT) {
            return label;
        }
        let (name, short) = match self {
            Threshold => ("Thresh", "Thr"),
            Range => ("Range", "Rng"),
            Attack => ("Attack", "Att"),
            Release => ("Release", "Rel"),
            Density => ("Density", "Dens"),
            Scale => ("Gain Scale", "Scale"),
            Output => ("Output", "Out"),
            _ => return label,
        };
        label.replacen(name, short, 1)
    }

    /// The label without its name or a trailing " dB": what the text box opens with.
    fn bare(self, v: f64, small: bool) -> String {
        let label = self.label(v, small);
        let name = match self {
            Frequency | Gain => "",
            Q if small => "Q:",
            Q => "Q",
            Threshold => "Thresh",
            Range => "Range",
            Attack => "Attack",
            Release => "Release",
            Density => "Density",
            Scale => "Gain Scale",
            Output => "Output",
            Pan => "Pan",
        };
        let value = label.strip_prefix(name).unwrap_or(&label).trim_start();
        value.strip_suffix(" dB").unwrap_or(value).to_string()
    }
}

#[derive(Default)]
pub(super) struct Entry {
    /// Field id, text being typed, and the text it opened with.
    edit: Option<(Id, String, String)>,
    pub(super) in_box: bool,
    /// The edited field was drawn this frame.
    seen: bool,
}

impl Entry {
    /// Bar fields use the salt "eqp", band box fields "eqh".
    pub(super) fn id(ui: &Ui, salt: &str, field: Field) -> Id {
        ui.scope_id().with((salt, field))
    }

    pub(super) fn open(&mut self, ui: &Ui, id: Id, small: bool, text: String) {
        let mut state = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
        state.cursor.set_char_range(Some(CCursorRange::select_all_str(&text)));
        state.store(ui.ctx(), id);
        ui.memory_mut(|m| m.request_focus(id));
        self.edit = Some((id, text.clone(), text));
        self.in_box = small;
        self.seen = true;
    }

    pub(super) fn begin_frame(&mut self) {
        self.seen = false;
    }

    /// Drop an edit whose field went away (its band was deselected or deleted).
    pub(super) fn end_frame(&mut self) {
        if !self.seen {
            self.edit = None;
            self.in_box = false;
        }
    }

    pub(super) fn active(&self) -> bool {
        self.edit.is_some()
    }

    pub(super) fn field(&mut self, ui: &mut Ui, r: Rect, salt: &str, field: Field, v: f64) -> Option<f64> {
        let small = salt == "eqh";
        let id = Self::id(ui, salt, field);
        let t = theme();
        let p = ui.painter_at(r);
        p.rect_filled(r, 1., col(t.field));
        if let Some((_, buf, opened)) = self.edit.as_mut().filter(|(key, ..)| *key == id) {
            self.seen = true;
            // Escape is taken here, so the window's own Escape (clear the selection) never
            // sees it: it cancels the typing and nothing else.
            let (enter, escape, double) = ui.input_mut(|i| {
                (
                    i.key_pressed(Key::Enter),
                    i.consume_key(Modifiers::NONE, Key::Escape),
                    i.pointer.button_double_clicked(PointerButton::Primary)
                        && i.pointer.interact_pos().is_some_and(|pt| r.contains(pt)),
                )
            });
            let resp = ui.put(
                r,
                TextEdit::singleline(buf)
                    .id(id)
                    .font(mono(BAR_FONT))
                    .frame(egui::Frame::NONE)
                    .text_color(col(t.text))
                    .margin(egui::Margin::ZERO)
                    .align(Align2::CENTER_CENTER)
                    .desired_width(r.width()),
            );
            if enter || escape || double || !resp.has_focus() {
                let value = if double {
                    Some(field.reset())
                } else if escape || buf == opened {
                    None
                } else {
                    field.typed(buf)
                };
                resp.surrender_focus();
                self.edit = None;
                self.in_box = false;
                return value;
            }
            return None;
        }
        let response = ui.interact(r, id, Sense::click_and_drag());
        if response.dragged() || response.hovered() {
            p.rect_stroke(r, 1., Stroke::new(1., col(t.dim)), StrokeKind::Inside);
        }
        let level = matches!(field, Density | Scale).then(|| field.fraction(v) as f32);
        caption(&p, &t, r, &field.caption(v, small, r.width()), level);
        if response.double_clicked() {
            return Some(field.reset());
        }
        if response.clicked() {
            self.open(ui, id, small, field.bare(v, small));
        }
        response
            .dragged()
            .then(|| field.drag(v, response.drag_delta().y, ui.input(|i| i.modifiers.shift)))
    }
}

/// Height of the level bar under a Density or Gain Scale caption.
const LEVEL: f32 = 3.;

/// Draws a field's caption and, for a level field, its bar. The bar runs along the
/// bottom edge under the caption, never behind it: a fill behind the text cut the
/// caption in two halves on two backgrounds, and in a light theme its pale colour
/// hid where the level ends. The bar takes the theme's accent, which stands out on
/// the field in every theme.
fn caption(p: &egui::Painter, t: &Theme, r: Rect, label: &str, level: Option<f32>) {
    let mut text = r;
    if let Some(level) = level {
        text.max.y -= LEVEL;
        let bar = Rect::from_min_max(
            egui::pos2(r.left(), r.bottom() - LEVEL),
            egui::pos2(r.left() + level.clamp(0., 1.) * r.width(), r.bottom()),
        );
        if bar.is_positive() {
            p.rect_filled(bar, 0., col(t.cyan));
        }
    }
    let size = BAR_FONT
        .min((r.width() - 2.) / (label.chars().count() as f32 * 0.61))
        .max(10.);
    p.text(text.center(), Align2::CENTER_CENTER, label, mono(size), col(t.text));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn units_labels_and_rejects() {
        for (text, v) in [
            ("1k", 1000.),
            ("1.2 kHz", 1200.),
            (" 12 Hz ", 12.),
            ("-3 dB", -3.),
            ("50%", 50.),
            ("10 ms", 10.),
            ("20L", -20.),
            ("20r", 20.),
            ("c", 0.),
            ("inf", -1000.),
            ("-INF", -1000.),
            ("+3", 3.),
            ("1e3", 1000.),
            ("Q 1.00", 1.),
            ("Q: 1.234", 1.234),
            ("Thresh -30.0 dB", -30.),
            ("Range +5.0 dB", 5.),
            ("Attack 7.1 ms", 7.1),
            ("Release 100 ms", 100.),
            ("Density 50%", 50.),
            ("Gain Scale 120%", 120.),
            ("Output -2.0 dB", -2.),
            ("Pan C", 0.),
            ("Pan 25L", -25.),
        ] {
            assert_eq!(parse(text), Some(v), "{text}");
        }
        for text in [
            "",
            "1kk",
            "hz",
            "foo 2",
            "1.2.3",
            "10s",
            "NaN",
            "--1",
            "L",
            "Q",
            "12 dB/oct",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
        assert_eq!(Pan.typed("20L"), Some(-0.4));
        assert_eq!(Gain.typed("+inf"), Some(30.));
        assert_eq!(Threshold.typed("inf"), Some(-90.));
        assert_eq!(Release.typed("100ms"), Some(50.));
        assert_eq!(Attack.typed("100ms"), Some(100.));
    }
    #[test]
    fn units_round_only_on_display() {
        for (field, v, text) in [
            (Frequency, 97.234, "97.2 Hz"),
            (Frequency, 510.87, "511 Hz"),
            (Frequency, 4960., "4.96 kHz"),
            (Gain, 1.832, "+1.83 dB"),
            (Q, 1., "Q 1.00"),
            (Range, -6., "Range -6.0 dB"),
            (Attack, 50., "Attack 7.1 ms"),
            (Release, 50., "Release 100 ms"),
            (Density, 51.7, "Density 52%"),
            (Scale, 102.2, "Gain Scale 102%"),
            (Pan, -0.5, "Pan 25L"),
            (Pan, 0., "Pan C"),
            (Pan, 1., "Pan 50R"),
        ] {
            assert_eq!(field.label(v, false), text);
        }
        assert_eq!(Q.label(1., true), "Q: 1.000");
        for (field, v, small, text) in [
            (Frequency, 4960., false, "4.96 kHz"),
            (Gain, 1.832, true, "+1.83"),
            (Q, 1., false, "1.00"),
            (Q, 1., true, "1.000"),
            (Threshold, -30., false, "-30.0"),
            (Range, -6., false, "-6.0"),
            (Attack, 50., false, "7.1 ms"),
            (Release, 50., false, "100 ms"),
            (Density, 50., false, "50%"),
            (Scale, 100., false, "100%"),
            (Output, 0., false, "+0.0"),
            (Pan, -0.5, false, "25L"),
            (Pan, 0., false, "C"),
        ] {
            assert_eq!(field.bare(v, small), text);
            // What the box opens with commits back to the value it shows.
            let back = field.typed(text).unwrap();
            assert_eq!(field.label(back, small), field.label(v, small));
        }
    }
    #[test]
    fn logarithmic_linear_and_fine_drag() {
        assert_eq!(Gain.drag(-30., -150., false), 30.);
        assert_eq!(Output.drag(-36., -150., true), -18.);
        assert_eq!(Scale.drag(0., -600., true), 200.);
        assert_eq!(Q.drag(0.025, -75., false), 1.);
        assert!((Frequency.drag(10., -75., false) - 10. * 3000f64.sqrt()).abs() < 1e-8);
        for f in [
            Frequency, Q, Attack, Release, Density, Gain, Threshold, Range, Pan, Scale, Output,
        ] {
            let v = f.reset();
            assert!((f.typed(&f.displayed(v).to_string()).unwrap() - v).abs() < 1e-8);
        }
    }
    /// Gain Scale in the bottom bar and Density in the band bar, at their real
    /// size, in every built-in theme: the caption is whole on the field and the bar
    /// shows the level beneath it.
    #[test]
    fn a_level_caption_never_sits_on_its_bar() {
        use crate::ui::style::{PRESETS, contrast};
        use egui::{Shape, pos2, vec2};
        let ctx = egui::Context::default();
        for (name, t) in PRESETS {
            for level in [0.25, 0.5, 1.] {
                for (label, width) in [("Gain Scale 100%", 110.), ("Density 50%", 100.), ("50%", 40.)] {
                    let r = Rect::from_min_size(pos2(20., 20.), vec2(width, 18.));
                    let mut out = ctx.run_ui(Default::default(), |ui| {
                        caption(ui.painter(), &t, r, label, Some(level));
                    });
                    out.textures_delta.clear();
                    let (mut bars, mut texts) = (vec![], vec![]);
                    for c in &out.shapes {
                        match &c.shape {
                            Shape::Rect(s) => bars.push((s.rect, s.fill)),
                            Shape::Text(s) => texts.push(Rect::from_min_size(s.pos, s.galley.size())),
                            _ => {}
                        }
                    }
                    let [(bar, fill)] = bars[..] else {
                        panic!("{name}: one bar, got {bars:?}")
                    };
                    let [text] = texts[..] else {
                        panic!("{name}: one caption, got {texts:?}")
                    };
                    let where_ = format!("{name}, {label} at {level}");
                    assert!(!text.intersects(bar), "{where_}: caption {text:?} on bar {bar:?}");
                    assert!(r.contains_rect(text) && r.contains_rect(bar), "{where_}");
                    assert!((bar.width() - level * width).abs() < 0.01, "{where_}: {bar:?}");
                    assert!(contrast(col(t.text), col(t.field)) >= 4.5, "{where_}: caption");
                    assert!(contrast(fill, col(t.field)) >= 3., "{where_}: bar {fill:?}");
                }
            }
        }
    }
}
