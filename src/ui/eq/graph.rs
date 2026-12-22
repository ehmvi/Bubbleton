use super::{Axes, Editor, band_color};
use crate::{
    builtin::eq::Eq,
    dsp::eq::{Place, Response, Settings},
    model::{EqAnalyzer, Theme},
    ui::style::{col, col_a, mono, theme},
};
use eframe::egui::{Align2, Color32, Mesh, Painter, Pos2, Rect, Rgba, Shape, Stroke, Ui, pos2, vec2};

pub(super) fn contrast(a: Color32, b: Color32) -> f32 {
    let luminance = |c| {
        let c = Rgba::from(c);
        0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b()
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

pub(super) fn ink(t: &Theme, bg: Color32) -> Color32 {
    if contrast(col(t.text), bg) > contrast(col(t.field), bg) {
        col(t.text)
    } else {
        col(t.field)
    }
}

pub(super) fn fill(p: &Painter, line: &[Pos2], base: f32, color: Color32) {
    // Triangle strips cover non-convex curves on either side of the baseline.
    let mut mesh = Mesh::default();
    for (i, &point) in line.iter().enumerate() {
        mesh.colored_vertex(point, color);
        mesh.colored_vertex(pos2(point.x, base), color);
        let j = 2 * i as u32;
        if j > 0 {
            mesh.add_triangle(j - 2, j - 1, j);
            mesh.add_triangle(j - 1, j, j + 1);
        }
    }
    p.add(Shape::mesh(mesh));
}

impl Axes {
    pub(super) fn db(self, y: f32) -> f64 {
        ((self.rect.center().y - y) / (0.45 * self.rect.height())) as f64 * self.range
    }

    pub(super) fn pick(self, s: &Settings, pointer: Pos2) -> Option<usize> {
        s.bands
            .iter()
            .position(|b| self.handle(b, s.scale).distance(pointer) < 9.)
    }

    fn grid(self, p: &Painter, sr: f64) {
        let t = theme();
        let r = self.rect;
        p.rect_filled(r, 2., col(t.field));
        for f in [20, 50, 100, 200, 500, 1000, 2000, 5000, 10000, 20000] {
            let x = self.x(f as f64);
            p.vline(x, r.y_range(), Stroke::new(1., col_a(t.dim, 64)));
            let label = if f >= 1000 {
                format!("{}k", f / 1000)
            } else {
                f.to_string()
            };
            p.text(
                pos2(x + 3., r.bottom() - 3.),
                Align2::LEFT_BOTTOM,
                label,
                mono(9.),
                col(t.dim),
            );
        }
        if sr < 60000. {
            p.rect_filled(
                Rect::from_min_max(pos2(self.x(sr / 2.), r.top()), r.max),
                0.,
                col_a(t.win_bg, 153),
            );
        }
        let range = self.range as i32;
        let step = match range {
            3 => 1,
            6 => 2,
            12 => 3,
            _ => 10,
        };
        for g in (-range..=range).step_by(step) {
            let y = self.y(g as f64);
            p.hline(
                r.x_range(),
                y,
                Stroke::new(1., col_a(t.dim, if g == 0 { 153 } else { 64 })),
            );
            p.text(
                pos2(r.right() - 4., y - 1.),
                Align2::RIGHT_BOTTOM,
                format!("{g:+}"),
                mono(9.),
                col(t.dim),
            );
        }
    }

    fn curves(self, p: &Painter, s: &Settings, hz: &[f64], live: &[f32], highlight: impl Fn(usize) -> bool) {
        let t = theme();
        let mut sum = vec![s.output; hz.len()];
        let point = |i: usize, db: f64| {
            pos2(
                self.rect.left() + 2. * i as f32,
                self.y(db).clamp(self.rect.top(), self.rect.bottom()),
            )
        };
        let mut lines = Vec::new();
        for (i, b) in s.bands.iter().enumerate().filter(|(_, b)| b.on) {
            let color = band_color(&t, i);
            let weight = if b.place == Place::Stereo { 1. } else { 0.5 };
            let response = Response::band(b, s.scale, live.get(i).copied().unwrap_or_default() as f64);
            let line: Vec<_> = hz
                .iter()
                .enumerate()
                .map(|(j, &f)| {
                    let db = response.db(f);
                    sum[j] += weight * db;
                    point(j, db)
                })
                .collect();
            let stroke = if highlight(i) {
                fill(p, &line, self.y(0.), color.gamma_multiply(0.18));
                if b.is_dynamic() {
                    let extreme = Response::extreme(b, s.scale);
                    let edge: Vec<_> = hz.iter().enumerate().map(|(j, &f)| point(j, extreme.db(f))).collect();
                    p.extend(Shape::dashed_line(&edge, Stroke::new(1., color), 4., 3.));
                }
                Stroke::new(1.5, color.gamma_multiply(0.9))
            } else {
                Stroke::new(1., color.gamma_multiply(0.45))
            };
            lines.push(Shape::line(line, stroke));
        }
        p.extend(lines);
        let line = sum.into_iter().enumerate().map(|(j, db)| point(j, db)).collect();
        p.add(Shape::line(line, Stroke::new(2., col(t.text))));
    }

    fn handles(self, p: &Painter, s: &Settings, selected: &[usize]) {
        let t = theme();
        for (i, b) in s.bands.iter().enumerate() {
            let center = self.handle(b, s.scale);
            let color = if b.on { band_color(&t, i) } else { col(t.off) };
            p.circle_filled(center, 7., color);
            if selected.contains(&i) {
                p.circle_stroke(center, 9., Stroke::new(1.5, col(t.text)));
            }
            if b.is_dynamic() {
                p.circle_stroke(center, 11., Stroke::new(1., color.gamma_multiply(0.7)));
            }
            p.text(
                center,
                Align2::CENTER_CENTER,
                i + 1,
                mono(if i >= 99 { 7. } else { 9. }),
                ink(&t, color),
            );
            if b.place != Place::Stereo {
                p.text(
                    center + vec2(9., -9.),
                    Align2::LEFT_BOTTOM,
                    &format!("{:?}", b.place)[..1],
                    mono(9.),
                    col(t.text),
                );
            }
        }
    }
}

/// Screen height of an analyser level: 0 dBFS at the top, −range at the bottom.
pub(super) fn spectrum_y(rect: Rect, db: f32, range: f32) -> f32 {
    rect.top() + rect.height() * (-db / range).clamp(0., 1.)
}

impl Axes {
    fn spectrum(self, p: &Painter, shown: &[f32], peaks: &[f32], range: f32) {
        let t = theme();
        let r = self.rect;
        let line = |values: &[f32]| -> Vec<Pos2> {
            values
                .iter()
                .enumerate()
                .map(|(i, &db)| pos2(r.left() + 2. * i as f32, spectrum_y(r, db, range)))
                .collect()
        };
        if !shown.is_empty() {
            let curve = line(shown);
            fill(p, &curve, r.bottom(), col_a(t.teal, 89));
            p.add(Shape::line(curve, Stroke::new(1., col(t.teal))));
        }
        if !peaks.is_empty() {
            p.add(Shape::line(line(peaks), Stroke::new(1., col_a(t.text, 178))));
        }
    }
}

impl Editor {
    pub(super) fn graph(&mut self, ui: &mut Ui, rect: Rect, s: &mut Settings, eq: &Eq, prefs: &EqAnalyzer, dt: f32) {
        let a = Axes {
            rect,
            range: self.range as f64,
        };
        let sr = eq.sample_rate();
        let p = ui.painter_at(rect);
        // Handles under last frame's bar or box, or under a popup, cannot be reached.
        let layer = ui.layer_id();
        let covered = |pt: Pos2| {
            self.bar.is_some_and(|r| r.contains(pt))
                || self.band_box.is_some_and(|(_, r)| r.contains(pt))
                || ui.ctx().layer_id_at(pt).is_some_and(|l| l != layer)
        };
        let hover = ui
            .input(|i| i.pointer.hover_pos())
            .filter(|&pt| !covered(pt))
            .and_then(|pt| a.pick(s, pt));
        let hz: Vec<_> = (0..=(rect.width() / 2.) as usize)
            .map(|i| a.hz(rect.left() + 2. * i as f32))
            .collect();
        let live = eq.measurements().live_gains();
        a.grid(&p, sr);
        self.analyzer.resolution = prefs.res;
        self.analyzer.speed = prefs.speed;
        self.analyzer.tilt = prefs.tilt;
        let shown = self.analyzer.update(eq.measurements(), sr, &hz, dt).to_vec();
        a.spectrum(&p, &shown, self.analyzer.peaks(), prefs.range);
        a.curves(&p, s, &hz, &live, |i| self.selection.contains(&i) || hover == Some(i));
        self.mouse(ui, a, s, sr, hover);
        // The menu's Delete may have moved later bands down.
        let hover = hover.filter(|_| !self.removed);
        a.handles(&p, s, &self.selection);
        self.choose_box(ui, a, s, hover);
        self.band_bar(ui, a, s, &live);
        self.band_box(ui, a, s, &live, sr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::eq::Band;

    fn axes() -> Axes {
        Axes {
            rect: Rect::from_min_size(pos2(6., 30.), vec2(1000., 500.)),
            range: 12.,
        }
    }

    #[test]
    fn projections_round_trip_and_handles_stay_inside() {
        let a = axes();
        assert_eq!((a.x(10.), a.x(30000.)), (6., 1006.));
        assert_eq!((a.hz(0.), a.hz(1400.)), (10., 30000.));
        for f in [10., 20., 500., 1000., 13000., 30000.] {
            assert!((a.hz(a.x(f)) / f - 1.).abs() < 1e-6);
        }
        assert_eq!((a.y(12.), a.y(-12.)), (55., 505.));
        for db in [-12., 0., 3., 7., 12.] {
            assert!((a.db(a.y(db)) - db).abs() < 1e-5);
        }
        let mut b = Band::default();
        b.f.gain = 20.;
        assert_eq!(a.handle(&b, 100.).y, 38.);
        assert_eq!(a.handle(&b, 50.).y, a.y(10.));
    }

    #[test]
    fn first_handle_strictly_inside_nine_points_wins() {
        let a = axes();
        let s = Settings {
            bands: vec![Band::default(); 2],
            ..Default::default()
        };
        let pt = a.handle(&s.bands[0], 100.);
        assert_eq!(a.pick(&s, pt + vec2(8.99, 0.)), Some(0));
        assert_eq!(a.pick(&s, pt + vec2(9., 0.)), None);
        assert_eq!(a.pick(&s, pt + vec2(7., 7.)), None);
    }

    #[test]
    fn theme_hues_and_handle_ink_contrast() {
        for t in [Theme::CLASSIC_LIGHT, Theme::CLASSIC_DARK] {
            for i in 0..13 {
                let c = band_color(&t, i);
                assert_eq!(c, band_color(&t, i + 13));
                for j in 0..i {
                    assert_ne!(c, band_color(&t, j));
                }
                assert!(contrast(c, col(t.field)) >= 4.5, "{i}: {c:?}");
                assert!(contrast(c, col(t.panel)) >= 3.);
                assert!(contrast(c, ink(&t, c)) >= 3.);
            }
        }
    }
}
