use super::{Editor, graph::ink, numeric::Field};
use crate::{
    builtin::eq::Eq,
    device::Processor,
    dsp::eq::{MAX_BANDS, Mode, Settings},
    model::EqAnalyzer,
    ui::style::{col, mono, theme},
};
use eframe::egui::{self, Align2, Color32, FontId, Id, Rect, Response, Sense, Ui, pos2, vec2};
use std::hash::Hash;

/// The bottom bar's hints, most useful first: as many whole hints as fit are shown, never
/// a cut one. All of them fit at 1000 pt; the hover tip holds the long form.
pub(super) const HINTS: [&str; 4] = ["Click: add a band.", "Drag: move.", "Right-click: more.", "Wheel: Q."];
const HINT_TIP: &str =
    "Click: add a band. Drag: move it. Right-click: more. Wheel: Q; with Ctrl: gain; with Alt: dynamic range.";

/// The leading hints that fit `width` at `font`, whole, joined by a space.
pub(super) fn hints(ui: &Ui, font: FontId, width: f32) -> String {
    let fits = |s: &str| {
        ui.painter()
            .layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE)
            .size()
            .x
            <= width
    };
    let mut shown = String::new();
    for hint in HINTS {
        let next = if shown.is_empty() {
            hint.to_owned()
        } else {
            format!("{shown} {hint}")
        };
        if !fits(&next) {
            break;
        }
        shown = next;
    }
    shown
}

/// Text size of the band bar, the band box and the bottom bar: one size for all three. A
/// caption too long for its cell at this size shows its short form instead (see
/// `Field::caption`), as the top bar's captions do.
pub(super) const BAR_FONT: f32 = 10.5;

/// Whether `text` fits a cell `width` points wide at `font`.
pub(super) fn fits(text: &str, width: f32, font: f32) -> bool {
    caption_width(text.chars().count(), font) <= width
}

/// Draws a caption centred in its cell at `font`. Only a caption with no shorter form that
/// still does not fit is made smaller, and never under 10 pt.
fn label(ui: &Ui, r: Rect, text: &str, color: Color32, font: f32) {
    let size = font
        .min((r.width() - 2.) / (text.chars().count() as f32 * 0.61))
        .max(TOP_FONT.0);
    ui.painter_at(r)
        .text(r.center(), Align2::CENTER_CENTER, text, mono(size), color);
}

/// `text` as it fits in `width` points in `font`: whole, or cut and ended with "…".
pub(super) fn elide(ui: &Ui, text: &str, font: FontId, width: f32) -> String {
    let fits = |s: String| ui.painter().layout_no_wrap(s, font.clone(), Color32::WHITE).size().x <= width;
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

/// A painted button: `off` when idle, the given colour when active. Ids come
/// from `id` so a button that moves with its band keeps its state.
pub(super) fn button(
    ui: &Ui,
    id: impl Hash + std::fmt::Debug,
    r: Rect,
    text: &str,
    active: Option<Color32>,
) -> Response {
    button_font(ui, id, r, text, active, BAR_FONT)
}

/// [`button`] with its caption at `font` points at most.
fn button_font(
    ui: &Ui,
    id: impl Hash + std::fmt::Debug,
    r: Rect,
    text: &str,
    active: Option<Color32>,
    font: f32,
) -> Response {
    let t = theme();
    let response = ui.interact(r, ui.scope_id().with(("eq-button", id)), Sense::click());
    ui.painter_at(r).rect_filled(r, 1., active.unwrap_or(col(t.off)));
    label(ui, r, text, active.map_or(col(t.text), |bg| ink(&t, bg)), font);
    response
}

/// A button with nothing to do: its caption dimmed, and it takes no click.
fn disabled(ui: &Ui, r: Rect, text: &str, font: f32) {
    let t = theme();
    ui.painter_at(r).rect_filled(r, 1., col(t.off));
    label(ui, r, text, col(t.dim), font);
}

/// Listen: true while the pointer button is held on it. The response carries the drag.
pub(super) fn hold(ui: &Ui, id: Id, r: Rect, text: &str) -> (bool, Response) {
    let t = theme();
    let response = ui.interact(r, id, Sense::drag());
    let held = response.is_pointer_button_down_on();
    let fill = col(if held { t.solo } else { t.off });
    ui.painter_at(r).rect_filled(r, 1., fill);
    label(ui, r, text, if held { ink(&t, fill) } else { col(t.text) }, BAR_FONT);
    (held, response)
}

/// A small "x" that deletes.
pub(super) fn cross(ui: &Ui, id: Id, r: Rect) -> bool {
    let t = theme();
    let response = ui.interact(r, id, Sense::click()).on_hover_text("Delete");
    let color = col(if response.hovered() { t.text } else { t.dim });
    ui.painter_at(r)
        .text(r.center(), Align2::CENTER_CENTER, "x", mono(13.), color);
    response.clicked()
}

/// A selectable entry that closes its menu when picked.
fn pick<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, choice: T, text: String) -> bool {
    let clicked = ui.selectable_label(*value == choice, text).clicked();
    if clicked {
        *value = choice;
        ui.close();
    }
    clicked
}

