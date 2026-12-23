//! Shared RL-2A display. Geometry is in design points, with one transform
//! for hit testing, labels and segments at either aspect ratio.
use super::{
    App,
    style::{col, contrast, mono, theme, with_contrast},
};
use crate::{
    builtin::leveler::Leveler,
    device::{DeviceRef, Param},
    model::Theme,
};
use eframe::egui::{self, Align2, Color32, CursorIcon, Painter, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2, vec2};
use std::f32::consts::PI;

pub(super) fn windows(app: &mut App, ctx: &egui::Context) {
    if app.panel_ui.levelers.is_empty() {
        return;
    }
    let builder = egui::ViewportBuilder::default()
        .with_inner_size([930.0, 315.0])
        .with_min_inner_size([496.0, 168.0])
        .with_resizable(true);
    app.dirty |= app
        .panel_ui
        .levelers
        .show(ctx, &app.chans, "RL-2A".into(), builder, |ui, dev, _| {
            let rect = ui.max_rect();
            ui.painter().rect_filled(rect, 0.0, col(theme().panel));
            dashboard(ui, rect, dev)
        });
}

const GAUGE_TIPS: [&str; 4] = [
    "Peak Reduction: how hard it compresses.\nDrag up or down, Shift for fine steps, double-click to reset.",
    "Gain: how loud it comes out. It doesn't change the compression.\nDrag up or down, Shift for fine steps, double-click to reset.",
    "HF: turned up, it reacts more to harsh highs and less to the lows and mids. At 0 it hears everything.\nDrag up or down.",
    "Mix: turn it down to blend in the sound without compression.\nDrag up or down.",
];
const PICKS: [(&str, &str); 5] = [
    ("GR", "Meter: how much it's turning the sound down"),
    ("+10", "Meter: output level, for loud signals (0 VU = -6 dBFS)"),
    ("+4", "Meter: output level (0 VU = -12 dBFS)"),
    ("COMP", "Compress: the gentler of the two"),
    ("LIMIT", "Limit: holds peaks back harder"),
];

struct Layout {
    area: Rect,
    scale: f32,
    wide: bool,
}

impl Layout {
    fn new(rect: Rect) -> Self {
        let wide = rect.width() > 4.0 * rect.height();
        let size = if wide { vec2(420.0, 84.0) } else { vec2(620.0, 210.0) };
        let scale = (rect.width() / size.x).min(rect.height() / size.y);
        Self {
            area: Rect::from_center_size(rect.center(), size * scale),
            scale,
            wide,
        }
    }

    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.area.min + vec2(x, y) * self.scale
    }

    fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(self.at(x, y), vec2(w, h) * self.scale)
    }

    fn gauge(&self, i: usize) -> Rect {
        match (i, self.wide) {
            (0 | 1, true) => Rect::from_center_size(
                self.at(if i == 0 { 374.0 } else { 46.0 }, 45.0),
                Vec2::splat(160.0 * 0.48 * self.scale),
            ),
            (0 | 1, false) => Rect::from_center_size(
                self.at(if i == 0 { 514.0 } else { 106.0 }, 104.0),
                Vec2::splat(160.0 * self.scale),
            ),
            (_, true) => self.rect(if i == 2 { 96.0 } else { 214.0 }, 63.0, 110.0, 14.0),
            (_, false) => self.rect(if i == 2 { 207.0 } else { 316.0 }, 170.0, 98.0, 28.0),
        }
    }

    fn button(&self, i: usize) -> Rect {
        if self.wide {
            self.rect(
                [96.0, 124.0, 152.0, 252.0, 289.0][i],
                43.0,
                if i < 3 { 26.0 } else { 35.0 },
                14.0,
            )
        } else {
            self.rect(
                [218.0, 249.0, 280.0, 319.0, 362.0][i],
                138.0,
                if i < 3 { 29.0 } else { 41.0 },
                18.0,
            )
        }
    }
}

fn angle(percent: f32) -> f32 {
    (0.75 + percent * 0.015) * PI
}

fn drag(value: f32, dy: f32, shift: bool) -> f32 {
    let travel = if shift { 1200.0 } else { 240.0 };
    (value - 100.0 * dy / travel).clamp(0.0, 100.0)
}

