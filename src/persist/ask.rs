//! Ableton Live theme files (`.ask`). The file is searched as text for the colours Bubbleton
//! needs, which are then mapped onto a Bubbleton theme and pushed apart until text, surfaces and
//! accents stay readable on each other: first by the luminance rules of the specification, then
//! by Bubbleton's WCAG contrast minimums.

use crate::model::Theme;

type Rgb = [u8; 3];

const WHITE: Rgb = [255, 255, 255];
const BLACK: Rgb = [0, 0, 0];
/// Accent colours for themes that lack them (Live 12 dropped some of the older names).
const ORANGE: Rgb = [255, 165, 41];
const CYAN: Rgb = [3, 195, 213];

/// Luminance distance the text keeps from every surface.
const TEXT_CONTRAST: f32 = 111.0;
/// Distance of the accents from the surface closest to the text.
const ACCENT_CONTRAST: f32 = 60.0;
/// Distance of the dim text from that surface.
const DIM_CONTRAST: f32 = 45.0;

/// Converts the text of a Live theme, or `None` when it has no `SurfaceBackground` colour.
pub fn convert(text: &str) -> Option<Theme> {
    let mut theme = mapping(text)?;
    readable(&mut theme);
    Some(theme)
}

/// The specified mapping of Live's colours onto a theme, with its luminance pushes.
fn mapping(text: &str) -> Option<Theme> {
    let get = |name| colour(text, name);
    let bg = get("SurfaceBackground")?;
    // Not specified for a theme without ControlForeground: plain text that suits the background.
    let fg = get("ControlForeground").unwrap_or(if lum(bg) < 127.5 { WHITE } else { BLACK });
    let (hi, lo) = if lum(fg) >= lum(bg) {
        (WHITE, BLACK)
    } else {
        (BLACK, WHITE)
    };
    let text = fix(fg, hi, lum(bg), TEXT_CONTRAST);
    let surface = |c| fix(c, lo, lum(text), TEXT_CONTRAST);
    let win_bg = surface(get("Desktop").unwrap_or(bg));
    let strip_bg = surface(bg);
    let strip_sel = surface(get("SurfaceHighlight").unwrap_or(bg));
    let panel = mix(win_bg, strip_bg, 0.5);
    let field = surface(get("ControlBackground").unwrap_or(bg));
    // The surface where accents are hardest to read; the first one wins a tie.
    let gap = |c: Rgb| (lum(c) - lum(text)).abs();
    let closest = [strip_bg, strip_sel, field, panel]
        .into_iter()
        .min_by(|a, b| gap(*a).total_cmp(&gap(*b)))
        .unwrap_or(strip_bg);
    let accent = |c| fix(c, hi, lum(closest), ACCENT_CONTRAST);
    let orange = accent(get("ChosenDefault").unwrap_or(ORANGE));
    let alternative = get("ChosenAlternative").unwrap_or(CYAN);
    let cyan = accent(alternative);
    let dim = fix(
        get("TextDisabled").unwrap_or(mix(text, bg, 0.5)),
        hi,
        lum(closest),
        DIM_CONTRAST,
    );
    Some(Theme {
        win_bg,
        strip_bg,
        strip_sel,
        panel,
        field,
        text,
        dim,
        teal: surface(mix(strip_bg, alternative, 0.35)),
        orange,
        amber: accent(orange),
        off: surface(get("ViewControlOff").unwrap_or(strip_sel)),
        cyan,
        solo: get("ChosenPreListen").unwrap_or(orange),
        map: get("LearnMidi").unwrap_or(cyan),
        scanlines: 0,
    })
}

/// The colour of the first `<name` element: `Value="#RRGGBB"` (Live 11 and newer, a trailing
/// alpha pair ignored) or three decimal `Value="…"` strings for R, G and B (Live 10). The values
/// are the next ones in the file, wherever they are.
fn colour(text: &str, name: &str) -> Option<Rgb> {
    let rest = &text[element(text, name)?..];
    let (first, rest) = next_value(rest)?;
    if let Some(hex) = first.strip_prefix('#') {
        let digits = hex.as_bytes().get(..6)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let channel = |i: usize| {
            let pair = std::str::from_utf8(&digits[i..i + 2]).ok()?;
            u8::from_str_radix(pair, 16).ok()
        };
        return Some([channel(0)?, channel(2)?, channel(4)?]);
    }
    let (g, rest) = next_value(rest)?;
    let (b, _) = next_value(rest)?;
    Some([decimal(first)?, decimal(g)?, decimal(b)?])
}

