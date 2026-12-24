//! Global look: the current theme, egui visuals, fonts, text sizes, spacing.
//! Spec: `ui-preferences` section 3.
use crate::model::Theme;
use eframe::egui;
use egui::{Color32, FontFamily, FontId, Stroke, TextStyle};
use std::sync::RwLock;

static THEME: RwLock<Theme> = RwLock::new(Theme::DEFAULT);

/// Built-in theme presets offered in Preferences.
pub const PRESETS: [(&str, Theme); 6] = [
    ("Night", Theme::NIGHT),
    ("Pearl", Theme::PEARL),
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

/// `a` with a share `f` of `b`.
pub fn mix(a: [u8; 3], b: [u8; 3], f: f32) -> [u8; 3] {
    std::array::from_fn(|i| egui::lerp(f32::from(a[i])..=f32::from(b[i]), f).round() as u8)
}

/// WCAG contrast ratio of two opaque colours, 1 to 21.
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let luminance = |c| {
        let c = egui::Rgba::from(c);
        0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b()
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Text in `preferred` when it reaches 4.5:1 on `bg`, else the theme's colour that reads
/// best there (text, field or window background).
pub fn readable_on(t: &Theme, preferred: [u8; 3], bg: Color32) -> Color32 {
    if contrast(col(preferred), bg) >= 4.5 {
        return col(preferred);
    }
    [t.text, t.field, t.win_bg]
        .into_iter()
        .map(col)
        .max_by(|a, b| contrast(*a, bg).total_cmp(&contrast(*b, bg)))
        .unwrap_or(col(t.text))
}

/// `[r, g, b]` in OKLab (lightness 0 to 1, then a and b).
fn oklab(c: [u8; 3]) -> [f32; 3] {
    let [r, g, b] = c.map(egui::ecolor::linear_f32_from_gamma_u8);
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

/// Linear sRGB of an OKLab colour; outside 0..1 when the colour is out of gamut.
fn linear_from_oklab([l, a, b]: [f32; 3]) -> [f32; 3] {
    let l_ = (l + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let m_ = (l - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let s_ = (l - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    [
        4.076_741_7 * l_ - 3.307_711_6 * m_ + 0.230_969_94 * s_,
        -1.268_438 * l_ + 2.609_757_4 * m_ - 0.341_319_38 * s_,
        -0.004_196_086 * l_ - 0.703_418_6 * m_ + 1.707_614_7 * s_,
    ]
}

/// Hue of a colour in OKLCH, in turns (0 to 1).
pub fn ok_hue(c: [u8; 3]) -> f32 {
    let [_, a, b] = oklab(c);
    (b.atan2(a) / std::f32::consts::TAU).rem_euclid(1.)
}

/// The sRGB colour of OKLCH lightness `l`, chroma `c` and `hue` (in turns). OKLCH keeps
/// lightness and hue apart, so colours derived at one lightness look equally bright.
/// A chroma that sRGB cannot show at that lightness and hue is lowered until it fits:
/// the lightness, which sets the contrast, stays.
pub fn oklch(l: f32, c: f32, hue: f32) -> [u8; 3] {
    let at = |c: f32| {
        let (sin, cos) = (hue * std::f32::consts::TAU).sin_cos();
        linear_from_oklab([l, c * cos, c * sin])
    };
    let fits = |c: f32| at(c).iter().all(|v| (-1e-4..=1. + 1e-4).contains(v));
    let (mut lo, mut hi) = (0., c);
    if !fits(hi) {
        for _ in 0..20 {
            let mid = (lo + hi) / 2.;
            if fits(mid) { lo = mid } else { hi = mid }
        }
        hi = lo;
    }
    at(hi).map(|v| egui::ecolor::gamma_u8_from_linear_f32(v.clamp(0., 1.)))
}

/// `c` with its OKLCH lightness moved away from `bg`, in small steps, until the two
/// reach `ratio`: same hue and chroma, so it still reads as the theme's colour.
pub fn with_contrast(c: [u8; 3], bg: [u8; 3], ratio: f32) -> [u8; 3] {
    let [l, a, b] = oklab(c);
    let (chroma, hue) = (
        (a * a + b * b).sqrt(),
        (b.atan2(a) / std::f32::consts::TAU).rem_euclid(1.),
    );
    let darker = oklab(bg)[0] > 0.6;
    let mut out = c;
    for step in 0..=100 {
        if contrast(col(out), col(bg)) >= ratio {
            break;
        }
        let l = if darker {
            l - 0.01 * step as f32
        } else {
            l + 0.01 * step as f32
        };
        out = oklch(l.clamp(0., 1.), chroma, hue);
    }
    out
}

/// The app's text font at `size` points: Source Sans 3, whose digits all have one width.
pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

/// `text` as it fits in `width` points in `font`: whole, or cut and ended with "…".
pub fn elide(ui: &egui::Ui, text: &str, font: FontId, width: f32) -> String {
    let fits = |s: String| {
        ui.painter()
            .layout_no_wrap(s, font.clone(), egui::Color32::WHITE)
            .size()
            .x
            <= width
    };
    if fits(text.to_owned()) {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let cut = |n: usize| chars[..n].iter().collect::<String>().trim_end().to_owned() + "…";
    // The longest prefix that fits with the ellipsis.
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(cut(mid)) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 && !fits("…".into()) {
        return String::new();
    }
    cut(lo)
}

/// A label text in the theme's `dim` colour (help texts).
pub fn dim_text(s: impl Into<String>) -> egui::RichText {
    egui::RichText::new(s.into()).color(col(theme().dim))
}

/// Semibold, for values.
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

/// Bold, for strip names.
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

/// Source Sans 3 in every family, then egui's own fonts for the characters it lacks.
pub fn fonts() -> egui::FontDefinitions {
    let mut f = egui::FontDefinitions::default();
    let rest = f.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    for (name, file, families) in [
        (
            "SourceSans3-Regular",
            &include_bytes!("../../assets/fonts/SourceSans3-Regular.otf")[..],
            vec![FontFamily::Monospace, FontFamily::Proportional],
        ),
        (
            "SourceSans3-Semibold",
            &include_bytes!("../../assets/fonts/SourceSans3-Semibold.otf")[..],
            vec![FontFamily::Name("semibold".into())],
        ),
        (
            "SourceSans3-Bold",
            &include_bytes!("../../assets/fonts/SourceSans3-Bold.otf")[..],
            vec![FontFamily::Name("bold".into())],
        ),
    ] {
        let data = egui::FontData::from_static(file).tweak(egui::FontTweak {
            scale: FONT_SCALE,
            ..Default::default()
        });
        f.font_data.insert(name.to_owned(), data.into());
        for family in families {
            let faces = std::iter::once(name.to_owned()).chain(rest.iter().cloned());
            f.families.insert(family, faces.collect());
        }
    }
    f
}

/// Font sizes in the code were chosen for Hack, which looks larger. This scale gives Source
/// Sans 3 the same height of lowercase letters: 10.5 becomes 12.
const FONT_SCALE: f32 = 8.0 / 7.0;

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
    w.open.weak_bg_fill = col(t.strip_bg);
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
    fn oklch_keeps_hue_and_lightness() {
        assert_eq!(oklch(1., 0., 0.), [255, 255, 255]);
        assert_eq!(oklch(0., 0., 0.), [0, 0, 0]);
        for i in 0..36 {
            let hue = i as f32 / 36.;
            // A chroma no hue reaches at this lightness: only the chroma gives way.
            let c = oklch(0.6, 0.4, hue);
            let turn = (ok_hue(c) - hue).rem_euclid(1.);
            assert!(turn.min(1. - turn) < 0.01, "{hue}: {c:?}");
            assert!((oklab(c)[0] - 0.6).abs() < 0.01, "{hue}: {c:?}");
        }
    }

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
        for ((name, preset), light) in PRESETS.into_iter().zip([false, true, false, true, false, false]) {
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
    fn every_family_is_source_sans_with_fallbacks() {
        let f = fonts();
        for id in [mono(12.0), semibold(12.0), bold(12.0), FontId::proportional(12.0)] {
            let faces = &f.families[&id.family];
            assert!(faces[0].starts_with("SourceSans3") && faces.len() > 1, "{faces:?}");
        }
        assert_eq!(
            f.families[&FontFamily::Proportional],
            f.families[&FontFamily::Monospace]
        );
    }
}