fn meter_db(mode: usize, (gr, output): (f32, f32)) -> f32 {
    let db = match mode {
        0 => gr,
        1 => 20.0 * output.log10() + 6.0,
        _ => 20.0 * output.log10() + 12.0,
    };
    if db.is_nan() {
        -99.9
    } else if db.abs() < 0.05 {
        0.0
    } else {
        db.clamp(-99.9, 99.9)
    }
}

fn meter_position(mode: usize, db: f32) -> f32 {
    if mode == 0 {
        (1.0 + db / 20.0).clamp(0.0, 1.0)
    } else {
        // VU scale marks are spaced by linear amplitude, with full scale at +3.
        ((10.0_f32.powf(db / 20.0) - 0.07) / 1.34254).clamp(0.0, 1.0)
    }
}

struct Display {
    p: Painter,
    layout: Layout,
    t: Theme,
}

impl Display {
    fn label(&self, at: Pos2, text: &str, size: f32, color: [u8; 3]) {
        if size >= 5.5 {
            self.p.text(at, Align2::CENTER_CENTER, text, mono(size), col(color));
        }
    }

    fn segment(&self, points: [Pos2; 4], lit: bool, warning: bool) {
        let fill = if !lit {
            unlit(&self.t)
        } else if warning {
            col(self.t.orange)
        } else {
            col(self.t.cyan)
        };
        self.p.add(Shape::convex_polygon(points.to_vec(), fill, Stroke::NONE));
    }

    /// Digits read on the field at 4.5:1, in the hue asked for.
    fn digit_color(&self, color: [u8; 3]) -> Color32 {
        col(with_contrast(color, self.t.field, 4.5))
    }

    fn round(&self, rect: Rect, value: f32, label: &str, active: bool) {
        let centre = rect.center();
        let k = if self.layout.wide { 0.48 } else { 1.0 };
        let scale = k * self.layout.scale;
        let point = |v, r| centre + Vec2::angled(angle(v)) * (r * scale);
        for i in 0..40 {
            let a = (i as f32 + 0.14) * 2.5;
            let b = (i as f32 + 0.86) * 2.5;
            let inner = if i % 8 == 0 || i == 39 { 60.0 } else { 64.0 };
            self.segment(
                [point(a, inner), point(a, 76.0), point(b, 76.0), point(b, inner)],
                i as f32 * 2.5 < value,
                i >= 32,
            );
        }
        if scale > 0.7 {
            for v in (0..=100).step_by(20) {
                self.label(point(v as f32, 50.0), &v.to_string(), 8.0 * scale, self.t.dim);
            }
        }
        let color = if active { self.t.text } else { self.t.cyan };
        digits(
            &self.p,
            centre - vec2(0.0, 2.0) * scale,
            &format!("{value:.0}"),
            30.0 * scale,
            self.digit_color(color),
        );
        let size = if self.layout.wide { 8.0 } else { 11.0 };
        self.label(
            centre + vec2(0.0, (k + 62.0) * scale),
            label,
            size * self.layout.scale,
            self.t.text,
        );
    }

    fn bar(&self, rect: Rect, value: f32, label: &str, active: bool) {
        let scale = self.layout.scale;
        let small = self.layout.wide;
        let width = if small { 25.0 } else { 30.0 } * scale;
        let color = if active { self.t.cyan } else { self.t.text };
        self.label(
            rect.left_center() + vec2(width * 0.45, 0.0),
            label,
            if small { 9.0 } else { 12.0 } * scale,
            color,
        );
        let step = (rect.width() - width) / 20.0;
        for i in 0..20 {
            let centre = rect.left_center() + vec2(width + (i as f32 + 0.5) * step, 0.0);
            let block = Rect::from_center_size(centre, vec2(step * 0.72, rect.height() * 0.72));
            self.p.rect_filled(
                block,
                0.0,
                if i as f32 * 5.0 < value {
                    col(self.t.cyan)
                } else {
                    unlit(&self.t)
                },
            );
        }
    }

