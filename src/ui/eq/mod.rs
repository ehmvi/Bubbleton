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

use super::style::{col, is_light, ok_hue, oklch, with_contrast};
use crate::{dsp::eq::Band, model::Theme};
use eframe::egui::{Color32, Pos2, Rect, pos2};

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

/// The colour of band `index`: 13 colours, then they repeat. They start at the theme's
/// orange and go round the hue circle in OKLCH, three hue steps apart so that bands
/// added one after the other differ clearly. Hue alone cannot keep 13 colours apart
/// (greens and cyans crowd), so each hue slot also takes one of three lightnesses, with
/// slots side by side on the circle never on the same one. Light themes use dark
/// lightnesses, at least 4.5:1 on the graph, dark themes light ones.
fn band_color(t: &Theme, index: usize) -> Color32 {
    let slot = 3 * index % 13;
    // Slot 12 sits between slot 11 (level 2) and slot 0 (level 0).
    let level = if slot == 12 { 1 } else { slot % 3 };
    let (lightness, chroma) = if is_light(t) {
        ([0.36, 0.53, 0.44][level], 0.18)
    } else {
        ([0.68, 0.90, 0.79][level], 0.16)
    };
    col(oklch(lightness, chroma, ok_hue(t.orange) + slot as f32 / 13.))
}

/// The analyser's spectrum: the theme's teal, made light or dark enough to stand at
/// 3:1 on the graph, since some themes pick a teal for fills that is faint as a line.
fn spectrum_color(t: &Theme) -> [u8; 3] {
    with_contrast(t.teal, t.field, 3.)
}
