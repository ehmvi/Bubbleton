//! RL-EQ device tile and editor. Both use the same log-frequency projection.
mod band;
mod bars;
mod graph;
mod interaction;
mod menu;
mod numeric;
mod tile;
mod undo;
mod window;
pub(super) use window::{Editor, windows};

pub(super) use tile::tile;
pub(super) use undo::MERGE as UNDO_MERGE;

use super::style::{col, is_light};
use crate::{dsp::eq::Band, model::Theme};
use eframe::egui::{Color32, Pos2, Rect, ecolor, pos2};

#[derive(Clone, Copy)]
struct Axes {
    rect: Rect,
    range: f64,
}

impl Axes {
    fn x(self, hz: f64) -> f32 {
        self.rect.left() + self.rect.width() * ((hz / 10.).ln() / 3000f64.ln()) as f32
    }

    fn hz(self, x: f32) -> f64 {
        10. * 3000f64.powf(((x - self.rect.left()) / self.rect.width()).clamp(0., 1.) as f64)
    }

    fn y(self, db: f64) -> f32 {
        self.rect.center().y - 0.45 * self.rect.height() * (db / self.range) as f32
    }

    fn handle(self, b: &Band, scale: f64) -> Pos2 {
        let gain = if b.f.shape.has_gain() { b.scaled(scale).gain } else { 0. };
        let inset = 8f32.min(self.rect.height() / 2.);
        pos2(
            self.x(b.f.hz),
            self.y(gain).clamp(self.rect.top() + inset, self.rect.bottom() - inset),
        )
    }
}

fn band_color(t: &Theme, index: usize) -> Color32 {
    let (base, _, _) = ecolor::hsv_from_rgb(t.orange.map(|c| c as f32 / 255.));
    let hue = (base + (3 * index % 13) as f32 / 13.).fract();
    let (saturation, value) = if is_light(t) { (0.90, 0.46) } else { (0.52, 1.) };
    col(ecolor::rgb_from_hsv((hue, saturation, value)).map(|c| (c * 255.).round() as u8))
}