/// Byte offset just after the first `<name` followed by `>` or a space.
fn element(text: &str, name: &str) -> Option<usize> {
    let tag = format!("<{name}");
    let mut from = 0;
    while let Some(i) = text[from..].find(&tag) {
        let end = from + i + tag.len();
        if matches!(text.as_bytes().get(end), Some(b'>' | b' ')) {
            return Some(end);
        }
        from = end;
    }
    None
}

/// The next `Value="…"` text and what follows its closing quote.
fn next_value(text: &str) -> Option<(&str, &str)> {
    const KEY: &str = "Value=\"";
    let start = text.find(KEY)? + KEY.len();
    let tail = &text[start..];
    let end = tail.find('"')?;
    Some((&tail[..end], &tail[end + 1..]))
}

/// A channel written in decimal digits only, 0 to 255.
fn decimal(s: &str) -> Option<u8> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn lum(c: Rgb) -> f32 {
    0.2126 * f32::from(c[0]) + 0.7152 * f32::from(c[1]) + 0.0722 * f32::from(c[2])
}

/// Each channel `f` of the way from `a` to `b`, rounded half away from zero.
fn mix(a: Rgb, b: Rgb, f: f32) -> Rgb {
    std::array::from_fn(|i| {
        let (a, b) = (f32::from(a[i]), f32::from(b[i]));
        (a + (b - a) * f).round().clamp(0.0, 255.0) as u8
    })
}

/// WCAG contrast the text keeps on every background it is drawn on.
const MIN_TEXT: f32 = 4.5;
/// WCAG contrast of dim text, accents and inactive marks on the surfaces.
const MIN_MARK: f32 = 3.0;
/// Contrast of the RL-2A's unlit segments and VU blocks (`off`) and its meter colours on the
/// field they are drawn on: enough to show the scale.
const MIN_UNLIT: f32 = 1.5;

