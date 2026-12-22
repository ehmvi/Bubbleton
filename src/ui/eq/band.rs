//! The band bar (the last selected band, edits every selected band) and the
//! band box (the hovered band, edits only that band).
use super::{
    Axes, Editor, band_color,
    bars::{BAR_FONT, button, cross, hold},
    interaction::scroll,
    menu::{Edit, List},
    numeric::{Entry, Field},
};
use crate::{
    dsp::eq::{Band, Settings},
    ui::style::{col, col_a, mono, theme},
};
use eframe::egui::{self, Align2, Color32, Id, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};

pub(super) const BAR_W: f32 = 680.;
pub(super) const BOX: egui::Vec2 = egui::vec2(176., 60.);

/// Row 2 of the bar holds the dynamics of gain shapes.
pub(super) fn bar_height(b: &Band) -> f32 {
    if b.dynamic && b.f.shape.has_gain() { 52. } else { 28. }
}

/// Centred under the band and 18 pt above the graph's bottom; none if the graph
/// is too narrow to hold it.
pub(super) fn bar_rect(a: Axes, b: &Band) -> Option<Rect> {
    let g = a.rect;
    let half = BAR_W / 2. + 4.;
    if g.right() - half < g.left() + half {
        return None;
    }
    let cx = a.x(b.f.hz).clamp(g.left() + half, g.right() - half);
    let h = bar_height(b);
    Some(Rect::from_min_size(
        pos2(cx - BAR_W / 2., g.bottom() - 18. - h),
        vec2(BAR_W, h),
    ))
}

/// 14 pt above the handle, or below it when there is no room above.
pub(super) fn box_rect(a: Axes, handle: Pos2) -> Rect {
    let g = a.rect;
    let x = (handle.x - BOX.x / 2.).clamp(g.left() + 2., (g.right() - BOX.x - 2.).max(g.left() + 2.));
    let above = handle.y - 14. - BOX.y;
    let y = if above >= g.top() { above } else { handle.y + 14. };
    Rect::from_min_size(pos2(x, y), BOX)
}

/// Which fields exist in the bar for a band, left to right.
pub(super) fn bar_fields(b: &Band) -> Vec<Field> {
    let gain = b.f.shape.has_gain();
    let mut fields = vec![Field::Frequency];
    if gain {
        fields.push(Field::Gain);
    }
    fields.push(Field::Q);
    if b.dynamic && gain {
        if !b.auto {
            fields.push(Field::Threshold);
        }
        fields.extend([Field::Range, Field::Attack, Field::Release]);
        if b.spectral {
            fields.push(Field::Density);
        }
    }
    fields
}

/// Row top, x from the bar's inner left and width of a bar field. With an
/// automatic threshold the dynamics fields move left into its place.
pub(super) fn slot(field: Field, auto: bool) -> (f32, f32, f32) {
    let a = if auto { 44. } else { 132. };
    match field {
        Field::Frequency => (5., 258., 76.),
        Field::Gain => (5., 338., 66.),
        Field::Q => (5., 408., 60.),
        Field::Threshold => (29., 44., 84.),
        Field::Range => (29., a, 90.),
        Field::Attack => (29., a + 94., 84.),
        Field::Release => (29., a + 182., 90.),
        _ => (29., a + 332., 90.),
    }
}

fn value(b: &Band, field: Field) -> f64 {
    match field {
        Field::Frequency => b.f.hz,
        Field::Gain => b.f.gain,
        Field::Q => b.f.q,
        Field::Threshold => b.threshold,
        Field::Range => b.range,
        Field::Attack => b.attack,
        Field::Release => b.release,
        Field::Density => b.density,
        _ => 0.,
    }
}

/// A bar value applied to every target: frequency and Q as a ratio and gain as
/// an offset so a selection keeps its spacing, the rest as the same value.
pub(super) fn commit(s: &mut Settings, targets: &[usize], shown: &Band, field: Field, v: f64) {
    for &j in targets {
        let Some(b) = s.bands.get_mut(j) else { continue };
        match field {
            Field::Frequency => b.f.hz = (b.f.hz * v / shown.f.hz).clamp(10., 30000.),
            Field::Q => b.f.q = (b.f.q * v / shown.f.q).clamp(0.025, 40.),
            Field::Gain => b.f.gain = (b.f.gain + v - shown.f.gain).clamp(-30., 30.),
            Field::Threshold => b.threshold = v,
            Field::Range => b.range = v,
            Field::Attack => b.attack = v,
            Field::Release => b.release = v,
            Field::Density => b.density = v,
            _ => {}
        }
    }
}