pub(super) const SPEEDS: [&str; 5] = ["Very Slow", "Slow", "Medium", "Fast", "Very Fast"];
pub(super) const RESOLUTIONS: [&str; 4] = ["Low", "Medium", "High", "Maximum"];

fn analyzer_menu(ui: &mut Ui, prefs: &mut EqAnalyzer) {
    ui.menu_button("Range", |ui| {
        for v in [60., 90., 120.] {
            pick(ui, &mut prefs.range, v, format!("{v} dB"));
        }
    });
    ui.menu_button("Resolution", |ui| {
        for (i, name) in RESOLUTIONS.iter().enumerate() {
            pick(ui, &mut prefs.res, i, (*name).into());
        }
    });
    ui.menu_button("Speed", |ui| {
        for (i, name) in SPEEDS.iter().enumerate() {
            pick(ui, &mut prefs.speed, i, (*name).into());
        }
    });
    ui.menu_button("Tilt", |ui| {
        for v in [0., 1.5, 3., 4.5, 6.] {
            pick(ui, &mut prefs.tilt, v, format!("{v} dB/oct"));
        }
    });
}

/// The top bar's buttons, left to right.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Top {
    Undo,
    Redo,
    Load,
    Reset,
    Zero,
    Natural,
    Linear,
    Resolution,
    Hq,
    Range,
}

/// Caption fonts of the top bar, in points: the bar shrinks its buttons before its text
/// gets smaller than the floor.
const TOP_FONT: (f32, f32) = (10., 12.);

/// Points `chars` monospace characters take at `font`, with a button's margin.
fn caption_width(chars: usize, font: f32) -> f32 {
    chars as f32 * font * 0.61 + 2.
}

/// The top bar laid out for one width. Positions are from the bar's top left.
#[derive(Debug)]
pub(super) struct TopLayout {
    /// One size for every button caption.
    pub(super) font: f32,
    pub(super) buttons: Vec<(Top, Rect, String)>,
    pub(super) readout: String,
    pub(super) readout_font: f32,
}