/// Bubbleton's own rule after the mapping, which only measures luminance distances and so
/// leaves dim text and accents near 1.5:1 on light and mid-grey themes. Each colour gets the
/// WCAG contrast of its role against the backgrounds it is drawn on, by the smallest change of
/// its HSL lightness; hue and saturation stay.
/// - `text` 4.5:1 on the five surfaces. It moves away from them, on its own side; when even
///   white or black is not enough, the surfaces that still fail move away from it instead.
/// - `dim`, `cyan` and `map` 3:1 on the surfaces.
/// - `orange`, `amber` and `solo` fill lit buttons under black labels, which keep 4.5:1 on
///   them. They get 3:1 on the surfaces where a lightness allows both; where none does (light
///   themes with a mid-tone surface) the label wins, and they keep 1.5:1 on the field, where
///   the RL-2A draws its warning segments. `amber` follows `orange`.
/// - `teal` (selection) and `off` (buttons) are fills under the text: the text keeps 4.5:1 on
///   them, and they get 3:1 on the surfaces where a lightness allows both. On dark themes none
///   does, and the text wins: they then stay as close to the surfaces as the mapping put them.
///   `off` is also the RL-2A's unlit segments and VU blocks on the field, so it keeps 1.5:1
///   there.
fn readable(t: &mut Theme) {
    let lighter = rel_lum(t.text) >= rel_lum(t.strip_bg);
    let (text_side, other_side) = if lighter {
        (Side::Lighter, Side::Darker)
    } else {
        (Side::Darker, Side::Lighter)
    };
    let surfaces = |t: &Theme| [t.win_bg, t.strip_bg, t.strip_sel, t.panel, t.field];
    let on_all = |c: Rgb, bgs: &[Rgb], min: f32| bgs.iter().all(|&b| contrast(c, b) >= min);
    let bgs = surfaces(t);
    if let Some(text) = lighten(t.text, text_side, |c| on_all(c, &bgs, MIN_TEXT)) {
        t.text = text;
    } else {
        t.text = if lighter { WHITE } else { BLACK };
        let text = t.text;
        for s in [
            &mut t.win_bg,
            &mut t.strip_bg,
            &mut t.strip_sel,
            &mut t.panel,
            &mut t.field,
        ] {
            // Always found: black or white is at least 4.5:1 from white or black text.
            *s = lighten(*s, other_side, |c| contrast(c, text) >= MIN_TEXT).unwrap_or(*s);
        }
    }
    let bgs = surfaces(t);
    let mark = |c: Rgb| on_all(c, &bgs, MIN_MARK);
    // Always found: the extreme on the text's side is farther from the surfaces than the text.
    for c in [&mut t.dim, &mut t.cyan, &mut t.map] {
        *c = lighten(*c, Side::Either, mark).unwrap_or(*c);
    }
    let under_black = |c: Rgb| contrast(c, BLACK) >= MIN_TEXT;
    let field = t.field;
    let on_field = |c: Rgb| contrast(c, field) >= MIN_UNLIT;
    // Amber goes with orange, so the two stay alike as the mapping made them. Always found:
    // white is 21:1 from the black labels.
    for c in [&mut t.orange, &mut t.amber, &mut t.solo] {
        *c = lighten(*c, Side::Either, |c| mark(c) && under_black(c))
            .or_else(|| lighten(*c, Side::Either, |c| under_black(c) && on_field(c)))
            .or_else(|| lighten(*c, Side::Either, under_black))
            .unwrap_or(*c);
    }
    let text = t.text;
    let under_text = |c: Rgb| contrast(c, text) >= MIN_TEXT;
    t.teal = lighten(t.teal, Side::Either, |c| mark(c) && under_text(c))
        .or_else(|| lighten(t.teal, Side::Either, under_text))
        .unwrap_or(t.teal);
    t.off = lighten(t.off, Side::Either, |c| mark(c) && under_text(c))
        .or_else(|| lighten(t.off, Side::Either, |c| under_text(c) && on_field(c)))
        .or_else(|| lighten(t.off, Side::Either, under_text))
        .unwrap_or(t.off);
}

/// Which way [`lighten`] may move a colour.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Lighter,
    Darker,
    Either,
}

/// `c` itself when `ok(c)`, else `c` at the HSL lightness nearest its own, on `side`, that
/// satisfies `ok` after rounding to 8 bits; `None` when no lightness does.
fn lighten(c: Rgb, side: Side, ok: impl Fn(Rgb) -> bool) -> Option<Rgb> {
    if ok(c) {
        return Some(c);
    }
    const STEPS: u16 = 1000;
    let (h, s, l0) = to_hsl(c);
    (0..=STEPS)
        .map(|k| f32::from(k) / f32::from(STEPS))
        .filter(|&l| match side {
            Side::Lighter => l > l0,
            Side::Darker => l < l0,
            Side::Either => true,
        })
        .map(|l| (l, from_hsl(h, s, l)))
        .filter(|&(_, c)| ok(c))
        .min_by(|a, b| (a.0 - l0).abs().total_cmp(&(b.0 - l0).abs()))
        .map(|(_, c)| c)
}