/// A painted popup button over a list of choices.
fn list(ui: &Ui, id: impl std::hash::Hash + std::fmt::Debug, r: Rect, which: List, b: Band) -> Option<Edit> {
    let response = button(ui, id, r, &which.label(b), None);
    egui::Popup::menu(&response)
        .show(|ui| which.choices(ui, b))
        .and_then(|inner| inner.inner)
}

fn now_color(db: f32) -> Color32 {
    let t = theme();
    col(if db.abs() > 0.05 { t.orange } else { t.dim })
}

fn power_icon(ui: &Ui, r: Rect, on: bool, hovered: bool) {
    let t = theme();
    let c = col(if on {
        t.orange
    } else if hovered {
        t.text
    } else {
        t.dim
    });
    let p = ui.painter_at(r);
    let o = r.center();
    let arc = (1..=11)
        .map(|k| {
            let a = std::f32::consts::TAU * k as f32 / 12. - std::f32::consts::FRAC_PI_2;
            o + 5. * vec2(a.cos(), a.sin())
        })
        .collect();
    p.add(Shape::line(arc, Stroke::new(1.5, c)));
    p.line_segment([o - vec2(0., 6.), o - vec2(0., 1.)], Stroke::new(1.5, c));
}

fn headphones_icon(ui: &Ui, r: Rect, color: Color32) {
    let p = ui.painter_at(r);
    let o = r.center() + vec2(0., 1.);
    let band = (0..=12)
        .map(|k| {
            let a = std::f32::consts::PI * (1. + k as f32 / 12.);
            o + 6. * vec2(a.cos(), a.sin())
        })
        .collect();
    p.add(Shape::line(band, Stroke::new(1.5, color)));
    for side in [-1., 1.] {
        let cup = Rect::from_center_size(o + vec2(side * 5.5, 2.), vec2(3., 5.));
        p.rect_filled(cup, 1., color);
    }
}

impl Editor {
    pub(super) fn band_bar(&mut self, ui: &mut Ui, a: Axes, s: &mut Settings, live: &[f32]) {
        self.bar = None;
        let Some(&i) = self.selection.last() else { return };
        let Some(&b) = s.bands.get(i) else { return };
        let Some(r) = bar_rect(a, &b) else { return };
        self.bar = Some(r);
        let t = theme();
        // Clicks on the bar's background must not add bands on the graph below.
        ui.interact(r, ui.scope_id().with("eq-bar"), Sense::click());
        let p = ui.painter();
        p.rect_filled(r, 4., col_a(t.panel, 242));
        p.rect_stroke(r, 4., Stroke::new(1., band_color(&t, i)), StrokeKind::Inside);
        let x = r.left() + 6.;
        let row = |y: f32| move |dx: f32, w: f32| Rect::from_min_size(pos2(x + dx, r.top() + y), vec2(w, 18.));
        let (one, two) = (row(5.), row(29.));
        let targets = self.selection.clone();
        let gain = b.f.shape.has_gain();
        let on = |flag: bool, c: [u8; 3]| flag.then(|| col(c));
        let mut edit = None;
        if button(ui, "bar on", one(0., 30.), "On", on(b.on, t.orange)).clicked() {
            edit = Some(Edit::On(!b.on));
        }
        for (dx, w, which) in [
            (34., 78., List::Shape),
            (116., 78., List::Slope),
            (198., 56., List::Placement),
        ] {
            if let Some(e) = list(ui, ("bar list", dx as i32), one(dx, w), which, b) {
                edit = Some(e);
            }
        }
        for f in bar_fields(&b) {
            let (y, dx, w) = slot(f, b.auto);
            if let Some(v) = self.entry.field(ui, row(y)(dx, w), "eqp", f, value(&b, f)) {
                commit(s, &targets, &b, f, v);
            }
        }
        if hold(ui, ui.scope_id().with(("eqp", "solo")), one(472., 44.), "Listen").0 {
            self.listen = Some(i);
        }
        if gain {
            if button(ui, "bar dyn", one(520., 36.), "Dyn", on(b.dynamic, t.cyan)).clicked() {
                edit = Some(Edit::Dynamic(!b.dynamic));
            }
            if button(ui, "bar spec", one(560., 36.), "Spec", on(b.spectral, t.cyan)).clicked() {
                edit = Some(Edit::Spectral(!b.spectral));
            }
        }
        let del = Rect::from_min_size(pos2(r.right() - 22., r.top() + 5.), vec2(16., 18.));
        if cross(ui, ui.scope_id().with(("eqp", "del")), del) {
            self.delete(s, &targets);
            return;
        }
        if bar_height(&b) > 28. {
            if button(ui, "bar auto", two(0., 40.), "Auto", on(b.auto, t.cyan)).clicked() {
                edit = Some(Edit::Auto(!b.auto));
            }
            let a = slot(Field::Range, b.auto).1;
            if button(ui, "bar ext", two(a + 276., 52.), "Ext SC", on(b.external, t.cyan))
                .on_hover_text("Listen to the device's sidechain instead of its own sound (set it in the device box).")
                .clicked()
            {
                edit = Some(Edit::External(!b.external));
            }
            let now = live.get(i).copied().unwrap_or_default();
            ui.painter().text(
                pos2(r.right() - 8., r.top() + 38.),
                Align2::RIGHT_CENTER,
                format!("{now:+.1} dB now"),
                mono(BAR_FONT),
                now_color(now),
            );
        }
        if let Some(edit) = edit {
            for &j in &targets {
                if let Some(band) = s.bands.get_mut(j) {
                    edit.apply(band);
                }
            }
        }
    }