    fn meter(&self, mode: usize, db: f32) {
        let layout = &self.layout;
        let s = layout.scale;
        let (x, width, base, rise, height) = if layout.wide {
            (96.0, 228.0, 30.0, 8.0, 14.3)
        } else {
            (212.0, 196.0, 80.0, 28.0, 33.8)
        };
        let position = meter_position(mode, db);
        let top = |t: f32| layout.at(x + t * width, base - height - rise * (1.25 * t).min(1.0).sqrt());
        for i in 0..36 {
            let a = (i as f32 + 0.1) / 36.0;
            let b = (i as f32 + 0.86) / 36.0;
            let lit = if mode == 0 { b > position } else { a < position };
            let warn = if mode == 0 { a < 0.2 } else { b > meter_position(1, 0.0) };
            self.segment(
                [
                    top(a),
                    top(b),
                    layout.at(x + b * width, base),
                    layout.at(x + a * width, base),
                ],
                lit,
                warn,
            );
        }
        let marks: &[(f32, &str)] = if mode == 0 {
            &[(0.0219, "20"), (0.25, "15"), (0.5, "10"), (0.75, "5"), (1.0, "0")]
        } else {
            &[
                (0.0219, "20"),
                (0.183, "10"),
                (0.2803, "7"),
                (0.3664, "5"),
                (0.4749, "3"),
                (0.6115, "1"),
                (0.693, "0"),
                (1.0, "+3"),
            ]
        };
        for &(t, text) in marks {
            self.label(layout.at(x + t * width, base + 6.0), text, 8.0 * s, self.t.dim);
        }
        let (centre, h) = if layout.wide {
            (layout.at(214.0, 50.0), 13.0)
        } else {
            self.label(layout.at(233.0, 21.0), "RL-2A", 12.0 * s, self.t.text);
            for i in 0..3 {
                let y = 17.0 + i as f32 * 3.4;
                self.p.line_segment(
                    [layout.at(272.0, y), layout.at(304.0 - 6.0 * i as f32, y)],
                    Stroke::new(s, col(self.t.off)),
                );
            }
            self.label(
                layout.at(365.0, 106.0),
                if mode == 0 { "REDUCTION" } else { "OUTPUT" },
                9.0 * s,
                self.t.dim,
            );
            self.label(layout.at(365.0, 119.0), "VU", 10.0 * s, self.t.text);
            (layout.at(274.0, 111.0), 24.0)
        };
        digits(
            &self.p,
            centre,
            &format!("{db:.1}"),
            h * s,
            self.digit_color(self.t.text),
        );
    }

    fn pick(&self, ui: &mut Ui, id: egui::Id, i: usize, param: &Param, value: usize) -> bool {
        let (label, tip) = PICKS[i];
        let rect = self.layout.button(i);
        let response = ui
            .interact(rect, id.with(("pick", i)), Sense::click())
            .on_hover_text(tip);
        let clicked = response.clicked();
        if clicked {
            param.set(value as f32);
        }
        let selected = param.get().round() as usize == value;
        let fill = if selected {
            self.t.cyan
        } else if response.hovered() {
            self.t.off
        } else {
            self.t.panel
        };
        self.p.rect_filled(rect, 2.0, col(fill));
        self.label(
            rect.center(),
            label,
            if self.layout.wide { 9.0 } else { 10.0 } * self.layout.scale,
            if selected { self.t.field } else { self.t.text },
        );
        clicked
    }
}

/// Contrast of unlit segments and blocks against the field: low enough to stay in the
/// background, high enough to show the scale. The built-in themes' `off` lies inside it.
pub(super) const UNLIT: std::ops::RangeInclusive<f32> = 1.5..=3.0;

/// The colour of an unlit segment: the theme's `off`, moved into [`UNLIT`] against the
/// field when a theme puts it outside.
pub(super) fn unlit(t: &Theme) -> Color32 {
    let ratio = contrast(col(t.off), col(t.field));
    if ratio < *UNLIT.start() {
        col(with_contrast(t.off, t.field, *UNLIT.start()))
    } else if ratio > *UNLIT.end() {
        // A tenth of the way towards the field at a time, until it is subdued enough.
        let mut c = col(t.off);
        while contrast(c, col(t.field)) > *UNLIT.end() {
            c = c.lerp_to_gamma(col(t.field), 0.1);
        }
        c
    } else {
        col(t.off)
    }
}