/// WCAG 2 relative luminance, 0 to 1.
fn rel_lum(c: Rgb) -> f32 {
    let lin = |v: u8| {
        let s = f32::from(v) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
}

/// WCAG 2 contrast ratio, 1 to 21.
fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (x, y) = (rel_lum(a), rel_lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Hue (0 to 6), saturation and lightness (0 to 1).
fn to_hsl(c: Rgb) -> (f32, f32, f32) {
    let [r, g, b] = c.map(|v| f32::from(v) / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.0;
    let d = max - min;
    if d == 0.0 {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h, s.min(1.0), l)
}

fn from_hsl(h: f32, s: f32, l: f32) -> Rgb {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match h as u8 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [r, g, b].map(|v| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8)
}

/// Moves `c` toward `target` in steps of 1/20 until its luminance is `threshold` away from
/// `reference` on the side of `target`; `target` itself when 20 steps are not enough.
fn fix(c: Rgb, target: Rgb, reference: f32, threshold: f32) -> Rgb {
    let side = if lum(target) >= reference { 1.0 } else { -1.0 };
    (0..20)
        .map(|k| mix(c, target, k as f32 / 20.0))
        .find(|ck| (lum(*ck) - reference) * side >= threshold)
        .unwrap_or(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live11(colours: &[(&str, &str)]) -> String {
        let mut s = String::from("<?xml version=\"1.0\"?>\n<Ableton>\n\t<Theme>\n");
        for (name, value) in colours {
            s += &format!("\t\t<{name} Value=\"{value}\" />\n");
        }
        s + "\t</Theme>\n</Ableton>\n"
    }

    #[test]
    fn reads_live_11_and_live_10_colours() {
        let text = live11(&[("DesktopX", "#010203"), ("Desktop", "#0a0B0cff")]);
        assert_eq!(colour(&text, "Desktop"), Some([10, 11, 12]));
        assert_eq!(colour(&text, "DesktopX"), Some([1, 2, 3]));
        assert_eq!(colour(&text, "Missing"), None);
        let live10 = "<Desktop>\n<R Value=\"12\" />\n<G Value=\"255\" />\n<B Value=\"0\" />\n</Desktop>";
        assert_eq!(colour(live10, "Desktop"), Some([12, 255, 0]));
        // The first matching element counts; the values may sit anywhere after it.
        assert_eq!(
            colour("<Desktop/><Desktop></Desktop><X Value=\"#102030\"/>", "Desktop"),
            Some([16, 32, 48])
        );
        for bad in ["#12345", "#12345g", "256", "+1", "-1", "", "1 "] {
            let text = format!("<C Value=\"{bad}\"/><G Value=\"1\"/><B Value=\"1\"/>");
            assert_eq!(colour(&text, "C"), None, "{bad}");
        }
        assert_eq!(colour("<C Value=\"1\"/><G Value=\"2\"/>", "C"), None);
        assert_eq!(colour("<C Value=\"#123456", "C"), None);
    }

    #[test]
    fn contrast_push() {
        // Already far enough: unchanged.
        assert_eq!(fix([200, 200, 200], WHITE, 50.0, 111.0), [200, 200, 200]);
        // Grey 100 on 50 moves toward white in 1/20 steps: 100 + 155·k/20 ≥ 161 at k = 8.
        assert_eq!(fix([100, 100, 100], WHITE, 50.0, 111.0), [162, 162, 162]);
        // Toward black the distance counts downward.
        assert_eq!(fix([100, 100, 100], BLACK, 200.0, 111.0), [85, 85, 85]);
        // Starting on the wrong side of the reference still ends far enough on the target's side.
        assert_eq!(fix([10, 10, 10], WHITE, 50.0, 111.0), [169, 169, 169]);
        // Never enough: the target itself.
        assert_eq!(fix([100, 100, 100], WHITE, 200.0, 111.0), WHITE);
        // Halves round away from zero.
        assert_eq!(mix([0, 1, 2], [1, 2, 3], 0.5), [1, 2, 3]);
    }

    #[test]
    fn a_full_dark_theme() {
        let text = live11(&[
            ("SurfaceBackground", "#363636"),
            ("ControlForeground", "#b5b5b5"),
            ("Desktop", "#1e1e1e"),
            ("SurfaceHighlight", "#444444"),
            ("ControlBackground", "#1e1e1e"),
            ("ChosenDefault", "#ffad56"),
            ("ChosenAlternative", "#03c3d5"),
            ("TextDisabled", "#757575"),
            ("ViewControlOff", "#5c5c5c"),
            ("ChosenPreListen", "#5480e4"),
            ("LearnMidi", "#6a55ec"),
        ]);
        let t = mapping(&text).expect("theme");
        let l = |c| lum(c);
        assert!(l(t.text) - l([54, 54, 54]) >= TEXT_CONTRAST);
        for s in [t.win_bg, t.strip_bg, t.strip_sel, t.field, t.teal, t.off] {
            assert!(l(t.text) - l(s) >= TEXT_CONTRAST, "{s:?} {:?}", t.text);
        }
        assert_eq!(t.panel, mix(t.win_bg, t.strip_bg, 0.5));
        let closest = [t.strip_bg, t.strip_sel, t.field, t.panel]
            .into_iter()
            .min_by(|a, b| (l(*a) - l(t.text)).abs().total_cmp(&(l(*b) - l(t.text)).abs()))
            .unwrap();
        for a in [t.orange, t.cyan, t.amber] {
            assert!(l(a) - l(closest) >= ACCENT_CONTRAST, "{a:?}");
        }
        assert!(l(t.dim) - l(closest) >= DIM_CONTRAST);
        assert_eq!(t.amber, t.orange);
        assert_eq!(t.solo, [0x54, 0x80, 0xe4]);
        assert_eq!(t.map, [0x6a, 0x55, 0xec]);
        assert_eq!(t.scanlines, 0);
    }

    #[test]
    fn a_light_theme_with_only_a_background() {
        let t = mapping(&live11(&[("SurfaceBackground", "#e0e0e0")])).expect("theme");
        // No ControlForeground: black text, pushed surfaces toward white.
        assert_eq!(t.text, BLACK);
        for s in [t.win_bg, t.strip_bg, t.strip_sel, t.field, t.off] {
            assert!(lum(s) - lum(t.text) >= TEXT_CONTRAST, "{s:?}");
        }
        // Accents fall back to Live's orange and blue, pushed toward black on a light theme.
        assert!(lum(t.orange) <= lum(ORANGE));
        assert_eq!(t.solo, t.orange);
        assert_eq!(t.map, t.cyan);
    }

    #[test]
    fn no_surface_background_no_theme() {
        assert_eq!(convert(&live11(&[("ControlForeground", "#ffffff")])), None);
        assert_eq!(convert(&live11(&[("SurfaceBackground", "#zzzzzz")])), None);
        assert_eq!(convert(""), None);
    }

    /// Themes written for this test: a Live-like dark one, light, mid-grey with little contrast,
    /// saturated, and themes with only a background (light, mid, pure white, pure mid-grey).
    fn themes() -> Vec<(&'static str, Vec<(&'static str, &'static str)>)> {
        vec![
            (
                "dark",
                vec![
                    ("SurfaceBackground", "#363636"),
                    ("ControlForeground", "#b5b5b5"),
                    ("Desktop", "#1e1e1e"),
                    ("SurfaceHighlight", "#444444"),
                    ("ControlBackground", "#1e1e1e"),
                    ("ChosenDefault", "#ffad56"),
                    ("ChosenAlternative", "#03c3d5"),
                    ("TextDisabled", "#757575"),
                    ("ViewControlOff", "#5c5c5c"),
                    ("ChosenPreListen", "#5480e4"),
                    ("LearnMidi", "#6a55ec"),
                ],
            ),
            (
                "light",
                vec![
                    ("SurfaceBackground", "#d7d7d7"),
                    ("ControlForeground", "#202020"),
                    ("Desktop", "#bdbdbd"),
                    ("SurfaceHighlight", "#e8e8e8"),
                    ("ControlBackground", "#f0f0f0"),
                    ("ChosenDefault", "#ff9f1a"),
                    ("ChosenAlternative", "#00b5c4"),
                    ("TextDisabled", "#a0a0a0"),
                    ("ViewControlOff", "#c0c0c0"),
                    ("ChosenPreListen", "#ffd000"),
                    ("LearnMidi", "#ff60ff"),
                ],
            ),
            (
                "mid-grey",
                vec![
                    ("SurfaceBackground", "#808080"),
                    ("ControlForeground", "#909090"),
                    ("Desktop", "#787878"),
                    ("SurfaceHighlight", "#888888"),
                    ("ControlBackground", "#707070"),
                    ("ChosenDefault", "#a08060"),
                    ("ChosenAlternative", "#608090"),
                    ("TextDisabled", "#858585"),
                ],
            ),
            (
                "saturated",
                vec![
                    ("SurfaceBackground", "#1030a0"),
                    ("ControlForeground", "#ffff00"),
                    ("Desktop", "#001060"),
                    ("SurfaceHighlight", "#2050d0"),
                    ("ControlBackground", "#000830"),
                    ("ChosenDefault", "#ff0000"),
                    ("ChosenAlternative", "#00ff00"),
                    ("ChosenPreListen", "#0000ff"),
                    ("LearnMidi", "#ff00ff"),
                ],
            ),
            (
                // The light theme of the visual review (a Live 10 file), whose lit toggles and
                // unlit segments could not be read.
                "review light",
                vec![
                    ("ControlForeground", "#141414"),
                    ("TextDisabled", "#8c8c8c"),
                    ("ControlBackground", "#e8e8e8"),
                    ("SurfaceHighlight", "#d6dee6"),
                    ("SurfaceBackground", "#c4c4c4"),
                    ("Desktop", "#b0b0b0"),
                    ("ChosenDefault", "#ffaa00"),
                    ("ChosenAlternative", "#6ebefa"),
                ],
            ),
            ("only light", vec![("SurfaceBackground", "#f4f4f4")]),
            ("only mid", vec![("SurfaceBackground", "#777777")]),
            ("white", vec![("SurfaceBackground", "#ffffff")]),
            ("pure mid-grey", vec![("SurfaceBackground", "#808080")]),
        ]
    }

    /// The backgrounds of the surfaces.
    fn surfaces(t: &Theme) -> [Rgb; 5] {
        [t.win_bg, t.strip_bg, t.strip_sel, t.panel, t.field]
    }

    /// Lowest contrast of `c` on the surfaces.
    fn worst(t: &Theme, c: Rgb) -> f32 {
        surfaces(t).iter().map(|&s| contrast(c, s)).fold(f32::MAX, f32::min)
    }

    /// Every colour of an imported theme reaches the contrast of its role, on light, mid-grey,
    /// saturated and dark themes alike. Only the fills under labels (`teal` and `off` under the
    /// text, `orange`, `amber` and `solo` under black) can stay below 3:1 on the surfaces, where
    /// no lightness also keeps the label on them at 4.5:1; the RL-2A's unlit segments (`off`)
    /// and meter colours keep 1.5:1 on the field.
    #[test]
    fn imported_themes_reach_wcag_contrasts() {
        let mut short = Vec::new();
        for (name, cols) in themes() {
            let t = convert(&live11(&cols)).expect(name);
            for s in surfaces(&t).into_iter().chain([t.teal, t.off]) {
                assert!(contrast(t.text, s) >= MIN_TEXT, "{name}: text {:?} on {s:?}", t.text);
            }
            for (role, c) in [("dim", t.dim), ("cyan", t.cyan), ("map", t.map)] {
                assert!(worst(&t, c) >= MIN_MARK, "{name}: {role} {c:?} at {}", worst(&t, c));
            }
            // Black labels on lit buttons, and the RL-2A's segments on its field.
            for (role, c) in [("orange", t.orange), ("amber", t.amber), ("solo", t.solo)] {
                assert!(contrast(c, BLACK) >= MIN_TEXT, "{name}: black on {role} {c:?}");
            }
            for (role, c) in [("off", t.off), ("cyan", t.cyan), ("orange", t.orange)] {
                let ratio = contrast(c, t.field);
                assert!(ratio >= MIN_UNLIT, "{name}: {role} {c:?} on the field at {ratio}");
            }
            // Below 3:1 only where no lightness of the colour gives both it and the label on it
            // their contrast.
            for (role, c, label) in [
                ("teal", t.teal, t.text),
                ("off", t.off, t.text),
                ("orange", t.orange, BLACK),
                ("solo", t.solo, BLACK),
            ] {
                let both = |c: Rgb| worst(&t, c) >= MIN_MARK && contrast(label, c) >= MIN_TEXT;
                if worst(&t, c) < MIN_MARK {
                    assert!(lighten(c, Side::Either, both).is_none(), "{name}: {role} {c:?}");
                    short.push((name, role));
                }
            }
            assert_eq!(t.amber, t.orange, "{name}");
        }
        // Themes whose surfaces leave too little room between them and the text.
        let tight = ["dark", "light", "saturated", "review light"];
        // Light themes with a mid-tone surface: the black labels win over the 3:1 of their fills.
        let lit = |n: &str| n.contains("light");
        let want: Vec<_> = tight
            .iter()
            .flat_map(|&n| {
                let mut fills = vec![(n, "teal"), (n, "off")];
                if lit(n) {
                    fills.extend([(n, "orange"), (n, "solo")]);
                }
                fills
            })
            .collect();
        assert_eq!(short, want);
    }

    /// Colours change only in lightness: hue and saturation stay (up to 8-bit rounding), a
    /// colour that meets its rule is left as the mapping made it, and where the fills under the
    /// text cannot reach 3:1 they keep the mapping's colours.
    #[test]
    fn only_lightness_changes() {
        for (name, cols) in themes() {
            let text = live11(&cols);
            let (before, after) = (mapping(&text).unwrap(), convert(&text).unwrap());
            let pairs = |t: &Theme| {
                [
                    t.win_bg,
                    t.strip_bg,
                    t.strip_sel,
                    t.panel,
                    t.field,
                    t.text,
                    t.dim,
                    t.teal,
                    t.orange,
                    t.amber,
                    t.off,
                    t.cyan,
                    t.solo,
                    t.map,
                ]
            };
            for (a, b) in pairs(&before).into_iter().zip(pairs(&after)) {
                let ((h0, s0, _), (h1, s1, l1)) = (to_hsl(a), to_hsl(b));
                // Hue means little for a grey or a colour within a few steps of black or white.
                if a == b || s0 < 0.05 || !(0.04..=0.96).contains(&l1) {
                    continue;
                }
                let dh = (h0 - h1).abs().min(6.0 - (h0 - h1).abs());
                assert!(dh < 0.08, "{name}: hue of {a:?} -> {b:?}");
                assert!((s0 - s1).abs() < 0.08, "{name}: saturation of {a:?} -> {b:?}");
            }
            if matches!(name, "dark" | "light" | "saturated") {
                assert_eq!((after.teal, after.off), (before.teal, before.off), "{name}");
            }
        }
        // The Live-like dark theme needs only small pushes: its surfaces, text and the accents
        // that already read well are kept.
        let text = live11(&themes()[0].1);
        let (before, after) = (mapping(&text).unwrap(), convert(&text).unwrap());
        assert_eq!(surfaces(&after), surfaces(&before));
        assert_eq!(
            (after.text, after.orange, after.cyan),
            (before.text, before.orange, before.cyan)
        );
        assert_ne!(after.dim, before.dim);
    }

    #[test]
    fn lighten_moves_lightness_the_least_needed() {
        let ok = |c: Rgb| contrast(c, WHITE) >= 4.5;
        assert_eq!(lighten([10, 20, 30], Side::Either, ok), Some([10, 20, 30]));
        // Orange on white goes darker, keeping its hue.
        let o = lighten(ORANGE, Side::Either, ok).unwrap();
        assert!(ok(o) && rel_lum(o) < rel_lum(ORANGE));
        assert!((to_hsl(o).0 - to_hsl(ORANGE).0).abs() < 0.05, "{o:?}");
        assert!(lighten(ORANGE, Side::Lighter, ok).is_none());
        // The nearest: one 8-bit step less would fail.
        let g = lighten([200, 200, 200], Side::Darker, ok).unwrap();
        assert!(ok(g) && !ok(g.map(|v| v + 1)), "{g:?}");
        for c in [[0, 0, 0], [255, 255, 255], [255, 0, 0], [3, 195, 213], [128, 64, 200]] {
            let (h, s, l) = to_hsl(c);
            assert_eq!(from_hsl(h, s, l), c);
        }
    }
}