    /// Pick the band of the box: it holds while the pointer is near it, a popup
    /// or its text field is open, or a drag is in progress; otherwise it follows the hover.
    pub(super) fn choose_box(&mut self, ui: &Ui, a: Axes, s: &Settings, hover: Option<usize>) {
        let pointer = ui.input(|i| i.pointer.hover_pos());
        let busy = egui::Popup::is_any_open(ui.ctx())
            || ui.ctx().dragged_id().is_some()
            || (self.entry.active() && self.entry.in_box);
        let kept = self
            .band_box
            .filter(|&(i, r)| i < s.bands.len() && (busy || pointer.is_some_and(|p| r.expand(8.).contains(p))))
            .map(|(i, _)| i);
        let band = if self.mouse.rubber.is_some() {
            None
        } else if let Some(i) = self.mouse.type_hz.filter(|&i| i < s.bands.len()) {
            Some(i)
        } else {
            kept.or(hover)
        };
        self.band_box = band.and_then(|i| Some((i, box_rect(a, a.handle(s.bands.get(i)?, s.scale)))));
    }

    pub(super) fn band_box(&mut self, ui: &mut Ui, a: Axes, s: &mut Settings, live: &[f32], sr: f64) {
        // The bar's "x" runs between choose_box and here; its delete clears the box.
        let Some((i, r)) = self.band_box.filter(|&(i, _)| i < s.bands.len()) else {
            self.band_box = None;
            self.mouse.type_hz = None;
            return;
        };
        let b = s.bands[i];
        let t = theme();
        ui.interact(r, ui.scope_id().with("eq-box"), Sense::click());
        ui.painter().rect_filled(r, 2., col_a(t.panel, 247));
        let at = |dx: f32, y: f32, w: f32| Rect::from_min_size(pos2(r.left() + dx, r.top() + y), vec2(w, 17.));
        let scope = ui.scope_id();
        let id = |name: &str| scope.with(("eqh", name));
        let power = at(4., 3., 16.);
        let response = ui.interact(power, id("on"), Sense::click()).on_hover_text(if b.on {
            "Bypass this band"
        } else {
            "Turn this band on"
        });
        power_icon(ui, power, b.on, response.hovered());
        if response.clicked() {
            s.bands[i].on = !b.on;
        }
        // Wait for the frame after the double-click: a text box opened during a
        // click on something else loses its focus at once.
        if !ui.input(|input| input.pointer.any_released()) && self.mouse.type_hz.take() == Some(i) {
            let field = Entry::id(ui, "eqh", Field::Frequency);
            self.entry.open(ui, field, true, format!("{:.0}", b.f.hz));
        }
        let field = |ui: &mut Ui, entry: &mut Entry, rect: Rect, f: Field, s: &mut Settings| {
            if let Some(v) = entry.field(ui, rect, "eqh", f, value(&b, f)) {
                let band = &mut s.bands[i];
                match f {
                    Field::Frequency => band.f.hz = v,
                    Field::Gain => band.f.gain = v,
                    _ => band.f.q = v,
                }
            }
        };
        field(ui, &mut self.entry, at(28., 3., 96.), Field::Frequency, s);
        let listen = at(132., 3., 20.);
        let (held, response) = hold_icon(ui, id("listen"), listen);
        response.on_hover_text(
            "Hold to hear only what this band works on. While holding, drag to move the band and scroll for Q.",
        );
        if held {
            self.listen = Some(i);
            let (delta, m) = ui.input(|input| (input.pointer.delta(), input.modifiers));
            a.drag(s, &[i], sr, delta, m);
            scroll(ui, s, &[i]);
        }
        if cross(ui, id("del"), at(156., 3., 16.)) {
            self.delete(s, &[i]);
            self.band_box = None;
            return;
        }
        if b.f.shape.has_gain() {
            field(ui, &mut self.entry, at(28., 22., 96.), Field::Gain, s);
        }
        if b.on && b.dynamic && b.f.shape.has_gain() {
            let now = live.get(i).copied().unwrap_or_default();
            ui.painter().text(
                pos2(r.left() + 170., r.top() + 30.5),
                Align2::RIGHT_CENTER,
                format!("{now:+.1} now"),
                mono(BAR_FONT),
                now_color(now),
            );
        }
        if let Some(edit) = list(ui, "box shape", at(4., 41., 70.), List::Shape, b) {
            edit.apply(&mut s.bands[i]);
        }
        field(ui, &mut self.entry, at(82., 41., 94.), Field::Q, s);
    }
}

