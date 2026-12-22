use super::{Editor, graph::ink, numeric::Field};
use crate::{
    builtin::eq::Eq,
    device::Processor,
    dsp::eq::{MAX_BANDS, Mode, Settings},
    model::EqAnalyzer,
    ui::style::{col, mono, theme},
};
use eframe::egui::{self, Align2, Color32, FontId, Id, Rect, Response, Sense, Ui, pos2, vec2};
use std::hash::Hash;

const HINT: &str = "Click: add a band. Drag: move. Right-click: more. Wheel: Q (Ctrl: gain, Alt: dynamic range).";

fn label(ui: &Ui, r: Rect, text: &str, color: Color32, max: f32) {
    let size = max.min((r.width() - 2.) / (text.chars().count() as f32 * 0.61));
    ui.painter_at(r)
        .text(r.center(), Align2::CENTER_CENTER, text, mono(size), color);
}

/// `text` as it fits in `width` points in `font`: whole, or cut and ended with "…".
pub(super) fn elide(ui: &Ui, text: &str, font: FontId, width: f32) -> String {
    let fits = |s: String| ui.painter().layout_no_wrap(s, font.clone(), Color32::WHITE).size().x <= width;
    if fits(text.to_owned()) {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let cut = |n: usize| chars[..n].iter().collect::<String>().trim_end().to_owned() + "…";
    // The longest prefix that fits with the ellipsis.
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(cut(mid)) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 && !fits("…".into()) {
        return String::new();
    }
    cut(lo)
}

/// A painted button: `off` when idle, the given colour when active. Ids come
/// from `id` so a button that moves with its band keeps its state.
pub(super) fn button(
    ui: &Ui,
    id: impl Hash + std::fmt::Debug,
    r: Rect,
    text: &str,
    active: Option<Color32>,
) -> Response {
    let t = theme();
    let response = ui.interact(r, ui.scope_id().with(("eq-button", id)), Sense::click());
    ui.painter_at(r).rect_filled(r, 1., active.unwrap_or(col(t.off)));
    label(ui, r, text, active.map_or(col(t.text), |bg| ink(&t, bg)), 12.);
    response
}

/// Listen: true while the pointer button is held on it. The response carries the drag.
pub(super) fn hold(ui: &Ui, id: Id, r: Rect, text: &str) -> (bool, Response) {
    let t = theme();
    let response = ui.interact(r, id, Sense::drag());
    let held = response.is_pointer_button_down_on();
    let fill = col(if held { t.solo } else { t.off });
    ui.painter_at(r).rect_filled(r, 1., fill);
    label(ui, r, text, if held { ink(&t, fill) } else { col(t.text) }, 10.5);
    (held, response)
}

/// A small "x" that deletes.
pub(super) fn cross(ui: &Ui, id: Id, r: Rect) -> bool {
    let t = theme();
    let response = ui.interact(r, id, Sense::click()).on_hover_text("Delete");
    let color = col(if response.hovered() { t.text } else { t.dim });
    ui.painter_at(r)
        .text(r.center(), Align2::CENTER_CENTER, "x", mono(13.), color);
    response.clicked()
}

/// A selectable entry that closes its menu when picked.
fn pick<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, choice: T, text: String) -> bool {
    let clicked = ui.selectable_label(*value == choice, text).clicked();
    if clicked {
        *value = choice;
        ui.close();
    }
    clicked
}

pub(super) const SPEEDS: [&str; 5] = ["Very Slow", "Slow", "Medium", "Fast", "Very Fast"];
pub(super) const RESOLUTIONS: [&str; 4] = ["Low", "Medium", "High", "Maximum"];

fn analyzer_menu(ui: &mut Ui, prefs: &mut EqAnalyzer) {
    ui.menu_button("Range", |ui| {
        for v in [60., 90., 120.] {
            pick(ui, &mut prefs.range, v, format!("{v} dB"));
        }
    });
    ui.menu_button("Resolution", |ui| {
        for (i, name) in RESOLUTIONS.iter().enumerate() {
            pick(ui, &mut prefs.res, i, (*name).into());
        }
    });
    ui.menu_button("Speed", |ui| {
        for (i, name) in SPEEDS.iter().enumerate() {
            pick(ui, &mut prefs.speed, i, (*name).into());
        }
    });
    ui.menu_button("Tilt", |ui| {
        for v in [0., 1.5, 3., 4.5, 6.] {
            pick(ui, &mut prefs.tilt, v, format!("{v} dB/oct"));
        }
    });
}