/// Lays out the top bar `width` points wide. The rule, in order:
/// 1. The specified layout at full size, with the full readout at 12 pt, when it fits.
/// 2. Else the buttons start at 62 instead of 100 and the readout is 10 pt; when that fits
///    the buttons keep their full size.
/// 3. Else the readout is shortened to "8/100  85.3 ms" and the buttons shrink to the room
///    left (to half size at most).
///
/// Each button then shows the longest of its captions that fits at 10 pt ("Load Pro-Q preset",
/// "Load preset", "Load"), and every caption is drawn at one size: the largest, at most 12 pt,
/// that fits them all.
pub(super) fn top_layout(width: f32, s: &Settings, range: i32, latency_ms: f64) -> TopLayout {
    let linear = s.mode == Mode::LinearPhase;
    let n = s.bands.len();
    let (full, short) = if latency_ms <= 0. {
        (
            format!("{n} / {MAX_BANDS} bands    No latency"),
            format!("{n}/{MAX_BANDS}  0 ms"),
        )
    } else {
        (
            format!("{n} / {MAX_BANDS} bands    Latency {latency_ms:.1} ms"),
            format!("{n}/{MAX_BANDS}  {latency_ms:.1} ms"),
        )
    };
    let end = if linear { 738. } else { 664. };
    let (lo, hi) = TOP_FONT;
    let room = |start: f32, text: &str, font: f32| width - start - caption_width(text.chars().count(), font) - 10.;
    let (start, readout, readout_font, k) = if room(100., &full, hi) >= end {
        (100., full, hi, 1.)
    } else if room(62., &full, lo) >= end {
        (62., full, lo, 1.)
    } else {
        let k = (room(62., &short, lo) / end).clamp(0.5, 1.);
        (62., short, lo, k)
    };
    let resolution = match s.resolution.min(4) {
        0 => vec!["Low"],
        1 => vec!["Medium", "Med."],
        2 => vec!["High"],
        3 => vec!["Very High", "V.High"],
        _ => vec!["Maximum", "Max."],
    };
    let range_long = format!("+-{range} dB");
    let range_short = format!("+-{range}");
    let mut specs: Vec<(Top, f32, f32, Vec<&str>)> = vec![
        (Top::Undo, 0., 40., vec!["Undo"]),
        (Top::Redo, 44., 40., vec!["Redo"]),
        (Top::Load, 88., 110., vec!["Load Pro-Q preset", "Load preset", "Load"]),
        (Top::Reset, 202., 44., vec!["Reset"]),
        (Top::Zero, 256., 84., vec!["Zero Latency", "Zero Lat.", "Zero"]),
        (Top::Natural, 344., 84., vec!["Natural Phase", "Natural", "Nat."]),
        (Top::Linear, 432., 84., vec!["Linear Phase", "Linear", "Lin."]),
    ];
    let mut x = 520.;
    if linear {
        specs.push((Top::Resolution, x, 70., resolution));
        x += 74.;
    }
    x += 6.;
    specs.push((Top::Hq, x, 84., vec!["Spectral HQ", "Spec. HQ", "HQ"]));
    specs.push((Top::Range, x + 88., 50., vec![&range_long, &range_short]));
    let rect = |x: f32, w: f32| Rect::from_min_size(pos2(start + x * k, 6.), vec2(w * k, 18.));
    // How far each button shortens: the first of its captions that fits at 10 pt.
    let mut levels: Vec<usize> = specs
        .iter()
        .map(|(_, x, w, captions)| {
            let w = rect(*x, *w).width();
            captions
                .iter()
                .position(|c| caption_width(c.chars().count(), lo) <= w)
                .unwrap_or(captions.len() - 1)
        })
        .collect();
    // The three phase modes are one choice and shorten together, as far as the longest needs.
    let phase = |which: Top| matches!(which, Top::Zero | Top::Natural | Top::Linear);
    let together = specs
        .iter()
        .zip(&levels)
        .filter(|((which, ..), _)| phase(*which))
        .map(|(_, level)| *level)
        .max()
        .unwrap_or(0);
    for ((which, ..), level) in specs.iter().zip(&mut levels) {
        if phase(*which) {
            *level = together;
        }
    }
    let buttons: Vec<(Top, Rect, String)> = specs
        .into_iter()
        .zip(levels)
        .map(|((which, x, w, captions), level)| (which, rect(x, w), captions[level].to_owned()))
        .collect();
    let font = buttons
        .iter()
        .map(|(_, r, c)| (r.width() - 2.) / (c.chars().count().max(1) as f32 * 0.61))
        .fold(hi, f32::min)
        .max(lo);
    TopLayout {
        font,
        buttons,
        readout,
        readout_font,
    }
}

