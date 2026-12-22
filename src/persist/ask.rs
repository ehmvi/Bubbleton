//! Ableton Live theme files (`.ask`). The file is searched as text for the colours Bubbleton
//! needs, which are then mapped onto a Bubbleton theme and pushed apart until text, surfaces and
//! accents stay readable on each other.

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
        let t = convert(&text).expect("theme");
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
        let t = convert(&live11(&[("SurfaceBackground", "#e0e0e0")])).expect("theme");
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
}
