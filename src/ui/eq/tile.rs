use super::{Axes, band_color};
use crate::{
    builtin::eq::Eq,
    device::DeviceRef,
    ui::style::{col, mono, theme},
};
use eframe::egui::{Align2, Painter, Rect, Shape, Stroke, pos2};

/// Height of the strip under the miniature that holds "Click to open".
const TEXT_STRIP: f32 = 16.;
/// The text is dropped when it would leave the curve less than this, because a
/// flattened curve says less than the hint (a tile with a Sidechain row is short).
const MIN_CURVE: f32 = 30.;

/// Splits the tile into the miniature and, when there is room, its own strip for
/// the text, so the curve and its dots never run through the letters.
fn layout(rect: Rect) -> (Rect, Option<Rect>) {
    if rect.height() < MIN_CURVE + TEXT_STRIP {
        return (rect, None);
    }
    let split = rect.bottom() - TEXT_STRIP;
    let curve = Rect::from_min_max(rect.min, pos2(rect.right(), split));
    let text = Rect::from_min_max(pos2(rect.left(), split), rect.max);
    (curve, Some(text))
}

pub(in crate::ui) fn tile(p: &Painter, area: Rect, dev: &DeviceRef) {
    let Some(eq) = dev.imp.as_any().downcast_ref::<Eq>() else {
        return;
    };
    draw(p, area, eq, eq.settings().bypass || !dev.is_on());
}

fn draw(p: &Painter, area: Rect, eq: &Eq, bypass: bool) {
    let rect = area.shrink(4.);
    if rect.width() < 4. || rect.height() < 16. {
        return;
    }
    let t = theme();
    p.rect_filled(rect, 2., col(t.field));
    let (curve, text) = layout(rect);
    let axes = Axes {
        rect: curve,
        range: 15.,
    };
    p.hline(curve.x_range(), curve.center().y, Stroke::new(1., col(t.off)));
    let s = eq.settings();
    let n = (curve.width() / 2.) as usize;
    let xs = (0..n).map(|i| curve.left() + curve.width() * i as f32 / (n - 1) as f32);
    let hz: Vec<_> = xs.clone().map(|x| axes.hz(x)).collect();
    let sum = s.summed_response(&hz, &eq.measurements().live_gains());
    let line = xs
        .zip(sum)
        .map(|(x, db)| pos2(x, axes.y(db).clamp(curve.top(), curve.bottom())))
        .collect();
    p.add(Shape::line(
        line,
        Stroke::new(1.5, col(if bypass { t.dim } else { t.text })),
    ));
    for (i, b) in s.bands.iter().enumerate() {
        let color = if b.on { band_color(&t, i) } else { col(t.off) };
        p.circle_filled(
            axes.handle(b, s.scale),
            3.,
            if bypass { color.gamma_multiply(0.55) } else { color },
        );
    }
    if let Some(text) = text {
        p.text(
            text.center(),
            Align2::CENTER_CENTER,
            "Click to open",
            mono(11.),
            col(t.dim),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::eq::{Band, Filter, Settings};
    use eframe::egui::{Context, Pos2, RawInput, vec2};

    #[test]
    fn miniature_uses_ninety_percent_for_thirty_db() {
        let a = Axes {
            rect: Rect::from_min_size(pos2(4., 4.), vec2(160., 100.)),
            range: 15.,
        };
        assert_eq!((a.y(15.), a.y(0.), a.y(-15.)), (9., 54., 99.));
        assert_eq!((a.hz(4.), a.hz(164.)), (10., 30000.));
    }

    /// The tile of a curve that swings over the whole range, at every height from
    /// the full tile down to one shortened by a Sidechain row and below.
    #[test]
    fn click_to_open_never_crosses_the_curve_or_its_dots() {
        let band = |hz, gain| Band {
            f: Filter {
                hz,
                gain,
                ..Filter::default()
            },
            ..Band::default()
        };
        let eq = Eq::new();
        eq.set_settings(Settings {
            bands: vec![
                band(40., -30.),
                band(200., 30.),
                band(1000., -30.),
                band(5000., 30.),
                band(15000., -30.),
            ],
            ..Settings::default()
        });
        let ctx = Context::default();
        let mut shown = 0;
        for h in (25..=120).step_by(5) {
            let area = Rect::from_min_size(pos2(10., 10.), vec2(168., h as f32));
            let mut out = ctx.run_ui(RawInput::default(), |ui| draw(ui.painter(), area, &eq, false));
            out.textures_delta.clear();
            let (mut ink, mut text) = (Rect::NOTHING, None);
            for c in &out.shapes {
                match &c.shape {
                    Shape::Path(path) => {
                        for &q in &path.points {
                            ink = ink.union(Rect::from_center_size(q, vec2(1.5, 1.5)));
                        }
                    }
                    Shape::LineSegment { points, .. } => {
                        for &q in points {
                            ink = ink.union(Rect::from_center_size(q, vec2(1., 1.)));
                        }
                    }
                    Shape::Circle(c) => {
                        ink = ink.union(Rect::from_center_size(c.center, vec2(6., 6.)));
                    }
                    Shape::Text(t) => {
                        let r = t.galley.rect.translate(t.pos.to_vec2());
                        text = Some(Rect::from_min_max(
                            Pos2::new(r.left(), t.pos.y),
                            Pos2::new(r.right(), t.pos.y + t.galley.size().y),
                        ));
                    }
                    _ => {}
                }
            }
            assert!(ink.is_positive(), "at {h} pt nothing drawn");
            if let Some(text) = text {
                shown += 1;
                assert!(
                    text.bottom() <= area.bottom() - 4. && !text.intersects(ink),
                    "at {h} pt the text {text:?} meets the curve {ink:?}"
                );
            }
        }
        assert!(shown > 10, "the text is drawn in most tiles, here {shown}");
    }
}
