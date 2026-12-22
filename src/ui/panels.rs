//! Bodies of built-in device tiles: parameter rows, value bars, toggles, the IR Loader and
//! IR Capture buttons and texts. Spec: `ui-devices` (built-in panels) and
//! `fx-ir` sections 2.8 and 2.13.
use super::style::{col, mono, theme};
use super::widgets;
use super::{App, Cmd, DevLoc};
use crate::builtin::{self, ircapture, ircapture::IrCapture, irloader::IrLoader};
use crate::builtin::{
    gate::AdaptiveGate,
    tuner::StrobeTuner,
    voice::{LOOKAHEAD, VoiceCleaner},
};
use crate::device::{DevKind, DeviceRef, Param};
use crate::dsp::tuner;
use eframe::egui;
use egui::{Align2, Color32, Id, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Row pitch, row height and control width (ui-devices 2.5).
const PITCH: f32 = 17.0;
const ROW_H: f32 = 15.0;
const CTRL_W: f32 = 72.0;
/// Font size of labels, value texts and the status line.
const FONT: f32 = 10.5;
/// Pointer travel for the full range of a value bar; with Shift.
const DRAG_PX: f32 = 150.0;
const DRAG_PX_FINE: f32 = 600.0;

/// Hover text of the Strobe Tuner's A4 box.
const A4_TIP: &str = "What to tune to. Drag or type, double-click for 440 Hz.";
const HINT_CAPTURE: &str = "Use two: IR Capture, then the plugin to copy, then IR Capture. Click Capture IR on either.";

/// State owned by this module.
#[derive(Default)]
pub struct State {
    pub(super) levelers: super::device_windows::Windows<()>,
    pub(super) eqs: super::device_windows::Windows<super::eq::Editor>,
    /// Per-gate trigger level in dB and last display time.
    triggers: std::collections::HashMap<usize, (f32, f64)>,
    /// The value bar whose typed entry is open, with its edit buffer and whether it still has to
    /// take the keyboard focus.
    edit: Option<(Id, String, bool)>,
    /// The value bar being dragged and its unrounded position `t` (0..1), so that the stepped
    /// "rate" bar can move over several frames of small pointer moves.
    drag: Option<(Id, f32)>,
    /// An open "Load IR..." dialog: the IR Loader it is for and the channel its thread answers on.
    /// Weak, so that an open dialog keeps no device alive after it left its chain.
    dialog: Option<(Weak<crate::device::Device>, Receiver<Option<PathBuf>>)>,
}

/// Draws the panel of a built-in device. `rect` is the tile's body field
/// `(x0 + 4, y0 + 22) .. (x1 - 4, y1 - 4)`, which every position of the spec is measured from.
/// Sets `app.dirty` when a value changes.
pub fn show(app: &mut App, ui: &mut egui::Ui, rect: egui::Rect, dev: &DeviceRef, loc: DevLoc, sidechain: Option<u32>) {
    poll_dialog(app, ui);
    if dev.kind == DevKind::Leveler {
        app.dirty |= super::leveler::dashboard(ui, rect, dev);
        return;
    }
    let base = ui.scope_id().with(("panel", Arc::as_ptr(dev) as *const () as usize));
    if dev.kind == DevKind::Voice {
        if let Some(voice) = dev.imp.as_any().downcast_ref::<VoiceCleaner>() {
            voice_panel(app, ui, rect, base, dev, voice);
        }
        return;
    }
    let gate = dev.imp.as_any().downcast_ref::<AdaptiveGate>();
    if gate.is_some_and(|g| g.poll_learn().is_some()) {
        app.touch();
    }
    let params = dev.imp.params();
    let painter = ui.painter_at(rect);
    let t = theme();
    // The tuner draws its single control inside its own layout.
    let rows = if dev.kind == DevKind::Tuner { &[][..] } else { params };
    for (i, p) in rows.iter().enumerate() {
        let Some(row) = row_rect(rect, i) else { break };
        let label = painter.text(
            pos2(rect.left() + 4.0, row.center().y),
            Align2::LEFT_CENTER,
            p.name,
            mono(FONT),
            col(t.text),
        );
        let c = ctrl_rect(rect, row);
        let id = base.with(("fx", i));
        if is_toggle(p.unit) {
            // A toggle grows to the left, up to its label, to fit the wider of its two values
            // ("32-bit float"), so it neither clips them nor changes width when clicked.
            let need = [0.0, 1.0]
                .map(|v| {
                    let text = builtin::value_text(p.unit, v);
                    painter
                        .layout_no_wrap(text, mono(widgets::TEXT_PT), Color32::WHITE)
                        .size()
                        .x
                        + 6.0
                })
                .into_iter()
                .fold(c.width(), f32::max);
            let left = (c.right() - need).max(label.right() + 4.0).min(c.left());
            let c = Rect::from_min_max(pos2(left, c.top()), c.max);
            let v = p.get();
            if widgets::button(ui, c, &builtin::value_text(p.unit, v), v >= 0.5).clicked() {
                p.set(if v >= 0.5 { 0.0 } else { 1.0 });
                app.dirty = true;
            }
        } else if value_bar(app, ui, id, c, p, None) {
            app.dirty = true;
        }
    }
    match dev.kind {
        DevKind::Eq => super::eq::tile(&painter, rect, dev),
        DevKind::Gate => {
            if let Some(gate) = gate {
                gate_panel(app, ui, rect, gate, loc, sidechain);
            }
        }
        DevKind::Tuner => {
            if let Some(tuner) = dev.imp.as_any().downcast_ref::<StrobeTuner>() {
                strobe(&painter, rect, tuner.update_ui(Instant::now()));
                if let Some(p) = params.first() {
                    let (label, c) = a4_geometry(rect);
                    painter.text(
                        label,
                        Align2::LEFT_CENTER,
                        "A4",
                        egui::FontId::proportional(FONT),
                        col(t.dim),
                    );
                    if value_bar(app, ui, base.with("a4"), c, p, Some(A4_TIP)) {
                        app.dirty = true;
                    }
                }
                ui.ctx().request_repaint_after(Duration::from_millis(33));
            }
        }
        DevKind::IrLoader => ir_loader(app, ui, rect, dev),
        DevKind::IrCapture => ir_capture(ui, rect, dev),
        _ => {}
    }
}

/// Shared detector input picker. The outer option indicates a change, the inner one
/// is the chosen strip, track input (zero), or the device's default (None).
pub fn sidechain_combo(
    ui: &mut egui::Ui,
    id: Id,
    rect: Rect,
    label: &str,
    own_text: &str,
    current: Option<u32>,
    strips: &[(u32, String)],
) -> Option<Option<u32>> {
    ui.painter().text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        label,
        mono(FONT),
        col(theme().text),
    );
    let selected = match current {
        None => own_text,
        Some(0) => "Track input",
        Some(id) => strips.iter().find(|(i, _)| *i == id).map_or(own_text, |(_, name)| name),
    };
    let combo = Rect::from_min_max(pos2(rect.left() + 66.0, rect.top()), rect.max);
    let response = widgets::combo_frame(ui, id, combo, selected, true);
    let mut value = current;
    egui::Popup::menu(&response).width(combo.width()).show(|ui| {
        ui.set_min_width(combo.width());
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        ui.selectable_value(&mut value, None, own_text);
        ui.selectable_value(&mut value, Some(0), "Track input")
            .on_hover_text("This track before any of its devices");
        ui.separator();
        for (id, name) in strips {
            ui.selectable_value(&mut value, Some(*id), name)
                .on_hover_text("After its devices, before its fader");
        }
    });
    (value != current).then_some(value)
}

// Shrink the pitch with the scrolling device row so the last controls stay usable.
fn voice_row(f: Rect, row: usize) -> Option<Rect> {
    let pitch = ((f.height() - 3.) / 5.).min(PITCH);
    let top = f.top() + 3. + pitch * row as f32;
    let bottom = top + pitch - 2.;
    (bottom > top && bottom <= f.bottom())
        .then(|| Rect::from_min_max(pos2(f.left() + 4., top), pos2(f.right() - 4., bottom)))
}