/// Height under which seven-segment digits merge: at 18 pt a stroke is 1.8 pt and the
/// counters of "0" and "8" stay about 6 pt wide. Below it, digits use the ordinary font.
pub(super) const SEGMENT_MIN_H: f32 = 18.0;

/// Height of a digit in the ordinary font, as a share of its size (see `style::fonts`).
const DIGIT_EM: f32 = 0.75;

// Seven strokes in clockwise order from the top, then the middle bar.
fn digits(p: &Painter, centre: Pos2, text: &str, h: f32, color: Color32) {
    if h < SEGMENT_MIN_H {
        p.text(centre, Align2::CENTER_CENTER, text, mono(h / DIGIT_EM), color);
        return;
    }
    const MASKS: [u8; 10] = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f];
    let segments = [
        [(0.08, 0.0), (0.46, 0.0)],
        [(0.54, 0.08), (0.54, 0.42)],
        [(0.54, 0.58), (0.54, 0.92)],
        [(0.46, 1.0), (0.08, 1.0)],
        [(0.0, 0.92), (0.0, 0.58)],
        [(0.0, 0.42), (0.0, 0.08)],
        [(0.08, 0.5), (0.46, 0.5)],
    ];
    let advance = |c| if c == b'.' { 0.25 } else { 0.76 };
    let width = text.bytes().map(advance).sum::<f32>() - 0.22;
    let mut origin = centre - vec2(width, 1.0) * (h * 0.5);
    for c in text.bytes() {
        if c == b'.' {
            p.circle_filled(origin + vec2(0.0, h * 0.98), 0.065 * h, color);
        } else {
            let mask = match c {
                b'-' => 0x40,
                b'0'..=b'9' => MASKS[(c - b'0') as usize],
                _ => continue,
            };
            for (i, pair) in segments.iter().enumerate() {
                if mask & (1 << i) != 0 {
                    p.line_segment(pair.map(|(x, y)| origin + vec2(x, y) * h), Stroke::new(0.1 * h, color));
                }
            }
        }
        origin.x += advance(c) * h;
    }
}

