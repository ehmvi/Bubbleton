use super::{Axes, Editor, band_color, spectrum_color};
use crate::{
    builtin::eq::Eq,
    dsp::eq::{Place, Response, Settings},
    model::{EqAnalyzer, Theme},
    ui::style::{col, col_a, contrast, mono, theme},
};
use eframe::egui::{Align2, Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke, Ui, pos2, vec2};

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

/// Text size of the band numbers on the handles.
const HANDLE_FONT: f32 = 9.;

/// Radius of band `i`'s handle disc: 7 pt, grown so its number fits inside at the one text
/// size with a point to spare, "100" included.
pub(super) fn handle_radius(i: usize) -> f32 {
    let digits = (i + 1).to_string().len() as f32;
    let (half_w, half_h) = (digits * HANDLE_FONT * 0.61 / 2., HANDLE_FONT * 0.36);
    (half_w.hypot(half_h) + 1.).max(7.)
}

impl Axes {
    pub(super) fn db(self, y: f32) -> f64 {
        ((self.rect.center().y - y) / (0.45 * self.rect.height())) as f64 * self.range
    }

    pub(super) fn pick(self, s: &Settings, pointer: Pos2) -> Option<usize> {
        s.bands
            .iter()
            .enumerate()
            .position(|(i, b)| self.handle(b, s.scale).distance(pointer) < handle_radius(i) + 2.)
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
        // Nyquist is a dashed line: a shade above it covered the dB labels' strip with a colour
        // of its own, which stood out in light themes. The strip keeps the graph's background.
        if sr < 60000. {
            let x = self.x(sr / 2.);
            p.extend(Shape::dashed_line(
                &[pos2(x, r.top()), pos2(x, r.bottom())],
                Stroke::new(1., col_a(t.dim, 128)),
                4.,
                4.,
            ));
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
            let r = handle_radius(i);
            p.circle_filled(center, r, color);
            if selected.contains(&i) {
                p.circle_stroke(center, r + 2., Stroke::new(1.5, col(t.text)));
            }
            if b.is_dynamic() {
                p.circle_stroke(center, r + 4., Stroke::new(1., color.gamma_multiply(0.7)));
            }
            p.text(center, Align2::CENTER_CENTER, i + 1, mono(HANDLE_FONT), ink(&t, color));
            if b.place != Place::Stereo {
                p.text(
                    center + vec2(r + 2., -r - 2.),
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
            let c = spectrum_color(&t);
            fill(p, &curve, r.bottom(), col_a(c, 89));
            p.add(Shape::line(curve, Stroke::new(1., col(c))));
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

    /// CIELAB (D65) of an sRGB colour.
    fn lab(c: Color32) -> [f64; 3] {
        let lin = |v: u8| f64::from(eframe::egui::ecolor::linear_f32_from_gamma_u8(v));
        let (r, g, b) = (lin(c.r()), lin(c.g()), lin(c.b()));
        let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
        let f = |t: f64| if t > 0.008856 { t.cbrt() } else { 7.787 * t + 16. / 116. };
        [116. * f(y) - 16., 500. * (f(x) - f(y)), 200. * (f(y) - f(z))]
    }

    /// CIEDE2000 colour difference: about 1 is the smallest a viewer notices side by
    /// side; small discs and thin curves need far more.
    fn de2000([l1, a1, b1]: [f64; 3], [l2, a2, b2]: [f64; 3]) -> f64 {
        let hue = |b: f64, a: f64| b.atan2(a).to_degrees().rem_euclid(360.);
        let g7 = |c: f64| (c.powi(7) / (c.powi(7) + 25f64.powi(7))).sqrt();
        let cm = ((a1 * a1 + b1 * b1).sqrt() + (a2 * a2 + b2 * b2).sqrt()) / 2.;
        let g = 0.5 * (1. - g7(cm));
        let (a1, a2) = (a1 * (1. + g), a2 * (1. + g));
        let (c1, c2) = ((a1 * a1 + b1 * b1).sqrt(), (a2 * a2 + b2 * b2).sqrt());
        let (h1, h2) = (hue(b1, a1), hue(b2, a2));
        let both = c1 * c2 != 0.;
        let mut dh = h2 - h1;
        if both && dh > 180. {
            dh -= 360.;
        } else if both && dh < -180. {
            dh += 360.;
        }
        let dhh = 2. * (c1 * c2).sqrt() * (dh.to_radians() / 2.).sin();
        let (lm, cmp) = ((l1 + l2) / 2., (c1 + c2) / 2.);
        let mut hm = h1 + h2;
        if both {
            if (h1 - h2).abs() > 180. {
                hm += if h1 + h2 < 360. { 360. } else { -360. };
            }
            hm /= 2.;
        }
        let t = 1. - 0.17 * (hm - 30.).to_radians().cos()
            + 0.24 * (2. * hm).to_radians().cos()
            + 0.32 * (3. * hm + 6.).to_radians().cos()
            - 0.20 * (4. * hm - 63.).to_radians().cos();
        let dt = 30. * (-((hm - 275.) / 25.).powi(2)).exp();
        let sl = 1. + 0.015 * (lm - 50.).powi(2) / (20. + (lm - 50.).powi(2)).sqrt();
        let (sc, sh) = (1. + 0.045 * cmp, 1. + 0.015 * cmp * t);
        let rt = -(2. * dt.to_radians()).sin() * 2. * g7(cmp);
        let (dl, dc, dh) = ((l2 - l1) / sl, (c2 - c1) / sc, dhh / sh);
        (dl * dl + dc * dc + dh * dh + rt * dc * dh).sqrt()
    }

    #[test]
    fn colour_difference_matches_published_pairs() {
        // Sharma, Wu and Dalal (2005), pairs 1, 7 and 17 of the CIEDE2000 test data.
        for (a, b, d) in [
            ([50., 2.6772, -79.7751], [50., 0., -82.7485], 2.0425),
            ([50., 0., 0.], [50., -1., 2.], 2.3669),
            ([50., 2.5, 0.], [73., 25., -18.], 27.1492),
        ] {
            assert!((de2000(a, b) - d).abs() < 1e-3, "{a:?} {b:?}");
        }
    }

    /// The smallest CIEDE2000 difference between two of the 13 band colours in any
    /// built-in theme. The earlier colours came as close as 5.7 (two greens in Classic
    /// Light), which reads as one colour on a 7 pt handle.
    const MIN_BAND_DISTANCE: f64 = 12.;

    #[test]
    fn band_colours_are_distinct_and_readable_in_every_theme() {
        for (name, t) in crate::ui::style::PRESETS {
            let colours: Vec<_> = (0..13).map(|i| band_color(&t, i)).collect();
            for (i, &c) in colours.iter().enumerate() {
                assert_eq!(c, band_color(&t, i + 13));
                assert!(contrast(c, col(t.field)) >= 4.5, "{name} {i}: {c:?} on the graph");
                assert!(contrast(c, col(t.panel)) >= 3., "{name} {i}: {c:?} on the panel");
                assert!(contrast(c, ink(&t, c)) >= 3., "{name} {i}: number on {c:?}");
                for (j, &d) in colours[..i].iter().enumerate() {
                    let distance = de2000(lab(c), lab(d));
                    assert!(
                        distance >= MIN_BAND_DISTANCE,
                        "{name}: bands {} and {} ({c:?}, {d:?}) are {distance:.1} apart",
                        j + 1,
                        i + 1
                    );
                }
            }
        }
    }

    #[test]
    fn the_spectrum_stands_out_on_the_graph_in_every_theme() {
        for (name, t) in crate::ui::style::PRESETS {
            let c = spectrum_color(&t);
            assert!(contrast(col(c), col(t.field)) >= 3., "{name}: {c:?}");
            // Still the theme's colour: only the lightness moved.
            let hue = |c| crate::ui::style::ok_hue(c);
            let turn = (hue(c) - hue(t.teal)).rem_euclid(1.);
            assert!(turn.min(1. - turn) < 0.03, "{name}: {c:?} from {:?}", t.teal);
        }
    }
}
