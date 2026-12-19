//! Global look: the current theme, egui visuals, fonts, text sizes, spacing.
//! Spec: `ui-preferences` section 3.
use crate::model::Theme;
use eframe::egui;
use egui::{Color32, FontFamily, FontId, Stroke, TextStyle};
use std::sync::RwLock;

static THEME: RwLock<Theme> = RwLock::new(Theme::DEFAULT);

/// Built-in theme presets offered in Preferences.
pub const PRESETS: [(&str, Theme); 4] = [
    ("Classic Dark", Theme::CLASSIC_DARK),
    ("Classic Light", Theme::CLASSIC_LIGHT),
    ("Cool Dark", Theme::COOL_DARK),
    ("Warm Dark", Theme::WARM_DARK),
];

/// Choose egui's base visuals from the panel colour.
pub fn is_light(t: &Theme) -> bool {
    let [r, g, b] = t.panel;
    u16::from(r) + u16::from(g) + u16::from(b) >= 385
}

/// Name of the preset matching `t`, or `"Custom"` for any other palette.
pub fn preset_name(t: &Theme) -> &'static str {
    PRESETS
        .iter()
        .find_map(|(name, preset)| (*preset == *t).then_some(*name))
        .unwrap_or("Custom")
}

/// The current theme (a copy; cheap).
pub fn theme() -> Theme {
    // A poisoned lock still holds a valid theme (plain bytes).
    *THEME.read().unwrap_or_else(|e| e.into_inner())
}

/// Replaces the current theme. The caller then calls [`apply`].
pub fn set_theme(t: Theme) {
    *THEME.write().unwrap_or_else(|e| e.into_inner()) = t;
}

/// Install and persist the selected colours. The caller stores the name in the session.
pub fn apply_theme(ctx: &egui::Context, name: &str, t: Theme) -> String {
    set_theme(t);
    apply(ctx);
    let _ = crate::persist::save_theme(&t);
    format!("Theme: {name}")
}

/// Paint a theme's optional scanlines after the last window.
pub fn draw_scanlines(ctx: &egui::Context) {
    let alpha = theme().scanlines;
    if alpha == 0 {
        return;
    }
    let rect = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::unique("scanlines"),
    ));
    let stroke = Stroke::new(1.0, Color32::from_black_alpha(alpha));
    let mut y = rect.top();
    while y < rect.bottom() {
        painter.hline(rect.x_range(), y, stroke);
        y += 3.0;
    }
}

/// Installs fonts, text styles, spacing and visuals for the current theme. Called whenever a
/// window is created and whenever the theme changes.
pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(fonts()); // no-op when unchanged
    let t = theme();
    // Both styles, so the look does not depend on the system's light/dark preference.
    for which in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.style_mut_of(which, |s| style_into(s, &t));
    }
    ctx.request_repaint();
}

/// `[r, g, b]` to an opaque egui colour.
pub fn col(c: [u8; 3]) -> egui::Color32 {
    egui::Color32::from_rgb(c[0], c[1], c[2])
}

/// `[r, g, b]` with an alpha byte (unmultiplied input, as the spec's alpha forms).
pub fn col_a(c: [u8; 3], a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c[0], c[1], c[2], a)
}

/// The monospace font (Hack) at `size` points. Every text of the app uses this face.
pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

/// A label text in the theme's `dim` colour (help texts).
pub fn dim_text(s: impl Into<String>) -> egui::RichText {
    egui::RichText::new(s.into()).color(col(theme().dim))
}

/// egui's default fonts with the proportional family made identical to the monospace one, so
/// every text is drawn in Hack (spec 3.2).
pub fn fonts() -> egui::FontDefinitions {
    let mut f = egui::FontDefinitions::default();
    if let Some(m) = f.families.get(&FontFamily::Monospace).cloned() {
        f.families.insert(FontFamily::Proportional, m);
    }
    f
}

/// Text style sizes (spec 3.3); families stay egui's defaults.
pub const TEXT_SIZES: [(TextStyle, f32); 5] = [
    (TextStyle::Small, 10.0),
    (TextStyle::Body, 12.0),
    (TextStyle::Button, 12.0),
    (TextStyle::Heading, 15.0),
    (TextStyle::Monospace, 13.0),
];

