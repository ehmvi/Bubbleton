use super::{Editor, graph::ink};
use crate::{
    builtin::eq::Eq,
    device::Processor,
    dsp::eq::{MAX_BANDS, Mode, Settings},
    ui::style::{col, mono, theme},
};
use eframe::egui::{Align2, Color32, Rect, Response, Sense, Ui, pos2, vec2};

fn button(ui: &Ui, r: Rect, label: &str, active: Option<Color32>) -> Response {
    let t = theme();
    let response = ui.interact(
        r,
        ui.scope_id().with(("eq-button", r.left() as i32, r.top() as i32)),
        Sense::click(),
    );
    let p = ui.painter_at(r);
    p.rect_filled(r, 1., active.unwrap_or(col(t.off)));
    let size = 12f32.min((r.width() - 2.) / (label.chars().count() as f32 * 0.61));
    p.text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        mono(size),
        active.map_or(col(t.text), |bg| ink(&t, bg)),
    );
    response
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
            if button(ui, at(x, 40.), label, None).clicked() {
                self.history_request = Some(redo);
            }
        }
        if button(ui, at(88., 110.), "Load Pro-Q preset", None).clicked() {
            self.load(now);
        }
        if button(ui, at(202., 44.), "Reset", None).clicked() {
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
            if button(ui, at(x, 84.), label, (s.mode == mode).then(|| col(t.cyan))).clicked() {
                s.mode = mode;
            }
            x += 88.;
        }
        if linear {
            let name = ["Low", "Medium", "High", "Very High", "Maximum"][s.resolution.min(4)];
            if button(ui,at(x,70.),name,None).on_hover_text("Linear phase resolution: higher is more exact in the lows, and holds the sound back longer. Click for the next.").clicked() {
                s.resolution = (s.resolution.min(4)+1)%5;
            }
            x += 74.;
        }
        x += 6.;
        if button(ui, at(x,84.), "Spectral HQ",s.spectral_hq.then(||col(t.cyan))).on_hover_text("Spectral dynamics: off, they work with no latency. On, every FFT bin is its own band: finer, for about 21 ms of latency.").clicked() {
            s.spectral_hq = !s.spectral_hq;
        }
        if button(ui, at(x + 88., 50.), &format!("+-{} dB", self.range), None).clicked() {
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
