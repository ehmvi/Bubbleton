use super::{Axes, band_color};
use crate::{
    builtin::eq::Eq,
    device::DeviceRef,
    ui::style::{col, mono, theme},
};
use eframe::egui::{Align2, Painter, Rect, Shape, Stroke, pos2, vec2};

pub(in crate::ui) fn tile(p: &Painter, area: Rect, dev: &DeviceRef) {
    let Some(eq) = dev.imp.as_any().downcast_ref::<Eq>() else {
        return;
    };
    let rect = area.shrink(4.);
    if rect.width() < 4. || rect.height() < 16. {
        return;
    }
    let axes = Axes { rect, range: 15. };
    let t = theme();
    p.rect_filled(rect, 2., col(t.field));
    p.hline(rect.x_range(), rect.center().y, Stroke::new(1., col(t.off)));
    let s = eq.settings();
    let n = (rect.width() / 2.) as usize;
    let xs = (0..n).map(|i| rect.left() + rect.width() * i as f32 / (n - 1) as f32);
    let hz: Vec<_> = xs.clone().map(|x| axes.hz(x)).collect();
    let sum = s.summed_response(&hz, &eq.measurements().live_gains());
    let line = xs
        .zip(sum)
        .map(|(x, db)| pos2(x, axes.y(db).clamp(rect.top(), rect.bottom())))
        .collect();
    let bypass = s.bypass || !dev.is_on();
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
    p.text(
        rect.center_bottom() - vec2(0., 6.),
        Align2::CENTER_BOTTOM,
        "Click to open",
        mono(11.),
        col(t.dim),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn miniature_uses_ninety_percent_for_thirty_db() {
        let a = Axes {
            rect: Rect::from_min_size(pos2(4., 4.), vec2(160., 100.)),
            range: 15.,
        };
        assert_eq!((a.y(15.), a.y(0.), a.y(-15.)), (9., 54., 99.));
        assert_eq!((a.hz(4.), a.hz(164.)), (10., 30000.));
    }
}