/// The box's Listen: a headphones icon, `solo` while held.
fn hold_icon(ui: &Ui, id: Id, r: Rect) -> (bool, egui::Response) {
    let t = theme();
    let response = ui.interact(r, id, Sense::drag());
    let held = response.is_pointer_button_down_on();
    let color = col(if held {
        t.solo
    } else if response.hovered() {
        t.text
    } else {
        t.dim
    });
    headphones_icon(ui, r, color);
    (held, response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::eq::Shape;

    fn axes() -> Axes {
        Axes {
            rect: Rect::from_min_size(pos2(6., 30.), vec2(988., 540.)),
            range: 12.,
        }
    }

    #[test]
    fn bar_fields_follow_shape_and_dynamics() {
        use Field::*;
        let mut b = Band::default();
        assert_eq!(bar_fields(&b), [Frequency, Gain, Q]);
        b.dynamic = true;
        assert_eq!(bar_fields(&b), [Frequency, Gain, Q, Range, Attack, Release]);
        b.auto = false;
        b.spectral = true;
        assert_eq!(
            bar_fields(&b),
            [Frequency, Gain, Q, Threshold, Range, Attack, Release, Density]
        );
        assert_eq!(bar_height(&b), 52.);
        for shape in [
            Shape::LowCut,
            Shape::HighCut,
            Shape::Notch,
            Shape::BandPass,
            Shape::AllPass,
        ] {
            b.f.shape = shape;
            assert_eq!(bar_fields(&b), [Frequency, Q]);
            assert_eq!(bar_height(&b), 28.);
        }
    }

    #[test]
    fn bar_and_box_placement() {
        let a = axes();
        let b = Band::default();
        let r = bar_rect(a, &b).unwrap();
        assert_eq!(r.width(), 680.);
        assert_eq!(r.bottom(), a.rect.bottom() - 18.);
        assert_eq!(r.center().x, a.x(1000.));
        let low = Band {
            f: crate::dsp::eq::Filter { hz: 10., ..b.f },
            ..b
        };
        assert_eq!(bar_rect(a, &low).unwrap().left(), a.rect.left() + 4.);
        let narrow = Axes {
            rect: Rect::from_min_size(pos2(6., 30.), vec2(687., 400.)),
            range: 12.,
        };
        assert!(bar_rect(narrow, &b).is_none());
        let above = box_rect(a, pos2(500., 200.));
        assert_eq!(above, Rect::from_min_size(pos2(412., 126.), BOX));
        let below = box_rect(a, pos2(10., 60.));
        assert_eq!(below.min, pos2(8., 74.));
        assert_eq!(box_rect(a, pos2(994., 300.)).right(), a.rect.right() - 2.);
    }

    #[test]
    fn bar_commits_ratio_offset_or_value() {
        let mut s = Settings {
            bands: vec![Band::default(); 3],
            ..Default::default()
        };
        s.bands[1].f.hz = 2000.;
        s.bands[1].f.q = 4.;
        s.bands[1].f.gain = 3.;
        s.bands[2].f.hz = 20000.;
        let shown = s.bands[0];
        let all = [0, 1, 2];
        commit(&mut s, &all, &shown, Field::Frequency, 2000.);
        assert_eq!(
            s.bands.iter().map(|b| b.f.hz).collect::<Vec<_>>(),
            [2000., 4000., 30000.]
        );
        commit(&mut s, &all, &shown, Field::Q, 0.5);
        assert_eq!(s.bands[1].f.q, 2.);
        commit(&mut s, &all, &shown, Field::Gain, 28.);
        assert_eq!((s.bands[0].f.gain, s.bands[1].f.gain), (28., 30.));
        commit(&mut s, &[1, 2], &shown, Field::Release, 80.);
        assert_eq!((s.bands[0].release, s.bands[2].release), (50., 80.));
    }
}