impl Editor {
    pub(super) fn top(&mut self, ui: &Ui, rect: Rect, s: &mut Settings, eq: &Eq, now: f64) {
        let t = theme();
        let linear = s.mode == Mode::LinearPhase;
        let latency = eq.latency_samples();
        let label = if latency == 0 {
            "No latency".into()
        } else {
            format!("Latency {:.1} ms", latency as f64 * 1000. / eq.sample_rate())
        };
        let readout = format!("{} / {MAX_BANDS} bands    {label}", s.bands.len());
        // The specified layout when it fits; otherwise squeeze the buttons so the
        // readout stays visible down to the minimum window width.
        let end = if linear { 738. } else { 664. };
        let reserve = |font: f32| readout.len() as f32 * font * 0.61 + 12.;
        let compact = 100. + end + reserve(12.) > rect.width();
        let font = if compact { 10. } else { 12. };
        let start = if compact { 62. } else { 100. };
        let k = ((rect.width() - start - reserve(font)) / end).clamp(0.5, 1.);
        let at = |x: f32, w: f32| Rect::from_min_size(rect.min + vec2(start + x * k, 6.), vec2(w * k, 18.));
        ui.painter().text(
            rect.left_center() + vec2(6., 0.),
            Align2::LEFT_CENTER,
            "RL-EQ",
            mono(15.),
            col(t.orange),
        );
        for (redo, x, label) in [(false, 0., "Undo"), (true, 44., "Redo")] {
            if button(ui, label, at(x, 40.), label, None).clicked() {
                self.history_request = Some(redo);
            }
        }
        if button(ui, "load", at(88., 110.), "Load Pro-Q preset", None).clicked() {
            self.load(now);
        }
        if button(ui, "reset", at(202., 44.), "Reset", None).clicked() {
            *s = Settings {
                resolution: 0,
                ..Settings::default()
            };
            self.selection.clear();
        }
        let mut x = 256.;
        for (label, mode) in [
            ("Zero Latency", Mode::ZeroLatency),
            ("Natural Phase", Mode::NaturalPhase),
            ("Linear Phase", Mode::LinearPhase),
        ] {
            if button(ui, label, at(x, 84.), label, (s.mode == mode).then(|| col(t.cyan))).clicked() {
                s.mode = mode;
            }
            x += 88.;
        }
        if linear {
            let name = ["Low", "Medium", "High", "Very High", "Maximum"][s.resolution.min(4)];
            if button(ui, "resolution", at(x, 70.), name, None).on_hover_text("Linear phase resolution: higher is more exact in the lows, and holds the sound back longer. Click for the next.").clicked() {
                s.resolution = (s.resolution.min(4)+1)%5;
            }
            x += 74.;
        }
        x += 6.;
        if button(ui, "hq", at(x, 84.), "Spectral HQ", s.spectral_hq.then(||col(t.cyan))).on_hover_text("Spectral dynamics: off, they work with no latency. On, every FFT bin is its own band: finer, for about 21 ms of latency.").clicked() {
            s.spectral_hq = !s.spectral_hq;
        }
        if button(ui, "range", at(x + 88., 50.), &format!("+-{} dB", self.range), None).clicked() {
            self.range = match self.range {
                3 => 6,
                6 => 12,
                12 => 30,
                _ => 3,
            };
        }
        ui.painter().text(
            pos2(rect.right() - 6., rect.center().y),
            Align2::RIGHT_CENTER,
            readout,
            mono(font),
            col(t.dim),
        );
    }
}

impl Editor {
    pub(super) fn bottom(&mut self, ui: &mut Ui, rect: Rect, s: &mut Settings, prefs: &mut EqAnalyzer) {
        let t = theme();
        let at = |x: f32, w: f32| Rect::from_min_size(rect.min + vec2(x, 6.), vec2(w, 18.));
        let on = |flag: bool, c: [u8; 3]| flag.then(|| col(c));
        if button(ui, "bypass", at(10., 54.), "Bypass", on(s.bypass, t.orange)).clicked() {
            s.bypass = !s.bypass;
        }
        if button(ui, "auto gain", at(70., 70.), "Auto Gain", on(s.auto_gain, t.cyan)).clicked() {
            s.auto_gain = !s.auto_gain;
        }
        for (x, w, field) in [
            (146., 110., Field::Scale),
            (262., 100., Field::Output),
            (396., 70., Field::Pan),
        ] {
            let value = match field {
                Field::Scale => &mut s.scale,
                Field::Output => &mut s.output,
                _ => &mut s.pan,
            };
            if let Some(v) = self.entry.field(ui, at(x, w), "eqb", field, *value) {
                *value = v;
            }
        }
        if button(ui, "invert", at(368., 22.), "Ø", on(s.invert, t.orange))
            .on_hover_text("Flip the output's phase")
            .clicked()
        {
            s.invert = !s.invert;
        }
        let analyzer = button(ui, "analyzer", at(482., 64.), "Analyzer", None);
        egui::Popup::menu(&analyzer).show(|ui| analyzer_menu(ui, prefs));
        if button(ui, "freeze", at(552., 50.), "Freeze", on(self.analyzer.freeze, t.cyan))
            .on_hover_text("Holds the loudest the spectrum has been, as a line over it. Click again to let go.")
            .clicked()
        {
            self.analyzer.freeze = !self.analyzer.freeze;
        }
        // A status message takes the hint's place. Either is cut to the space left, never
        // clipped mid-letter by the window edge.
        let text = self.status.as_ref().map_or(HINT, |(msg, _)| msg.as_str());
        let x = rect.left() + 614.;
        let text = elide(ui, text, mono(10.5), rect.right() - 6. - x);
        ui.painter_at(rect).text(
            pos2(x, rect.center().y),
            Align2::LEFT_CENTER,
            text,
            mono(10.5),
            col(t.dim),
        );
    }
}