fn voice_panel(app: &mut App, ui: &mut egui::Ui, f: Rect, id: Id, dev: &DeviceRef, voice: &VoiceCleaner) {
    if voice.poll_learn() {
        app.dirty = true;
    }
    let t = theme();
    let painter = ui.painter_at(f);
    let width = (f.width() - 16.) / 2.;
    for (row, column, i) in [
        (0, 0, 0),
        (0, 1, 2),
        (1, 0, 1),
        (1, 1, 3),
        (2, 0, 4),
        (2, 1, 5),
        (4, 0, LOOKAHEAD),
    ] {
        let Some(mut cell) = voice_row(f, row) else { continue };
        cell.min.x += column as f32 * (width + 8.);
        cell.set_width(width);
        let p = &dev.imp.params()[i];
        painter.text(cell.left_center(), Align2::LEFT_CENTER, p.name, mono(FONT), col(t.text));
        cell.min.x = cell.right() - CTRL_W;
        if value_bar(app, ui, id.with(("fx", i)), cell, p, None) {
            if i == LOOKAHEAD {
                // Engine sync rechecks latency and rebuilds sidechain delays when needed.
                app.touch();
            } else {
                app.dirty = true;
            }
        }
    }
    if let Some(row) = voice_row(f, 3) {
        voice_learn(app, ui, id, row, voice);
    }
    if let Some(row) = voice_row(f, 4) {
        let y = row.center().y;
        painter.text(
            pos2(f.center().x + 4., y),
            Align2::LEFT_CENTER,
            "Removing",
            mono(FONT),
            col(t.text),
        );
        let mut track = Rect::from_min_max(pos2(f.center().x + 66., y - 5.), pos2(row.right(), y + 5.));
        painter.rect_filled(track, 1., col(t.panel));
        let frac = (voice.removing() / -40.).clamp(0., 1.);
        if frac > 0. {
            track.min.x = track.right() - frac * track.width();
            painter.rect_filled(track, 1., col(t.orange));
        }
        if dev.is_on() && app.audio.is_some() && ui.is_rect_visible(f) {
            ui.ctx().request_repaint_after(Duration::from_millis(33));
        }
    }
}

fn voice_learn(app: &mut App, ui: &mut egui::Ui, id: Id, row: Rect, voice: &VoiceCleaner) {
    let t = theme();
    let remaining = voice.learn_remaining_secs();
    let listening = remaining.is_some();
    let mut button = row;
    button.set_width(76.);
    let label = if listening { "Listening" } else { "Learn Noise" };
    if widgets::button(ui, button, label, listening).clicked() && !listening {
        voice.start_learn();
    }
    let tones = voice.profile_tones();
    let text = if let Some(secs) = remaining {
        format!("Stay quiet: {} s", secs.ceil().max(1.) as u32)
    } else {
        match tones.as_deref() {
            None => "Finding the noise itself".into(),
            Some([]) => "Learned your room".into(),
            Some(hz) => format!("Learned, {} tones", hz.len()),
        }
    };
    let status = Rect::from_min_max(
        pos2(button.right() + 2., row.top()),
        pos2(row.right() - 18., row.bottom()),
    );
    let colour = if listening { t.orange } else { t.dim };
    ui.painter_at(status)
        .text(status.left_center(), Align2::LEFT_CENTER, text, mono(FONT), col(colour));
    if !listening {
        ui.interact(status, id.with("tones"), Sense::hover()).on_hover_ui(|ui| {
            match tones.as_deref() {
                None => ui.label(concat!(
                    "Click Learn Noise and stay quiet for 3 seconds, so it knows your room. ",
                    "Until then it treats the quietest moments as noise."
                )),
                Some([]) => ui.label(format!(
                    "It learned your room's noise in {} bands.",
                    voice.profile_bands()
                )),
                Some(freqs) => {
                    let list = freqs.iter().map(|hz| format!("{hz:.0}")).collect::<Vec<_>>().join(", ");
                    ui.label(format!("Steady tones it takes out, Hz: {list}"))
                }
            };
        });
    }
    if tones.is_some() {
        let mut forget = row;
        forget.min.x = forget.right() - 14.;
        let response = ui
            .interact(forget, id.with("forget"), Sense::click())
            .on_hover_text("Forget the noise");
        let colour = if response.hovered() { t.text } else { t.dim };
        ui.painter()
            .text(forget.center(), Align2::CENTER_CENTER, "x", mono(12.), col(colour));
        if response.clicked() {
            voice.forget_noise();
            app.dirty = true;
        }
    }
}

/// The first of `texts` (longest first) that fits `width` at `font`, else the last: a status
/// or hint takes a shorter wording rather than being cut at the edge of its tile.
fn fitting<'a>(painter: &egui::Painter, texts: &[&'a str], font: egui::FontId, width: f32) -> &'a str {
    let fits = |t: &str| {
        painter
            .layout_no_wrap(t.to_owned(), font.clone(), Color32::WHITE)
            .size()
            .x
            <= width
    };
    texts
        .iter()
        .copied()
        .find(|t| fits(t))
        .or(texts.last().copied())
        .unwrap_or_default()
}