impl Editor {
    pub(super) fn top(&mut self, ui: &Ui, rect: Rect, s: &mut Settings, eq: &Eq, now: f64) {
        let t = theme();
        let latency = eq.latency_samples() as f64 * 1000. / eq.sample_rate();
        let layout = top_layout(rect.width(), s, self.range, latency);
        ui.painter().text(
            rect.left_center() + vec2(6., 0.),
            Align2::LEFT_CENTER,
            "RL-EQ",
            mono(15.),
            col(t.orange),
        );
        let active = |on: bool| on.then(|| col(t.cyan));
        for (which, r, caption) in &layout.buttons {
            let r = r.translate(rect.min.to_vec2());
            let (on, tip) = match which {
                Top::Zero => (s.mode == Mode::ZeroLatency, None),
                Top::Natural => (s.mode == Mode::NaturalPhase, None),
                Top::Linear => (s.mode == Mode::LinearPhase, None),
                Top::Resolution => (
                    false,
                    Some(
                        "Linear phase resolution: higher is more exact in the lows, and holds the sound back longer. Click for the next.",
                    ),
                ),
                Top::Hq => (
                    s.spectral_hq,
                    Some(
                        "Spectral dynamics: off, they work with no latency. On, every FFT bin is its own band: finer, for about 21 ms of latency.",
                    ),
                ),
                _ => (false, None),
            };
            // Undo and Redo with nothing to step to look disabled and do nothing.
            let enabled = match which {
                Top::Undo => self.history.can(false),
                Top::Redo => self.history.can(true),
                _ => true,
            };
            if !enabled {
                disabled(ui, r, caption, layout.font);
                continue;
            }
            let mut response = button_font(ui, which, r, caption, active(on), layout.font);
            if let Some(tip) = tip {
                response = response.on_hover_text(tip);
            }
            if !response.clicked() {
                continue;
            }
            match which {
                Top::Undo => self.history_request = Some(false),
                Top::Redo => self.history_request = Some(true),
                Top::Load => self.load(now),
                Top::Reset => {
                    *s = Settings {
                        resolution: 0,
                        ..Settings::default()
                    };
                    self.selection.clear();
                }
                Top::Zero => s.mode = Mode::ZeroLatency,
                Top::Natural => s.mode = Mode::NaturalPhase,
                Top::Linear => s.mode = Mode::LinearPhase,
                Top::Resolution => s.resolution = (s.resolution.min(4) + 1) % 5,
                Top::Hq => s.spectral_hq = !s.spectral_hq,
                Top::Range => {
                    self.range = match self.range {
                        3 => 6,
                        6 => 12,
                        12 => 30,
                        _ => 3,
                    }
                }
            }
        }
        ui.painter().text(
            pos2(rect.right() - 6., rect.center().y),
            Align2::RIGHT_CENTER,
            layout.readout,
            mono(layout.readout_font),
            col(t.dim),
        );
    }
}