/// `Visuals::dark()` or `Visuals::light()` with the theme overrides of spec 3.5.
pub fn visuals(t: &Theme) -> egui::Visuals {
    let mut v = if is_light(t) {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    v.override_text_color = Some(col(t.text));
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = col(t.field);
    w.noninteractive.weak_bg_fill = col(t.field);
    w.inactive.bg_fill = col(t.field);
    w.inactive.weak_bg_fill = col(t.field);
    w.inactive.bg_stroke = Stroke::new(1.0, col_a(t.dim, 89));
    w.hovered.weak_bg_fill = col(t.strip_sel);
    w.hovered.bg_stroke = Stroke::new(1.0, col(t.dim));
    v.window_stroke = Stroke::new(1.0, col_a(t.dim, 153));
    v.window_fill = col(t.panel);
    v.panel_fill = col(t.panel);
    v.extreme_bg_color = col(t.field);
    v.selection.bg_fill = col(t.teal);
    v.selection.stroke = Stroke::new(1.0, col(t.text));
    v.hyperlink_color = col(t.amber);
    v
}

/// Writes visuals, spacing and text sizes for theme `t` into `s` (spec 3.3 to 3.5).
pub fn style_into(s: &mut egui::Style, t: &Theme) {
    s.visuals = visuals(t);
    s.spacing.item_spacing = egui::vec2(6.0, 3.0);
    s.spacing.button_padding = egui::vec2(4.0, 1.0);
    s.spacing.interact_size.y = 16.0;
    for (ts, size) in TEXT_SIZES {
        let family = match ts {
            TextStyle::Monospace => FontFamily::Monospace,
            _ => FontFamily::Proportional,
        };
        s.text_styles.insert(ts, FontId::new(size, family));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn const_default_matches_model_default() {
        assert_eq!(Theme::DEFAULT, Theme::default());
        assert_eq!(Theme::CLASSIC_DARK, Theme::default());
        assert_eq!(preset_name(&Theme::CLASSIC_DARK), "Classic Dark");
        assert_eq!(preset_name(&Theme::CLASSIC_LIGHT), "Classic Light");
        assert!(!is_light(&Theme::CLASSIC_DARK));
        assert!(is_light(&Theme::CLASSIC_LIGHT));
        assert!(!visuals(&Theme::CLASSIC_LIGHT).dark_mode);
        let custom = Theme {
            text: [255, 0, 0],
            ..Theme::default()
        };
        assert_eq!(preset_name(&custom), "Custom");
    }

    #[test]
    fn panel_brightness_selects_base_visuals() {
        for ((name, preset), light) in PRESETS.into_iter().zip([false, true, false, false]) {
            assert_eq!(preset_name(&preset), name);
            assert_eq!(is_light(&preset), light, "{name}");
            assert_eq!(visuals(&preset).dark_mode, !light, "{name}");
            assert_eq!(preset.scanlines, 0);
        }
        let with_panel = |panel| Theme {
            panel,
            ..Theme::DEFAULT
        };
        assert!(is_light(&with_panel([208, 208, 206]))); // Light panel theme
        assert!(is_light(&with_panel([128, 128, 129])));
        assert!(!is_light(&with_panel([128, 128, 128])));
    }

    #[test]
    fn visuals_follow_theme() {
        let t = Theme::default();
        let v = visuals(&t);
        assert_eq!(v.override_text_color, Some(Color32::from_rgb(232, 232, 236)));
        assert_eq!(v.window_fill, Color32::from_rgb(23, 23, 26));
        assert_eq!(v.panel_fill, Color32::from_rgb(23, 23, 26));
        assert_eq!(v.widgets.inactive.bg_fill, Color32::from_rgb(13, 13, 15));
        assert_eq!(v.widgets.hovered.weak_bg_fill, Color32::from_rgb(44, 44, 50));
        assert_eq!(v.selection.bg_fill, Color32::from_rgb(50, 98, 146));
        assert_eq!(v.hyperlink_color, Color32::from_rgb(240, 184, 72));
        // dim (136,136,146) x 89/255, premultiplied: 47, 47, 51.
        assert_eq!(
            v.widgets.inactive.bg_stroke.color,
            Color32::from_rgba_premultiplied(47, 47, 51, 89)
        );
        // dim x 153/255: 82, 82, 88.
        assert_eq!(v.window_stroke.color, Color32::from_rgba_premultiplied(82, 82, 88, 153));
        // Untouched dark defaults.
        let d = egui::Visuals::dark();
        assert_eq!(v.widgets.active, d.widgets.active);
        assert_eq!(v.widgets.hovered.bg_fill, d.widgets.hovered.bg_fill);
        assert_eq!(v.window_corner_radius, d.window_corner_radius);
    }

    #[test]
    fn style_sizes_and_spacing() {
        let mut s = egui::Style::default();
        style_into(&mut s, &Theme::default());
        assert_eq!(s.text_styles[&TextStyle::Body].size, 12.0);
        assert_eq!(s.text_styles[&TextStyle::Heading].size, 15.0);
        assert_eq!(s.text_styles[&TextStyle::Small].size, 10.0);
        assert_eq!(s.text_styles[&TextStyle::Monospace].size, 13.0);
        assert_eq!(s.spacing.item_spacing, egui::vec2(6.0, 3.0));
        assert_eq!(s.spacing.button_padding, egui::vec2(4.0, 1.0));
        assert_eq!(s.spacing.interact_size.y, 16.0);
    }

    #[test]
    fn proportional_is_monospace() {
        let f = fonts();
        assert_eq!(
            f.families[&FontFamily::Proportional],
            f.families[&FontFamily::Monospace]
        );
    }
}