fn gate_panel(app: &mut App, ui: &mut egui::Ui, f: Rect, gate: &AdaptiveGate, loc: DevLoc, sidechain: Option<u32>) {
    let t = theme();
    let (x0, x1, y0) = (f.left(), f.right(), f.top());
    let learning = gate.is_learning();
    let learn = Rect::from_min_size(pos2(x0 + 4.0, y0 + 20.0), vec2(76.0, 15.0));
    let label = if learning { "Listening" } else { "Learn Noise" };
    if widgets::button(ui, learn, label, learning).clicked() && !learning {
        gate.start_learn();
    }
    let (learned, freqs) = gate.profile_tones();
    let status_right = if learned && !learning { x1 - 18.0 } else { x1 - 4.0 };
    let status = Rect::from_min_max(pos2(x0 + 84.0, learn.top()), pos2(status_right, learn.bottom()));
    let (text, colour) = if learning {
        let seconds = gate.learn_remaining_secs().ceil().max(1.0) as u32;
        (format!("Don't play: {seconds} s"), t.orange)
    } else if learned {
        (format!("{} tones removed", freqs.len()), t.dim)
    } else {
        let hint = ["Mute the strings first", "Mute strings first"];
        (fitting(ui.painter(), &hint, mono(FONT), status.width()).into(), t.dim)
    };
    ui.painter_at(status)
        .text(status.left_center(), Align2::LEFT_CENTER, text, mono(FONT), col(colour));
    let id = ui.scope_id().with("gate");
    if learned && !learning {
        ui.interact(status, id.with("tones"), Sense::hover()).on_hover_ui(|ui| {
            if freqs.is_empty() {
                ui.label("No steady tones in your noise. The gate is set to its level.");
            } else {
                let tones = freqs.iter().map(|hz| format!("{hz:.0}")).collect::<Vec<_>>().join(", ");
                ui.label(format!("Hz: {tones}"));
            }
        });
        let forget = Rect::from_min_max(pos2(x1 - 16.0, learn.top()), pos2(x1 - 4.0, learn.bottom()));
        if widgets::button(ui, forget, "x", false)
            .on_hover_text("Forget the noise")
            .clicked()
        {
            gate.forget_noise();
            app.dirty = true;
        }
    }

    let row = Rect::from_min_max(pos2(x0 + 4.0, y0 + 37.0), pos2(x1 - 4.0, y0 + 54.0));
    let strips = app.sidechain_strip_choices(loc.strip);
    if let Some(new) = sidechain_combo(
        ui,
        id.with("source"),
        row,
        "Listens to",
        "Its own sound",
        sidechain,
        &strips,
    ) {
        app.queue(Cmd::SetSidechain(loc, new));
        gate.rebuild_bank_from_profile();
    }

    let (peak, gain, threshold) = gate.take_meters();
    let now = ui.input(|i| i.time);
    let level = app.panel_ui.trigger_level(gate as *const _ as usize, peak, now);
    let painter = ui.painter();
    let track = |label: &str, y: f32| {
        let rect = Rect::from_min_max(pos2(x0 + 66.0, y), pos2(x1 - 4.0, y + 10.0));
        painter.text(
            pos2(x0 + 4.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            mono(FONT),
            col(t.text),
        );
        painter.rect_filled(rect, 0.0, col(t.panel));
        rect
    };
    let trigger = track("Trigger", y0 + 56.0);
    let mut bar = trigger;
    bar.set_width(trigger.width() * (level + 90.0) / 90.0);
    painter.rect_filled(bar, 0.0, col(if gain > 0.5 { t.cyan } else { t.dim }));
    let mark = (20.0 * threshold.max(1e-9).log10() + 90.0) / 90.0;
    if mark > 0.0 {
        let x = trigger.left() + mark.min(1.0) * trigger.width();
        painter.vline(
            x,
            trigger.top() - 2.0..=trigger.bottom() + 2.0,
            Stroke::new(1.5, col(t.text)),
        );
    }
    let mut reduction = track("Reduction", y0 + 68.0);
    let db = if gain > 0.0 { 20.0 * gain.log10() } else { -70.0 };
    reduction.min.x = reduction.right() - reduction.width() * (db / -60.0).clamp(0.0, 1.0);
    painter.rect_filled(reduction, 0.0, col(t.orange));
    ui.ctx().request_repaint_after(Duration::from_millis(33));
}

impl State {
    fn trigger_level(&mut self, key: usize, peak: f32, now: f64) -> f32 {
        // After 90 / 40 seconds even a full-scale peak has decayed to the floor.
        self.triggers.retain(|_, (_, last)| now - *last < 2.25);
        let (level, last) = self.triggers.entry(key).or_insert((-90.0, now));
        let db = 20.0 * peak.max(1e-5).log10();
        *level = db.max(*level - 40.0 * (now - *last) as f32).clamp(-90.0, 0.0);
        *last = now;
        *level
    }
}

fn strobe(painter: &egui::Painter, rect: Rect, snap: tuner::Snapshot) {
    let t = theme();
    let inner = rect.shrink(6.0);
    let s = Rect::from_min_max(
        pos2(inner.left() + 84.0, inner.top()),
        pos2(inner.right(), inner.bottom() - 14.0),
    );
    let prop = egui::FontId::proportional;
    if snap.has_note {
        let colour = if snap.in_tune { t.orange } else { t.text };
        let lines = [
            (tuner::note_name(snap.note), 24.0, col(colour)),
            (tuner::format_cents(snap.cents), 13.0, col(t.text)),
            (tuner::format_hz(snap.hz), 9.5, col(t.dim)),
        ];
        readout_column(painter, rect, &lines);
    } else {
        painter.text(inner.min, Align2::LEFT_TOP, "--", mono(24.0), col(t.dim));
        // The prompt keeps clear of the strobe, 84 pt to the right: a shorter one where the
        // first does not fit.
        let prompt = fitting(painter, &["Pluck a string", "Play a note"], prop(FONT), 80.0);
        painter.text(
            inner.min + vec2(0.0, 31.0),
            Align2::LEFT_TOP,
            prompt,
            prop(FONT),
            col(t.dim),
        );
    }
    painter.rect_filled(s, 2.0, col(t.win_bg));
    let row_h = (s.height() - 4.0) / 3.0;
    let base = col(if snap.in_tune { t.orange } else { t.cyan });
    for (k, (period, width, alpha)) in tuner::STROBE_ROWS.into_iter().enumerate() {
        let y = s.top() + 2.0 + k as f32 * row_h;
        let colour = base.gamma_multiply(if snap.has_note { alpha } else { tuner::IDLE_ALPHA });
        let mut x = s.left() - period + period * snap.phase;
        while x < s.right() {
            let bar = Rect::from_min_max(
                pos2(x.max(s.left()), y + 1.0),
                pos2((x + width).min(s.right()), y + row_h - 1.0),
            );
            if bar.is_positive() {
                painter.rect_filled(bar, 0.0, colour);
            }
            x += period;
        }
    }
    painter.vline(
        s.center().x,
        s.y_range(),
        Stroke::new(1.0, col(t.text).gamma_multiply(0.3)),
    );
    let (status, colour) = if snap.in_tune {
        ("IN TUNE", t.orange)
    } else if snap.has_note && snap.cents < 0.0 {
        ("< FLAT", t.text)
    } else if snap.has_note && snap.cents > 0.0 {
        ("SHARP >", t.text)
    } else {
        ("NO SIGNAL", t.dim)
    };
    painter.text(
        pos2(s.left(), inner.bottom()),
        Align2::LEFT_BOTTOM,
        "FLAT",
        prop(9.5),
        col(t.dim),
    );
    painter.text(
        pos2(s.center().x, inner.bottom()),
        Align2::CENTER_BOTTOM,
        status,
        prop(FONT),
        col(colour),
    );
    painter.text(
        inner.right_bottom(),
        Align2::RIGHT_BOTTOM,
        "SHARP",
        prop(9.5),
        col(t.dim),
    );
}

/// Width of the tuner's left column, left of the strobe.
const READOUT_W: f32 = 78.0;

/// Draws mono lines (text, size, colour) down the tuner's left column, from the top to just
/// above the A4 box. When they do not fit, every size shrinks by the same factor, so the
/// reading is never painted over by the box nor cut by the strobe. Returns the text rects.
fn readout_column(painter: &egui::Painter, rect: Rect, lines: &[(String, f32, egui::Color32)]) -> Vec<Rect> {
    const GAP: f32 = 1.0;
    let inner = rect.shrink(6.0);
    let (_, a4) = a4_geometry(rect);
    let room = (a4.top() - 2.0 - inner.top()).max(0.0);
    let galleys = |k: f32| {
        lines
            .iter()
            .map(|(text, size, colour)| painter.layout_no_wrap(text.clone(), mono(size * k), *colour))
            .collect::<Vec<_>>()
    };
    let full = galleys(1.0);
    let height: f32 = full.iter().map(|g| g.size().y).sum::<f32>() + GAP * (lines.len() as f32 - 1.0);
    let width = full.iter().map(|g| g.size().x).fold(0.0, f32::max);
    let k = (room / height).min(READOUT_W / width).min(1.0);
    let shown = if k < 1.0 { galleys(k) } else { full };
    let mut y = inner.top();
    let mut rects = Vec::new();
    for g in shown {
        let r = Rect::from_min_size(pos2(inner.left(), y), g.size());
        y = r.bottom() + GAP * k;
        rects.push(r);
        painter.galley(r.min, g, egui::Color32::PLACEHOLDER);
    }
    rects
}

/// Left-centre anchor of the tuner's "A4" label and the 58 x 15 value box at the bottom left
/// of the tile's inner rect (the body inset by 6).
fn a4_geometry(rect: Rect) -> (Pos2, Rect) {
    let inner = rect.shrink(6.0);
    let c = Rect::from_min_max(
        pos2(inner.left() + 20.0, inner.bottom() - 15.0),
        pos2(inner.left() + 78.0, inner.bottom()),
    );
    (pos2(inner.left(), c.center().y), c)
}

/// Rect of parameter row `i`, or `None` when it does not fit in the field.
fn row_rect(f: Rect, i: usize) -> Option<Rect> {
    let top = f.top() + 3.0 + PITCH * i as f32;
    (top + ROW_H <= f.bottom()).then(|| Rect::from_min_max(pos2(f.left(), top), pos2(f.right(), top + ROW_H)))
}

/// The 72 x 15 control at the right of a row.
fn ctrl_rect(f: Rect, row: Rect) -> Rect {
    Rect::from_min_max(
        pos2(f.right() - 4.0 - CTRL_W, row.top()),
        pos2(f.right() - 4.0, row.bottom()),
    )
}

fn is_toggle(unit: &str) -> bool {
    matches!(unit, "on" | "fmt")
}

/// Filled share of a value bar, `(v - min) / (max - min)` clamped to 0..1.
fn fraction(v: f32, min: f32, max: f32) -> f32 {
    if max > min {
        ((v - min) / (max - min)).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Value at bar position `t`. The "rate" unit only takes whole values (its texts are a table),
/// and a frequency moves in steps of 0.1 Hz.
fn value_at(t: f32, p: &Param) -> f32 {
    let v = (p.min + t.clamp(0.0, 1.0) * (p.max - p.min)).clamp(p.min, p.max);
    match p.unit {
        "rate" => v.round(),
        "Hz" => ((v * 10.0).round() / 10.0).clamp(p.min, p.max),
        _ => v,
    }
}

/// New bar position after a vertical pointer move of `dy` points (positive downward).
fn drag_t(t: f32, dy: f32, fine: bool) -> f32 {
    (t - dy / if fine { DRAG_PX_FINE } else { DRAG_PX }).clamp(0.0, 1.0)
}

/// Text a typed entry starts with: the value text without a trailing " dB".
fn entry_text(unit: &str, v: f32) -> String {
    let s = builtin::value_text(unit, v);
    s.strip_suffix(" dB").map(str::to_string).unwrap_or(s)
}

/// Value of a typed entry, `None` when the text is not a number. A balance is typed in the
/// units of its text (50L .. 50R), so the number is divided by 50.
fn typed_value(text: &str, p: &Param) -> Option<f32> {
    let x = widgets::parse_value(text, p.unit)?;
    let x = if p.unit == "bal" { x / 50.0 } else { x };
    if x.is_nan() {
        return None;
    }
    let t = if p.max > p.min {
        ((x - p.min) / (p.max - p.min)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    Some(value_at(t, p))
}

/// The value bar of one parameter: drawing, drag, typed entry, double-click reset.
/// A `tip` is shown on hover. Every bar, the tuner's A4 box included, fills the share of its
/// value in `teal`: on the field-coloured body that fill is what marks it as editable.
/// Returns true when the value changed.
fn value_bar(app: &mut App, ui: &mut egui::Ui, id: Id, c: Rect, p: &Param, tip: Option<&str>) -> bool {
    let t = theme();
    let st = &mut app.panel_ui;
    let double = ui.input(|i| {
        i.pointer.button_double_clicked(egui::PointerButton::Primary)
            && i.pointer.interact_pos().is_some_and(|pos| c.contains(pos))
    });
    if let Some((eid, buf, first)) = st.edit.as_mut().filter(|e| e.0 == id) {
        let _ = eid;
        if double {
            st.edit = None;
            p.set(value_at(fraction(p.default, p.min, p.max), p));
            return true;
        }
        ui.painter().rect_filled(c, 1.0, col(t.field));
        ui.painter()
            .rect_stroke(c, 1.0, Stroke::new(1.0, col(t.dim)), StrokeKind::Inside);
        let edit = egui::TextEdit::singleline(buf)
            .font(mono(FONT))
            .text_color(col(t.text))
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::ZERO)
            .align(Align2::CENTER_CENTER)
            .desired_width(c.width());
        let r = ui.put(c, edit);
        if *first {
            r.request_focus();
            *first = false;
            return false;
        }
        // Enter, Escape and a click elsewhere all end with the focus lost; each commits.
        if r.lost_focus() || !r.has_focus() {
            let text = std::mem::take(buf);
            st.edit = None;
            if let Some(v) = typed_value(&text, p) {
                p.set(v);
                return true;
            }
        }
        return false;
    }

    let r = ui.interact(c, id, Sense::click_and_drag());
    let mut changed = false;
    if r.double_clicked() {
        p.set(value_at(fraction(p.default, p.min, p.max), p));
        st.edit = None;
        changed = true;
    } else if r.clicked() {
        st.edit = Some((id, entry_text(p.unit, p.get()), true));
    } else if r.dragged() {
        let start = match st.drag {
            Some((d, pos)) if d == id && !r.drag_started() => pos,
            _ => fraction(p.get(), p.min, p.max),
        };
        let fine = ui.input(|i| i.modifiers.shift);
        let pos = drag_t(start, r.drag_delta().y, fine);
        st.drag = Some((id, pos));
        let v = value_at(pos, p);
        if v != p.get() {
            p.set(v);
            changed = true;
        }
    } else if st.drag.is_some_and(|d| d.0 == id) {
        st.drag = None;
    }

    let v = p.get();
    let painter = ui.painter_at(c);
    painter.rect_filled(c, 1.0, col(t.field));
    let frac = fraction(v, p.min, p.max);
    if frac > 0.0 {
        let fill = Rect::from_min_max(c.min, pos2(c.left() + frac * c.width(), c.bottom()));
        painter.rect_filled(fill, 1.0, col(t.teal));
    }
    if r.hovered() || r.dragged() {
        painter.rect_stroke(c, 1.0, Stroke::new(1.0, col(t.dim)), StrokeKind::Inside);
    }
    painter.text(
        c.center(),
        Align2::CENTER_CENTER,
        builtin::value_text(p.unit, v),
        mono(FONT),
        col(t.text),
    );
    if let Some(tip) = tip {
        r.on_hover_text(tip);
    }
    changed
}

/// Left and right button of the IR panels' button row (fx-ir 2.8), in the slot of a fourth
/// row (4 pt higher than screen 24e) so the status line under them fits whole.
fn button_rects(f: Rect) -> (Rect, Rect) {
    let y = f.top() + 3.0 + PITCH * 3.0;
    let w = f.width() - 8.0;
    let l = Rect::from_min_max(pos2(f.left() + 4.0, y), pos2(f.left() + 4.0 + w / 2.0 - 2.0, y + ROW_H));
    let r = Rect::from_min_max(
        pos2(f.left() + 4.0 + w / 2.0 + 2.0, y),
        pos2(f.right() - 4.0, y + ROW_H),
    );
    (l, r)
}

/// Where the status line under the buttons starts, and the rect that clips it. Screen 24e put
/// it 4 px lower and cut it to two pixel rows at the bottom of the field; it now starts just
/// under the buttons, which sit in the fourth row's slot, so one whole line fits above the
/// field's bottom.
fn status_geometry(f: Rect) -> (Pos2, Rect) {
    let (l, _) = button_rects(f);
    (Pos2::new(f.left() + 4.0, l.bottom() + 1.0), f)
}

/// The status line under the buttons: font 10.5, `dim`, one line. A longer status ends in
/// "…" and shows whole on hover.
fn status_line(ui: &egui::Ui, f: Rect, text: String) {
    let (pos, clip) = status_geometry(f);
    let painter = ui.painter_at(clip);
    let mut job =
        egui::text::LayoutJob::single_section(text.clone(), egui::TextFormat::simple(mono(FONT), col(theme().dim)));
    job.wrap = egui::text::TextWrapping {
        max_width: f.width() - 8.0,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = painter.layout_job(job);
    let rect = Rect::from_min_size(pos, galley.size());
    let elided = galley.elided;
    painter.galley(pos, galley, col(theme().dim));
    if elided {
        ui.interact(
            rect,
            ui.scope_id().with(("status", pos.x as i32, pos.y as i32)),
            Sense::hover(),
        )
        .on_hover_text(text);
    }
}

fn ir_loader(app: &mut App, ui: &mut egui::Ui, f: Rect, dev: &DeviceRef) {
    let Some(ldr) = dev.imp.as_any().downcast_ref::<IrLoader>() else {
        return;
    };
    let (l, r) = button_rects(f);
    if widgets::button(ui, l, "Load IR...", false).clicked() && app.panel_ui.dialog.is_none() {
        app.panel_ui.dialog = open_dialog().map(|rx| (Arc::downgrade(dev), rx));
    }
    if widgets::button(ui, r, "IR Folder", false).clicked() {
        open_ir_folder();
    }
    status_line(ui, f, ldr.status_text());
}

fn ir_capture(ui: &mut egui::Ui, f: Rect, dev: &DeviceRef) {
    let Some(cap) = dev.imp.as_any().downcast_ref::<IrCapture>() else {
        return;
    };
    let (l, r) = button_rects(f);
    let busy = ircapture::is_capturing();
    let label = if busy { "Capturing..." } else { "Capture IR" };
    if widgets::button(ui, l, label, busy).clicked() && !busy {
        cap.start_capture();
    }
    if widgets::button(ui, r, "IR Folder", false).clicked() {
        open_ir_folder();
    }
    if busy {
        // The button text and the status follow the audio thread.
        ui.ctx().request_repaint();
    }
    let status = ircapture::status();
    status_line(
        ui,
        f,
        if status.is_empty() {
            HINT_CAPTURE.to_string()
        } else {
            status
        },
    );
}

/// "IR Folder": create the folder (errors ignored, fx-ir 2.12) and open it.
fn open_ir_folder() {
    let dir = crate::paths::ir_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = open::that_detached(&dir);
}

/// Opens the "Load IR..." file dialog on its own thread, so the UI and the engine keep running.
/// The answer (`None` = cancelled) arrives on the returned channel.
fn open_dialog() -> Option<Receiver<Option<PathBuf>>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let dir = crate::paths::ir_dir();
    std::thread::Builder::new()
        .name("ir-dialog".into())
        .spawn(move || {
            let mut d = rfd::FileDialog::new()
                .add_filter("Impulse responses (*.wav)", &["wav"])
                .add_filter("All files", &["*"]);
            // The folder is not created for the dialog (fx-ir 2.12).
            if dir.is_dir() {
                d = d.set_directory(&dir);
            }
            let _ = tx.send(d.pick_file());
        })
        .ok()
        .map(|_| rx)
}

/// Loads the file a finished "Load IR..." dialog returned.
fn poll_dialog(app: &mut App, ui: &egui::Ui) {
    if take_dialog_answer(app) {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
}

/// Takes the answer of an open "Load IR..." dialog, if it came; true while it is still open.
/// The file goes to the IR Loader the dialog was opened for only if that instance is still in
/// a chain: one that was deleted, or replaced by a new instance (its strip, rack, chain or
/// itself switched off and on again, a preset load), does not get it, since its state would
/// never be saved and its slot now holds another device.
fn take_dialog_answer(app: &mut App) -> bool {
    let Some((dev, rx)) = &app.panel_ui.dialog else {
        return false;
    };
    let path = match rx.try_recv() {
        Err(TryRecvError::Empty) => return true,
        Err(TryRecvError::Disconnected) | Ok(None) => None,
        Ok(Some(path)) => Some(path),
    };
    let dev = dev.upgrade().filter(|d| in_a_chain(app, d));
    app.panel_ui.dialog = None;
    if let (Some(path), Some(dev)) = (path, dev)
        && let Some(ldr) = dev.imp.as_any().downcast_ref::<IrLoader>()
    {
        ldr.load_picked(&path);
        app.dirty = true;
    }
    false
}

/// True if `dev` is a live device of some strip's chain (racks included).
fn in_a_chain(app: &App, dev: &DeviceRef) -> bool {
    let mut found = false;
    for c in &app.chans {
        crate::device::for_each(&c.live, &mut |d| found |= Arc::ptr_eq(d, dev));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        BUILTIN_IRCAPTURE, BUILTIN_IRLOADER, BUILTIN_LIMITER, BUILTIN_TUNER, BUILTIN_UTILITY, PluginDesc, Session,
    };
    use egui::vec2;

    /// Field of a 190 x 109 tile at (22, 625): the Limiter of screen 24b.
    fn field() -> Rect {
        Rect::from_min_max(pos2(26.0, 647.0), pos2(207.0, 729.0))
    }

    #[test]
    fn gate_peaks_decay_independently_at_40_db_per_second() {
        let mut state = State::default();
        assert_eq!(state.trigger_level(0, 0.0, 0.0), -90.0);
        assert_eq!(state.trigger_level(1, 2.0, 0.0), 0.0);
        assert_eq!(state.trigger_level(0, 0.1, 0.5), -20.0);
        assert_eq!(state.trigger_level(1, 0.0, 0.75), -30.0);
        assert_eq!(state.trigger_level(0, 0.0, 1.5), -60.0);
        assert_eq!(state.trigger_level(1, 0.0, 4.0), -90.0);
    }

    fn labels(output: &egui::FullOutput) -> Vec<&str> {
        output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn short_voice_tile_with_learn_forget_meter_and_lookahead() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        let desc = PluginDesc::builtin(crate::model::BUILTIN_VOICE, "Voice Cleaner");
        let dev = crate::device::load(&desc, 8000., 160).unwrap();
        let voice = dev.imp.as_any().downcast_ref::<VoiceCleaner>().unwrap();
        let loc = DevLoc {
            strip: 0,
            dev: 1,
            chain: None,
        };
        let mut f = Rect::from_min_size(pos2(20., 20.), vec2(322., 100.));
        assert_eq!(voice_row(f, 4).unwrap().height(), 15.);
        f.set_height(73.);
        let last = voice_row(f, 4).unwrap();
        assert_eq!((last.top(), last.bottom()), (79., 91.));
        assert!(voice_row(f, 5).is_none());
        let mut time = 0.;
        let mut step = |app: &mut App, events| {
            time += 0.05;
            let mut out = ctx.run_ui(input(events, time), |ui| show(app, ui, f, &dev, loc, None));
            out.textures_delta.clear();
            out
        };
        let idle = step(&mut app, vec![]);
        let text = labels(&idle);
        for p in dev.imp.params() {
            assert!(text.contains(&p.name));
        }
        assert!(text.contains(&"Finding the noise itself") && text.contains(&"Removing"));
        assert!(!text.contains(&"Listens to") && !text.contains(&"x"));
        let learn = pos2(55., 71.);
        step(&mut app, vec![egui::Event::PointerMoved(learn)]);
        step(&mut app, vec![press(learn, true), press(learn, false)]);
        for second in (1..=3).rev() {
            let frame = step(&mut app, vec![]);
            assert!(labels(&frame).contains(&"Listening"));
            assert!(labels(&frame).contains(&format!("Stay quiet: {second} s").as_str()));
            for _ in 0..50 {
                dev.imp.process(&mut [0.; 160], &mut [0.; 160]);
            }
        }
        let learned = step(&mut app, vec![]);
        assert!(labels(&learned).contains(&"Learned your room"));
        assert!(labels(&learned).contains(&"x") && app.dirty);
        let bands = voice.profile_bands();
        assert!(bands > 0 && bands != 27);
        let status = pos2(150., 71.);
        let tip = format!("It learned your room's noise in {bands} bands.");
        step(&mut app, vec![egui::Event::PointerMoved(status)]);
        assert!((0..40).any(|_| labels(&step(&mut app, vec![])).contains(&tip.as_str())));
        step(&mut app, vec![egui::Event::PointerGone]);
        let width = (f.right() - 4. - f.center().x - 66.) * voice.removing() / -40.;
        assert!(width > 0.);
        assert!(learned.shapes.iter().any(|s| matches!(&s.shape,egui::Shape::Rect(r)
            if r.rect.right()==f.right()-4. && r.rect.height()==10. && (r.rect.width()-width).abs()<0.001)));
        step(&mut app, vec![egui::Event::PointerMoved(learn)]);
        step(&mut app, vec![press(learn, true), press(learn, false)]);
        let relearning = step(&mut app, vec![]);
        assert!(labels(&relearning).contains(&"Listening") && labels(&relearning).contains(&"x"));
        for _ in 0..150 {
            dev.imp.process(&mut [0.; 160], &mut [0.; 160]);
        }
        assert!(labels(&step(&mut app, vec![])).contains(&"Learned your room"));
        app.dirty = false;
        let forget = pos2(330., 71.);
        step(&mut app, vec![egui::Event::PointerMoved(forget)]);
        step(&mut app, vec![press(forget, true), press(forget, false)]);
        assert!(app.dirty && voice.profile_tones().is_none());
        app.need_sync = false;
        let slider = pos2(140., 85.);
        step(&mut app, vec![egui::Event::PointerMoved(slider)]);
        step(&mut app, vec![press(slider, true)]);
        for i in 1..=4 {
            step(
                &mut app,
                vec![egui::Event::PointerMoved(slider - vec2(0., 5. * i as f32))],
            );
        }
        step(&mut app, vec![press(slider - vec2(0., 20.), false)]);
        assert!(app.need_sync && dev.imp.latency_samples() > 64);
    }

    #[test]
    fn gate_learn_and_forget() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        let desc = PluginDesc::builtin(crate::model::BUILTIN_GATE, "Adaptive Gate");
        let dev = crate::device::load(&desc, 8000.0, 160).unwrap();
        let gate = dev.imp.as_any().downcast_ref::<AdaptiveGate>().unwrap();
        let loc = DevLoc {
            strip: 0,
            dev: 1,
            chain: None,
        };
        let f = Rect::from_min_size(pos2(20.0, 20.0), vec2(222.0, 83.0));
        let mut time = 0.0;
        let mut step = |app: &mut App, events| {
            time += 0.05;
            let mut out = ctx.run_ui(input(events, time), |ui| show(app, ui, f, &dev, loc, Some(0)));
            out.textures_delta.clear();
            out
        };
        let idle = step(&mut app, vec![]);
        for label in [
            "Noise Reduction",
            "Learn Noise",
            "Mute strings first",
            "Listens to",
            "Track input",
            "Trigger",
            "Reduction",
        ] {
            assert!(labels(&idle).contains(&label), "{label}");
        }
        let learn = pos2(55.0, 45.0);
        step(&mut app, vec![egui::Event::PointerMoved(learn)]);
        step(&mut app, vec![press(learn, true), press(learn, false)]);
        let listening = step(&mut app, vec![]);
        assert!(labels(&listening).contains(&"Listening"));
        assert!(labels(&listening).contains(&"Don't play: 3 s"));
        for _ in 0..150 {
            dev.imp.process(&mut [0.01; 160], &mut [0.01; 160]);
        }
        step(&mut app, vec![]);
        assert!(gate.profile_tones().0);
        assert!(app.dirty && app.need_sync);
        app.dirty = false;
        let forget = pos2(232.0, 45.0);
        step(&mut app, vec![egui::Event::PointerMoved(forget)]);
        step(&mut app, vec![press(forget, true), press(forget, false)]);
        assert!(!gate.profile_tones().0);
        assert!(app.dirty);
    }

    /// Text rects of one frame, with their texts.
    fn text_rects(output: &egui::FullOutput) -> Vec<(String, Rect)> {
        output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => {
                    Some((t.galley.text().to_string(), Rect::from_min_size(t.pos, t.galley.size())))
                }
                _ => None,
            })
            .collect()
    }

    /// The note, cents and frequency stay clear of the A4 row and of the strobe, whatever the
    /// size of the body and however long the reading.
    #[test]
    fn tuner_reading_never_meets_the_a4_box() {
        let ctx = egui::Context::default();
        let snap = tuner::Snapshot {
            has_note: true,
            note: 109,
            cents: -49.9,
            hz: 8869.8,
            ..Default::default()
        };
        for w in [240.0, crate::ui::devices::W_TUNER - 8.0, 420.0] {
            for h in (50..=130).step_by(4) {
                let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(w, h as f32));
                let inner = rect.shrink(6.0);
                let (_, a4) = a4_geometry(rect);
                let a4_row = Rect::from_min_max(pos2(inner.left(), a4.top() - 1.0), a4.right_bottom());
                let mut out = ctx.run_ui(input(vec![], 0.0), |ui| strobe(ui.painter(), rect, snap));
                out.textures_delta.clear();
                let texts = text_rects(&out);
                for line in ["C#8", "-49.9 c", "8869.8 Hz"] {
                    let (_, r) = texts.iter().find(|(t, _)| t == line).unwrap();
                    assert!(
                        !r.intersects(a4_row),
                        "{line} at {r:?} meets the A4 row {a4_row:?} ({w}x{h})"
                    );
                    assert!(
                        r.right() <= inner.left() + 84.0,
                        "{line} runs into the strobe ({w}x{h})"
                    );
                    assert!(r.top() >= inner.top(), "{line} above the body ({w}x{h})");
                }
            }
        }
    }

    #[test]
    fn tuner_readout_and_strobe_rows() {
        let ctx = egui::Context::default();
        let mut snap = tuner::Snapshot::default();
        for (cents, label) in [(0.0, "NO SIGNAL"), (-2.0, "< FLAT"), (2.0, "SHARP >"), (0.0, "IN TUNE")] {
            snap.cents = cents;
            snap.in_tune = snap.has_note && cents == 0.0;
            let mut out = ctx.run_ui(input(vec![], 0.0), |ui| {
                strobe(ui.painter(), Rect::from_min_size(Pos2::ZERO, vec2(322.0, 83.0)), snap);
            });
            out.textures_delta.clear();
            let text = labels(&out);
            assert!(text.contains(&label));
            assert!(!text.contains(&"A4 = 440 Hz"));
            assert!(snap.has_note || text.contains(&"Pluck a string") || text.contains(&"Play a note"));
            assert!(!snap.has_note || text.contains(&"A4"));
            let bars = out
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(r) if r.rect.width() <= 13.0 => Some(r.rect),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(bars.iter().filter(|b| b.left() == 90.0).count(), 3);
            assert!(bars.iter().all(|b| b.left() >= 90.0 && b.right() <= 316.0));
            snap.has_note = true;
            snap.note = 69;
            snap.hz = 440.0;
        }
    }

    #[test]
    fn rows_and_controls() {
        let f = field();
        let tops: Vec<f32> = (0..7).filter_map(|i| row_rect(f, i)).map(|r| r.top()).collect();
        // Four rows fit (y 650/667/684/701); Utility's Phase L, Phase R and Mute are not drawn.
        assert_eq!(tops, vec![650.0, 667.0, 684.0, 701.0]);
        let c = ctrl_rect(f, row_rect(f, 0).unwrap());
        assert_eq!((c.left(), c.right(), c.height()), (131.0, 203.0, 15.0));
        // IR button row (field 418..599): 422..506 and 511..595 as on screen 24e, but at
        // y 701..716, the fourth row's slot, 4 pt higher.
        let f2 = Rect::from_min_max(pos2(418.0, 647.0), pos2(599.0, 729.0));
        let (l, r) = button_rects(f2);
        assert_eq!((l.left(), l.right(), l.top(), l.bottom()), (422.0, 506.5, 701.0, 716.0));
        assert_eq!((r.left(), r.right()), (510.5, 595.0));
        // The status line (tile 625..734, field 647..730) starts at 717, clipped by the field.
        let f3 = Rect::from_min_max(pos2(418.0, 647.0), pos2(599.0, 730.0));
        let (pos, clip) = status_geometry(f3);
        assert_eq!((pos.x, pos.y, clip.bottom()), (422.0, 717.0, 730.0));
    }

    #[test]
    fn bar_maths() {
        let gain = Param::new("Gain", "dB", 0.0, 24.0, 0.0);
        assert_eq!(fraction(0.0, 0.0, 24.0), 0.0);
        assert_eq!(fraction(12.0, 0.0, 24.0), 0.5);
        assert_eq!(fraction(30.0, 0.0, 24.0), 1.0);
        assert_eq!(fraction(1.0, 1.0, 1.0), 0.0);
        // 150 px up covers the range; 600 px with Shift.
        assert_eq!(drag_t(0.0, -150.0, false), 1.0);
        assert_eq!(drag_t(0.0, -150.0, true), 0.25);
        assert_eq!(drag_t(0.5, 75.0, false), 0.0);
        assert_eq!(drag_t(0.5, 1000.0, false), 0.0);
        assert_eq!(value_at(0.5, &gain), 12.0);
        let rate = Param::new("Save At", "rate", 0.0, 5.0, 0.0);
        assert_eq!(value_at(0.29, &rate), 1.0);
        assert_eq!(value_at(0.31, &rate), 2.0);
        // Small moves accumulate in `t` and step the rate once enough travel is reached.
        let mut t = 0.0;
        for _ in 0..14 {
            t = drag_t(t, -1.0, false);
        }
        assert_eq!(value_at(t, &rate), 0.0);
        for _ in 0..2 {
            t = drag_t(t, -1.0, false);
        }
        assert_eq!(value_at(t, &rate), 1.0);
    }

    #[test]
    fn entry_texts() {
        assert_eq!(entry_text("dB", 0.0), "0.0");
        assert_eq!(entry_text("dB", -0.3), "-0.3");
        assert_eq!(entry_text("ms", 100.0), "100 ms");
        assert_eq!(entry_text("%", 100.0), "100 %");
        assert_eq!(entry_text("bal", -0.5), "25L");
        assert!(is_toggle("on") && is_toggle("fmt") && !is_toggle("rate") && !is_toggle("bal"));
    }

    fn devices() -> Vec<DeviceRef> {
        [BUILTIN_LIMITER, BUILTIN_UTILITY, BUILTIN_IRLOADER, BUILTIN_IRCAPTURE]
            .iter()
            .map(|p| crate::device::load(&PluginDesc::builtin(p, ""), 48000.0, 256).unwrap())
            .collect()
    }

    fn frame(ctx: &egui::Context, app: &mut App, devs: &[DeviceRef], input: egui::RawInput) {
        let out = ctx.run_ui(input, |ui| {
            for (k, d) in devs.iter().enumerate() {
                let x0 = 22.0 + 196.0 * k as f32;
                let f = Rect::from_min_max(pos2(x0 + 4.0, 647.0), pos2(x0 + 186.0, 729.0));
                show(
                    app,
                    ui,
                    f,
                    d,
                    DevLoc {
                        strip: 0,
                        dev: k,
                        chain: None,
                    },
                    None,
                );
            }
        });
        out.drop_without_applying_deltas();
    }

    fn input(events: Vec<egui::Event>, t: f64) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 760.0))),
            time: Some(t),
            events,
            ..Default::default()
        }
    }

    fn press(pos: Pos2, down: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: down,
            modifiers: Default::default(),
        }
    }

    /// Runs the four panels headless and drives the Limiter's Gain bar and Utility's Mono toggle.
    #[test]
    fn headless_panels() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        let devs = devices();
        let mut t = 0.0;
        let mut step = |app: &mut App, ev: Vec<egui::Event>| {
            t += 0.05;
            frame(&ctx, app, &devs, input(ev, t));
        };
        for _ in 0..3 {
            step(&mut app, vec![]);
        }
        assert!(!app.dirty);
        // Drag the Limiter's Gain bar (row 0, x 131..203, y 650..665) up by 75 px: half range.
        let at = pos2(160.0, 657.0);
        step(&mut app, vec![egui::Event::PointerMoved(at)]);
        step(&mut app, vec![press(at, true)]);
        for k in 1..=15 {
            step(
                &mut app,
                vec![egui::Event::PointerMoved(at - vec2(0.0, 5.0 * k as f32))],
            );
        }
        step(&mut app, vec![press(at - vec2(0.0, 75.0), false)]);
        let gain = &devs[0].imp.params()[0];
        // The few points before egui decides it is a drag are not counted.
        assert!(gain.get() > 10.0 && gain.get() <= 12.0, "{}", gain.get());
        assert!(app.dirty);
        // Double-click resets to the default.
        app.dirty = false;
        for _ in 0..2 {
            step(&mut app, vec![press(at, true)]);
            step(&mut app, vec![press(at, false)]);
        }
        step(&mut app, vec![]);
        assert_eq!(gain.get(), 0.0);
        assert!(app.dirty);
        assert!(app.panel_ui.edit.is_none());
        // Utility's Mono toggle (row 3, tile 2: x 327..399, y 701..716).
        let mono_at = pos2(360.0, 708.0);
        step(&mut app, vec![egui::Event::PointerMoved(mono_at)]);
        step(&mut app, vec![press(mono_at, true)]);
        step(&mut app, vec![press(mono_at, false)]);
        assert_eq!(devs[1].imp.params()[3].get(), 1.0);
        for _ in 0..3 {
            step(&mut app, vec![]);
        }
    }

    /// The A4 box looks like every other value bar: the share of its value filled in `teal`,
    /// which stands out from the field-coloured body in every built-in theme.
    #[test]
    fn tuner_a4_box_is_filled_like_the_other_value_bars() {
        let f = field();
        let (_, c) = a4_geometry(f);
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        let dev = crate::device::load(&PluginDesc::builtin(BUILTIN_TUNER, ""), 48000.0, 256).unwrap();
        let loc = DevLoc {
            strip: 0,
            dev: 0,
            chain: None,
        };
        let mut out = ctx.run_ui(input(vec![], 0.0), |ui| show(&mut app, ui, f, &dev, loc, None));
        out.textures_delta.clear();
        let share = (440.0 - 380.0) / 100.0 * c.width();
        let filled = out.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => {
                // Other tests change the theme meanwhile: the colour is checked below, per theme.
                r.rect.min == c.min && (r.rect.width() - share).abs() < 0.01 && r.fill.a() == 255
            }
            _ => false,
        });
        assert!(filled, "no filled share in the A4 box");
        for (name, t) in crate::ui::style::PRESETS {
            let ratio = crate::ui::style::contrast(col(t.teal), col(t.field));
            assert!(ratio >= 1.5, "{name}: the share is {ratio:.2}:1 on the body");
        }
    }

    /// The tuner's A4 box: geometry, text, drag in 0.1 Hz steps, double-click to 440 Hz, typing.
    #[test]
    fn tuner_a4_box() {
        let f = field();
        let (label, c) = a4_geometry(f);
        assert_eq!(label, pos2(32.0, 715.5));
        assert_eq!(c, Rect::from_min_max(pos2(52.0, 708.0), pos2(110.0, 723.0)));

        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        let devs = [crate::device::load(&PluginDesc::builtin(BUILTIN_TUNER, ""), 48000.0, 256).unwrap()];
        let a4 = &devs[0].imp.params()[0];
        let mut t = 0.0;
        let mut step = |app: &mut App, ev: Vec<egui::Event>| {
            t += 0.05;
            let out = ctx.run_ui(input(ev, t), |ui| {
                let loc = DevLoc {
                    strip: 0,
                    dev: 0,
                    chain: None,
                };
                show(app, ui, f, &devs[0], loc, None);
            });
            let texts = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            out.drop_without_applying_deltas();
            texts
        };
        let texts = step(&mut app, vec![]);
        assert!(texts.iter().any(|s| s == "A4") && texts.iter().any(|s| s == "440 Hz"));
        assert!(!texts.iter().any(|s| s == "A4 = 440 Hz"));

        let at = c.center();
        step(&mut app, vec![egui::Event::PointerMoved(at)]);
        step(&mut app, vec![press(at, true)]);
        for k in 1..=6 {
            step(
                &mut app,
                vec![egui::Event::PointerMoved(at - vec2(0.0, 5.0 * k as f32))],
            );
        }
        step(&mut app, vec![press(at - vec2(0.0, 30.0), false)]);
        let v = a4.get();
        assert!(v > 455.0 && v <= 460.0, "{v}");
        assert_eq!((v * 10.0).round() / 10.0, v);
        assert!(app.dirty);
        for _ in 0..2 {
            step(&mut app, vec![press(at, true)]);
            step(&mut app, vec![press(at, false)]);
        }
        step(&mut app, vec![]);
        assert_eq!(a4.get(), 440.0);
        assert_eq!(typed_value("432.54 Hz", a4), Some(432.5));
        assert_eq!(typed_value("1000", a4), Some(480.0));
        assert_eq!(typed_value("x", a4), None);
        assert_eq!(entry_text("Hz", 432.5), "432.5 Hz");
    }

    /// Answers a "Load IR..." dialog opened for `dev` with a file that does not exist; returns
    /// the IR Loader's status after the answer was taken.
    fn answer_dialog(app: &mut App, dev: &DeviceRef) -> String {
        let (tx, rx) = std::sync::mpsc::channel();
        app.panel_ui.dialog = Some((Arc::downgrade(dev), rx));
        assert!(take_dialog_answer(app), "no answer yet");
        tx.send(Some(PathBuf::from("/nonexistent/room.wav"))).unwrap();
        assert!(!take_dialog_answer(app));
        assert!(app.panel_ui.dialog.is_none());
        dev.imp.as_any().downcast_ref::<IrLoader>().unwrap().status_text()
    }

    #[test]
    fn load_ir_answer_goes_only_to_a_loader_still_in_its_chain() {
        let mut app = App::blank(Session::default());
        let ldr = crate::device::load(&PluginDesc::builtin(BUILTIN_IRLOADER, ""), 48000.0, 256).unwrap();
        app.chans[0].s.plugins = vec![PluginDesc::builtin(BUILTIN_IRLOADER, "IR Loader")];
        app.chans[0].live = vec![crate::device::Live::Dev(ldr.clone())];
        assert!(answer_dialog(&mut app, &ldr).contains("room.wav"));
        assert!(app.dirty);

        // Deleted, or replaced by a new instance: the file is dropped.
        app.dirty = false;
        let gone = crate::device::load(&PluginDesc::builtin(BUILTIN_IRLOADER, ""), 48000.0, 256).unwrap();
        assert_eq!(answer_dialog(&mut app, &gone), "No IR loaded");
        assert!(!app.dirty);

        // Inside a rack it is found too.
        app.chans[0].s.plugins = vec![PluginDesc::rack()];
        app.chans[0].live = vec![crate::device::Live::Rack(vec![vec![Some(gone.clone())]])];
        assert!(answer_dialog(&mut app, &gone).contains("room.wav"));

        // The dialog holds no reference: a dropped device is released, and its answer ignored.
        let (tx, rx) = std::sync::mpsc::channel();
        app.panel_ui.dialog = Some((Arc::downgrade(&ldr), rx));
        drop(ldr);
        tx.send(Some(PathBuf::from("/nonexistent/room.wav"))).unwrap();
        assert!(!take_dialog_answer(&mut app));
        assert!(app.panel_ui.dialog.is_none());
    }

    /// Texts drawn past the rect that clips them, which the eye sees cut.
    fn clipped(output: &egui::FullOutput) -> Vec<String> {
        output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => {
                    let drawn = t.galley.rect.translate(t.pos.to_vec2()).shrink(0.5);
                    (!s.clip_rect.contains_rect(drawn)).then(|| t.galley.text().to_owned())
                }
                _ => None,
            })
            .collect()
    }

    /// The gate's status is never cut at its tile's edge, from the narrowest gate tile up.
    #[test]
    fn gate_status_is_never_cut() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        let desc = PluginDesc::builtin(crate::model::BUILTIN_GATE, "Adaptive Gate");
        let dev = crate::device::load(&desc, 8000.0, 160).unwrap();
        let loc = DevLoc {
            strip: 0,
            dev: 1,
            chain: None,
        };
        for w in [crate::ui::devices::W_GATE - 8.0, 260.0, 320.0] {
            let f = Rect::from_min_size(pos2(20.0, 20.0), vec2(w, 83.0));
            let mut out = ctx.run_ui(input(vec![], 0.0), |ui| show(&mut app, ui, f, &dev, loc, Some(0)));
            out.textures_delta.clear();
            let hint = labels(&out)
                .into_iter()
                .find(|l| l.starts_with("Mute"))
                .map(str::to_owned)
                .expect("hint drawn");
            assert!(clipped(&out).is_empty(), "{w}: {:?}", clipped(&out));
            if w >= 320.0 {
                assert_eq!(hint, "Mute the strings first");
            }
        }
    }

    /// A toggle shows its whole value, "32-bit float" included, in the narrowest tile.
    #[test]
    fn toggle_values_are_never_cut() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        let loc = DevLoc {
            strip: 0,
            dev: 1,
            chain: None,
        };
        for (path, name) in [
            (crate::model::BUILTIN_IRCAPTURE, "IR Capture"),
            (crate::model::BUILTIN_IRLOADER, "IR Loader"),
        ] {
            let dev = crate::device::load(&PluginDesc::builtin(path, name), 48000.0, 256).unwrap();
            for v in [0.0, 1.0] {
                for p in dev.imp.params().iter().filter(|p| is_toggle(p.unit)) {
                    p.set(v);
                }
                let f = Rect::from_min_size(pos2(20.0, 20.0), vec2(crate::ui::devices::W_SMALL - 8.0, 83.0));
                let mut out = ctx.run_ui(input(vec![], 0.0), |ui| show(&mut app, ui, f, &dev, loc, None));
                out.textures_delta.clear();
                let values = ["32-bit float", "24-bit", "On", "Off"];
                let cut: Vec<String> = clipped(&out)
                    .into_iter()
                    .filter(|t| values.contains(&t.as_str()))
                    .collect();
                assert!(cut.is_empty(), "{name} at {v}: {cut:?}");
                // The value and its row's label stay apart.
                let texts = text_rects(&out);
                for (value, r) in texts.iter().filter(|(t, _)| values.contains(&t.as_str())) {
                    let label = texts
                        .iter()
                        .find(|(_, l)| (l.center().y - r.center().y).abs() < 2.0 && l.left() < r.left());
                    if let Some((label, l)) = label {
                        assert!(l.right() < r.left(), "{label} meets {value}");
                    }
                }
            }
        }
    }

    /// The IR panels' status line shows whole, one line under the buttons, in the narrowest
    /// tile at the device row's height; a longer status ends in "…".
    #[test]
    fn ir_status_line_is_never_cut() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        let loc = DevLoc {
            strip: 0,
            dev: 1,
            chain: None,
        };
        for (path, name, status) in [
            (crate::model::BUILTIN_IRLOADER, "IR Loader", "No IR loaded"),
            (crate::model::BUILTIN_IRCAPTURE, "IR Capture", "Use two"),
        ] {
            let dev = crate::device::load(&PluginDesc::builtin(path, name), 48000.0, 256).unwrap();
            // The field of a tile in the device row (109 pt tall: field 83).
            let f = Rect::from_min_size(pos2(20.0, 20.0), vec2(crate::ui::devices::W_SMALL - 8.0, 83.0));
            let mut out = ctx.run_ui(input(vec![], 0.0), |ui| show(&mut app, ui, f, &dev, loc, None));
            out.textures_delta.clear();
            assert!(clipped(&out).is_empty(), "{name}: {:?}", clipped(&out));
            let texts = text_rects(&out);
            let (line, r) = texts.iter().find(|(t, _)| t.starts_with(status)).expect(status);
            let (l, _) = button_rects(f);
            assert!(
                r.top() >= l.bottom() && r.bottom() <= f.bottom(),
                "{name}: {line:?} at {r:?}"
            );
            assert!(!line.contains('\n'), "{name}: one line");
        }
    }

    /// With no note, the tuner's prompt stays whole to the left of the strobe.
    #[test]
    fn tuner_prompt_keeps_clear_of_the_strobe() {
        let ctx = egui::Context::default();
        // The app's fonts: its proportional face is Hack too, wider than egui's default.
        ctx.set_fonts(crate::ui::style::fonts());
        for w in [240.0, crate::ui::devices::W_TUNER - 8.0, 420.0] {
            let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(w, 83.0));
            let strobe_left = rect.shrink(6.0).left() + 84.0;
            let mut out = ctx.run_ui(input(vec![], 0.0), |ui| {
                strobe(ui.painter(), rect, tuner::Snapshot::default());
            });
            out.textures_delta.clear();
            let texts = text_rects(&out);
            let (prompt, r) = texts
                .iter()
                .find(|(t, _)| t == "Pluck a string" || t == "Play a note")
                .expect("prompt drawn");
            assert!(
                r.right() <= strobe_left - 2.0,
                "{w}: {prompt:?} ends at {} under the strobe",
                r.right()
            );
        }
    }
}