pub(super) fn dashboard(ui: &mut Ui, rect: Rect, dev: &DeviceRef) -> bool {
    let Some(leveler) = dev.imp.as_any().downcast_ref::<Leveler>() else {
        return false;
    };
    let [peak, gain, hf, mix, limit, meter] = dev.imp.params() else {
        return false;
    };
    if !rect.is_positive() {
        return false;
    }
    let d = Display {
        p: ui.painter_at(rect),
        layout: Layout::new(rect),
        t: theme(),
    };
    let id = ui.scope_id().with(std::sync::Arc::as_ptr(dev));
    let radius = if d.layout.wide { 6.0 } else { 12.0 } * d.layout.scale;
    d.p.rect_filled(d.layout.area, radius, col(d.t.field));
    let mut changed = false;
    let peak_label = if d.layout.wide { "PEAK" } else { "PEAK REDUCTION" };
    for (i, (param, label)) in [(peak, peak_label), (gain, "GAIN"), (hf, "HF"), (mix, "MIX")]
        .into_iter()
        .enumerate()
    {
        let area = d.layout.gauge(i);
        let response = ui
            .interact(area, id.with(("gauge", i)), Sense::click_and_drag())
            .on_hover_cursor(CursorIcon::ResizeVertical)
            .on_hover_text(GAUGE_TIPS[i]);
        let old = param.get();
        if response.double_clicked() {
            param.set(param.default);
        } else if response.dragged() {
            let dy = response.drag_delta().y * ui.ctx().zoom_factor();
            param.set(drag(old, dy, ui.input(|i| i.modifiers.shift)));
        }
        let value = param.get();
        changed |= value != old;
        let active = response.hovered() || response.dragged();
        if i < 2 {
            d.round(area, value, label, active);
        } else {
            d.bar(area, value, label, active);
        }
    }
    for i in 0..3 {
        changed |= d.pick(ui, id, i, meter, i);
    }
    for i in 0..2 {
        changed |= d.pick(ui, id, 3 + i, limit, i);
    }
    let mode = meter.get().round() as usize;
    d.meter(mode, meter_db(mode, leveler.meters()));
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        device,
        model::{BUILTIN_2A, PluginDesc},
    };
    use egui::{Event, pos2};

    #[test]
    fn angle_and_vertical_travel() {
        for (value, degrees) in [
            (0.0, 135.0),
            (20.0, 189.0),
            (50.0, 270.0),
            (80.0, 351.0),
            (100.0, 405.0),
        ] {
            let theta = angle(value);
            assert!((theta.to_degrees() - degrees).abs() < 0.0001);
            let unit = Vec2::angled(theta);
            let fraction = (unit.angle() - angle(0.0)).rem_euclid(2.0 * PI) / (1.5 * PI);
            assert!((100.0 * fraction - value).abs() < 0.0001);
            for (shift, distance) in [(false, 240.0), (true, 1200.0)] {
                let dy = -distance * value / 100.0;
                assert_eq!(drag(0.0, dy, shift), value);
                assert_eq!(drag(value, -dy, shift), 0.0);
            }
        }
        assert_eq!(drag(20.0, -240.0, true), 40.0);
        assert_eq!(drag(80.0, -240.0, false), 100.0);
        assert_eq!(drag(20.0, 240.0, false), 0.0);
    }

    #[test]
    fn layouts_fit_and_have_disjoint_targets() {
        for (w, h, wide) in [
            (620.0, 210.0, false),
            (930.0, 315.0, false),
            (496.0, 168.0, false),
            (420.0, 84.0, true),
            (420.0, 75.0, true),
            (840.0, 210.0, false),
        ] {
            let rect = Rect::from_min_size(pos2(12.0, 16.0), vec2(w, h));
            let layout = Layout::new(rect);
            assert_eq!(layout.wide, wide);
            assert_eq!(layout.area.center(), rect.center());
            let targets: Vec<_> = (0..4)
                .map(|i| layout.gauge(i))
                .chain((0..5).map(|i| layout.button(i)))
                .collect();
            for (i, target) in targets.iter().enumerate() {
                assert!(rect.contains_rect(*target));
                assert!(targets[..i].iter().all(|other| !target.intersects(*other)));
            }
        }
    }

    #[test]
    fn meter_modes_and_scale() {
        assert_eq!(meter_db(0, (-0.049, 0.0)), 0.0);
        assert_eq!(meter_db(0, (-120.0, 0.0)), -99.9);
        assert_eq!(meter_db(1, (0.0, 0.0)), -99.9);
        assert_eq!(meter_db(2, (0.0, f32::NAN)), -99.9);
        assert_eq!(meter_db(1, (0.0, 10.0_f32.powf(-0.3))), 0.0);
        assert_eq!(meter_db(2, (0.0, 10.0_f32.powf(-0.6))), 0.0);
        for (db, expected) in [(-40.0, 0.0), (-20.0, 0.0), (-10.0, 0.5), (0.0, 1.0)] {
            assert_eq!(meter_position(0, db), expected);
        }
        for (db, pos) in [(-20.0, 0.0219), (-10.0, 0.183), (-3.0, 0.4749), (3.0, 1.0)] {
            assert!((meter_position(1, db) - pos).abs() < 0.001);
        }
    }

    #[test]
    fn headless_drag_reset_and_selector() {
        for size in [vec2(420.0, 84.0), vec2(930.0, 315.0)] {
            let ctx = egui::Context::default();
            let dev = device::load(&PluginDesc::builtin(BUILTIN_2A, "RL-2A"), 48000.0, 128).unwrap();
            let rect = Rect::from_min_size(pos2(40.0, 80.0), size);
            let layout = Layout::new(rect);
            let mut t = 0.0;
            let mut frame = |events| {
                t += 0.025;
                let input = egui::RawInput {
                    time: Some(t),
                    events,
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 600.0))),
                    ..Default::default()
                };
                let mut changed = false;
                ctx.run_ui(input, |ui| changed |= dashboard(ui, rect, &dev))
                    .textures_delta
                    .clear();
                changed
            };
            let press = |pos, pressed| Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: Default::default(),
            };
            let centre = layout.gauge(1).center();
            let up = centre - vec2(0.0, 24.0);
            frame(vec![]);
            frame(vec![Event::PointerMoved(centre)]);
            frame(vec![press(centre, true)]);
            assert!(frame(vec![Event::PointerMoved(up)]));
            frame(vec![press(up, false)]);
            assert_eq!(dev.imp.params()[1].get(), 40.0);
            frame(vec![Event::PointerMoved(centre)]);
            for _ in 0..2 {
                frame(vec![press(centre, true)]);
                frame(vec![press(centre, false)]);
            }
            assert_eq!(dev.imp.params()[1].get(), 30.0);
            let plus4 = layout.button(2).center();
            frame(vec![Event::PointerMoved(plus4)]);
            frame(vec![press(plus4, true)]);
            assert!(frame(vec![press(plus4, false)]));
            assert_eq!(dev.imp.params()[5].get(), 2.0);
        }
    }

    /// What `digits` draws for "-4.1" at `h` points: its texts (with their font size) and
    /// the widths of its segment strokes.
    fn drawn_digits(h: f32) -> (Vec<(String, f32)>, Vec<f32>) {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            digits(ui.painter(), pos2(200.0, 200.0), "-4.1", h, Color32::WHITE);
        });
        out.textures_delta.clear();
        let mut texts = Vec::new();
        let mut strokes = Vec::new();
        for c in out.shapes {
            match c.shape {
                Shape::Text(t) => {
                    texts.push((t.galley.text().to_owned(), t.galley.job.sections[0].format.font_id.size))
                }
                Shape::LineSegment { stroke, .. } => strokes.push(stroke.width),
                _ => {}
            }
        }
        (texts, strokes)
    }

    #[test]
    fn short_digits_use_the_ordinary_font_and_tall_ones_stay_whole() {
        for h in [6.0, 10.0, 14.4, SEGMENT_MIN_H - 0.1] {
            let (texts, strokes) = drawn_digits(h);
            assert!(strokes.is_empty(), "{h}: segments drawn too short");
            assert_eq!(texts.len(), 1, "{h}");
            assert_eq!(texts[0].0, "-4.1");
            // The text's digits are as tall as the segments would have been.
            assert!((texts[0].1 * DIGIT_EM - h).abs() < 0.01, "{h}: {texts:?}");
        }
        for h in [SEGMENT_MIN_H, 30.0] {
            let (texts, strokes) = drawn_digits(h);
            assert!(texts.is_empty(), "{h}");
            // "-" is one stroke, "4" four and "1" two.
            assert_eq!(strokes.len(), 7, "{h}");
            assert!(strokes.iter().all(|w| *w >= 1.8), "{h}: {strokes:?}");
        }
    }

    #[test]
    fn unlit_segments_are_subdued_but_visible() {
        use crate::ui::style::{PRESETS, contrast};
        let on_field = |t: &Theme, c: Color32| contrast(c, col(t.field));
        for (name, t) in PRESETS {
            let ratio = on_field(&t, unlit(&t));
            assert!(UNLIT.contains(&ratio), "{name}: unlit at {ratio:.2}:1");
            // The built-in themes are drawn as they are.
            assert_eq!(unlit(&t), col(t.off), "{name}");
            // Lit segments stand out more than unlit ones, and digits read at 4.5:1.
            assert!(on_field(&t, col(t.cyan)) > ratio, "{name}");
            for c in [t.cyan, t.text] {
                let digit = col(with_contrast(c, t.field, 4.5));
                assert!(on_field(&t, digit) >= 4.5, "{name}: digits in {c:?}");
            }
        }
        // A theme whose `off` vanishes on its field, or glares on it, is brought into range.
        for off in [[14, 14, 16], [250, 250, 250], [120, 120, 130]] {
            let t = Theme {
                off,
                ..Theme::CLASSIC_DARK
            };
            let ratio = on_field(&t, unlit(&t));
            assert!(UNLIT.contains(&ratio), "{off:?}: {ratio:.2}:1");
        }
    }
}