impl Editor {
    pub(super) fn bottom(&mut self, ui: &mut Ui, rect: Rect, s: &mut Settings, prefs: &mut EqAnalyzer) {
        let t = theme();
        let at = |x: f32, w: f32| Rect::from_min_size(rect.min + vec2(x, 6.), vec2(w, 18.));
        let on = |flag: bool, c: [u8; 3]| flag.then(|| col(c));
        if button(ui, "bypass", at(10., 54.), "Bypass", on(s.bypass, t.orange)).clicked() {
            s.bypass = !s.bypass;
        }
        if button(ui, "auto gain", at(70., 70.), "Auto Gain", on(s.auto_gain, t.cyan)).clicked() {
            s.auto_gain = !s.auto_gain;
        }
        for (x, w, field) in [
            (146., 110., Field::Scale),
            (262., 100., Field::Output),
            (396., 70., Field::Pan),
        ] {
            let value = match field {
                Field::Scale => &mut s.scale,
                Field::Output => &mut s.output,
                _ => &mut s.pan,
            };
            if let Some(v) = self.entry.field(ui, at(x, w), "eqb", field, *value) {
                *value = v;
            }
        }
        if button(ui, "invert", at(368., 22.), "Ø", on(s.invert, t.orange))
            .on_hover_text("Flip the output's phase")
            .clicked()
        {
            s.invert = !s.invert;
        }
        let analyzer = button(ui, "analyzer", at(482., 64.), "Analyzer", None);
        egui::Popup::menu(&analyzer).show(|ui| analyzer_menu(ui, prefs));
        if button(ui, "freeze", at(552., 50.), "Freeze", on(self.analyzer.freeze, t.cyan))
            .on_hover_text("Holds the loudest the spectrum has been, as a line over it. Click again to let go.")
            .clicked()
        {
            self.analyzer.freeze = !self.analyzer.freeze;
        }
        // A status message takes the hints' place and is cut to the space left, never clipped
        // mid-letter by the window edge. The hints drop whole, from the last.
        let x = rect.left() + 614.;
        let room = rect.right() - 6. - x;
        let text = match &self.status {
            Some((msg, _)) => elide(ui, msg, mono(BAR_FONT), room),
            None => hints(ui, mono(BAR_FONT), room),
        };
        let drawn = ui.painter_at(rect).text(
            pos2(x, rect.center().y),
            Align2::LEFT_CENTER,
            text,
            mono(BAR_FONT),
            col(t.dim),
        );
        if self.status.is_none() {
            ui.interact(drawn, ui.scope_id().with("eq-hints"), Sense::hover())
                .on_hover_text(HINT_TIP);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(mode: Mode, resolution: usize) -> Settings {
        Settings {
            bands: vec![Default::default(); 8],
            mode,
            resolution,
            ..Settings::default()
        }
    }

    /// Every caption fits its button at the one font, which is never under 10 pt, and the
    /// buttons and the readout never overlap.
    fn check(l: &TopLayout, width: f32) {
        assert!(l.font >= TOP_FONT.0 && l.font <= TOP_FONT.1, "{l:?}");
        assert!(l.readout_font >= TOP_FONT.0);
        let mut right = 51.;
        for (which, r, caption) in &l.buttons {
            assert!(r.left() >= right, "{which:?} overlaps: {l:?}");
            right = r.right();
            assert!(
                caption_width(caption.chars().count(), l.font) <= r.width() + 1e-3,
                "{which:?} '{caption}' at {} in {}",
                l.font,
                r.width()
            );
        }
        let readout = caption_width(l.readout.chars().count(), l.readout_font);
        assert!(right + 4. <= width - 6. - readout, "readout overlaps: {l:?}");
    }

    #[test]
    fn the_three_phase_modes_shorten_together() {
        let forms = [
            ["Zero Latency", "Zero Lat.", "Zero"],
            ["Natural Phase", "Natural", "Nat."],
            ["Linear Phase", "Linear", "Lin."],
        ];
        for (mode, resolution) in [(Mode::ZeroLatency, 0), (Mode::NaturalPhase, 0), (Mode::LinearPhase, 3)] {
            for width in (760..=1200).step_by(4) {
                let l = top_layout(width as f32, &settings(mode, resolution), 12, 85.3);
                let levels: Vec<usize> = l
                    .buttons
                    .iter()
                    .filter_map(|(_, _, c)| forms.iter().find_map(|f| f.iter().position(|x| x == c)))
                    .collect();
                assert_eq!(levels.len(), 3, "{mode:?} at {width}: {l:?}");
                assert!(levels.iter().all(|&i| i == levels[0]), "{mode:?} at {width}: {l:?}");
            }
        }
    }
    #[test]
    fn top_bar_at_the_minimum_width_in_every_mode() {
        for (mode, resolution) in [
            (Mode::ZeroLatency, 0),
            (Mode::NaturalPhase, 0),
            (Mode::LinearPhase, 0),
            (Mode::LinearPhase, 1),
            (Mode::LinearPhase, 3),
            (Mode::LinearPhase, 4),
        ] {
            for range in [3, 12, 30] {
                let l = top_layout(760., &settings(mode, resolution), range, 85.3);
                check(&l, 760.);
                // Shortened, never dropped: every button keeps a caption.
                assert!(l.buttons.iter().all(|(_, _, c)| !c.is_empty()));
            }
        }
        let linear = top_layout(760., &settings(Mode::LinearPhase, 3), 12, 85.3);
        let captions: Vec<_> = linear.buttons.iter().map(|(_, _, c)| c.as_str()).collect();
        assert_eq!(
            captions,
            [
                "Undo",
                "Redo",
                "Load preset",
                "Reset",
                "Zero Lat.",
                "Natural",
                "Linear",
                "Very High",
                "Spec. HQ",
                "+-12"
            ]
        );
        assert_eq!(linear.readout, "8/100  85.3 ms");
    }

    #[test]
    fn top_bar_at_full_width_uses_full_captions_in_one_size() {
        for mode in [Mode::ZeroLatency, Mode::NaturalPhase, Mode::LinearPhase] {
            let l = top_layout(1000., &settings(mode, 4), 12, 0.);
            check(&l, 1000.);
            let captions: Vec<_> = l.buttons.iter().map(|(_, _, c)| c.as_str()).collect();
            assert!(captions.contains(&"Load Pro-Q preset") && captions.contains(&"Natural Phase"));
            assert!(captions.contains(&"Spectral HQ") && captions.contains(&"+-12 dB"));
            assert!(l.readout.ends_with("No latency"));
        }
        // Wide enough for the specified layout: the readout keeps its 12 pt.
        let l = top_layout(1200., &settings(Mode::ZeroLatency, 0), 12, 0.);
        assert_eq!((l.readout_font, l.buttons[0].1.left()), (12., 100.));
    }
}
