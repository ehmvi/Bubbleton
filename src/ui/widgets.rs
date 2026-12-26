//! Widgets shared by the strip and the device panel.
//! Other modules use only what is declared here.
use super::style::{col, col_a, mono, semibold, theme};
use eframe::egui;
use egui::{Align2, Color32, CornerRadius, Id, Key, Rect, Sense, Stroke, StrokeKind};

/// Text size of buttons and value boxes.
pub const TEXT_PT: f32 = 10.5;
/// Text size of a value box (13 pt in Source Sans 3).
const VALUE_PT: f32 = 11.375;
/// Corner radius of fields and buttons.
const ROUND: f32 = 5.0;

/// The small text button used all over the UI (S, Post/Pre, toggles in panels, "x").
/// `active` draws the lit look. Returns the response of the click area.
pub fn button(ui: &mut egui::Ui, rect: egui::Rect, text: &str, active: bool) -> egui::Response {
    let t = theme();
    if active {
        button_colored(ui, rect, text, col(t.orange), Color32::BLACK)
    } else {
        button_colored(ui, rect, text, col(t.off), col(t.text))
    }
}

/// [`egui::Painter::text`] cut to `bounds`. The text gets a clip rectangle of its own only when
/// it sticks out: each new one costs a draw call and two buffer uploads in every frame.
#[allow(clippy::too_many_arguments)]
pub fn text_within(
    ui: &egui::Ui,
    bounds: Rect,
    pos: egui::Pos2,
    align: Align2,
    text: &str,
    font: egui::FontId,
    colour: Color32,
) {
    let p = ui.painter();
    let galley = p.layout_no_wrap(text.to_owned(), font, colour);
    let at = align.anchor_size(pos, galley.size()).min;
    if bounds.contains_rect(galley.mesh_bounds.translate(at.to_vec2())) {
        p.galley(at, galley, colour);
    } else {
        p.with_clip_rect(ui.clip_rect().intersect(bounds))
            .galley(at, galley, colour);
    }
}

/// [`button`] with explicit fill and label colours (the strip's solo "S" uses the `solo` fill).
pub fn button_colored(ui: &mut egui::Ui, rect: Rect, text: &str, fill: Color32, label: Color32) -> egui::Response {
    let id = rect_id(ui, "button", text, rect);
    let resp = ui.interact(rect, id, Sense::click());
    ui.painter().rect_filled(rect, ROUND.min(rect.height() * 0.3), fill);
    text_within(
        ui,
        rect,
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        mono(TEXT_PT),
        label,
    );
    resp
}

/// An id for a widget that has no model id: the caller's ui, a salt and the rect position.
fn rect_id(ui: &egui::Ui, salt: &str, text: &str, rect: Rect) -> Id {
    ui.scope_id()
        .with((salt, text, rect.min.x.round() as i64, rect.min.y.round() as i64))
}

/// Parses text typed into a value box ("-6", "-6.5 dB", "-inf", "50L", "c"). `unit` is the
/// control's unit ("dB", "ms", "%", "s", "bal", "pan"). `None` when it is not a value.
///
/// The result is in the units the box displays: "50L" gives -50 and "30r" gives 30 (the pan
/// and "bal" callers divide by 50), "c" gives 0, "inf" and "-inf" give -1000 (the callers clamp).
/// The rules are those of ui-strip 2.8; a trailing `unit` ("100 ms") is also accepted.
pub fn parse_value(text: &str, unit: &str) -> Option<f32> {
    let mut s = text.trim().to_lowercase();
    if let Some(r) = s.strip_suffix("db") {
        s = r.trim().to_string();
    }
    s = s.trim_end_matches('%').trim().to_string();
    let u = unit.to_lowercase();
    if !u.is_empty()
        && !matches!(u.as_str(), "db" | "%" | "pan" | "bal")
        && let Some(r) = s.strip_suffix(u.as_str())
    {
        s = r.trim().to_string();
    }
    match s.as_str() {
        "c" => return Some(0.0),
        "inf" | "-inf" => return Some(-1000.0),
        _ => {}
    }
    let (num, sign) = if let Some(r) = s.strip_suffix('r') {
        (r.trim(), 1.0)
    } else if let Some(r) = s.strip_suffix('l') {
        (r.trim(), -1.0)
    } else {
        (s.as_str(), 1.0)
    };
    let v: f32 = num.parse().ok()?;
    // A trailing L or R names the side, whatever sign was typed ("-50L" is 50 L, not 50 R).
    let v = if num.len() < s.len() { sign * v.abs() } else { v };
    v.is_finite().then_some(v)
}

/// True when `events` hold an Escape key press.
fn has_escape(events: &[egui::Event]) -> bool {
    events.iter().any(|e| {
        matches!(
            e,
            egui::Event::Key {
                key: Key::Escape,
                pressed: true,
                ..
            }
        )
    })
}

/// Escape pressed this frame, read from the raw events. A text field cannot use
/// `key_pressed`: egui drops the focus on Escape at the start of the pass, so the global
/// shortcut table (which runs before the field is drawn) consumes the key as action 16.
pub fn escape_pressed(ui: &egui::Ui) -> bool {
    ui.input(|i| has_escape(&i.raw.events))
}

/// What a [`value_box`] did this frame.
#[derive(Debug, Default)]
pub struct BoxOut {
    /// Drag this frame in box units: `-dy/150` (Shift `-dy/600`), so dragging up is positive.
    pub drag: f32,
    /// Double-clicked: the caller resets the value.
    pub reset: bool,
    /// A typed value was committed (already parsed, display units).
    pub typed: Option<f32>,
    /// Hovered or dragged (the caller may show a tooltip).
    pub hovered: bool,
}

/// A value box with drag, click-to-type and double-click (ui-strip 2.5 and 2.7). `fill`
/// draws the `teal` fill bar over that fraction of the width (send rows). `enabled = false`
/// only draws (MIDI Map Mode: the overlay takes the clicks).
pub fn value_box(
    ui: &mut egui::Ui,
    id: Id,
    rect: Rect,
    text: &str,
    fill: Option<f32>,
    unit: &str,
    enabled: bool,
) -> BoxOut {
    let t = theme();
    let mut out = BoxOut::default();
    let sense = if enabled {
        Sense::click_and_drag()
    } else {
        Sense::hover()
    };
    let resp = ui.interact(rect, id, sense);
    let p = ui.painter().clone();
    p.rect_filled(rect, ROUND, col(t.field));
    if let Some(f) = fill {
        let f = f.clamp(0.0, 1.0);
        if f > 0.0 {
            let r = Rect::from_min_max(rect.min, egui::pos2(rect.min.x + f * rect.width(), rect.max.y));
            p.rect_filled(r, ROUND, col(t.teal));
        }
    }
    out.hovered = resp.hovered() || resp.dragged();
    let editing: Option<String> = ui.data(|d| d.get_temp(id));
    if let Some(mut buf) = editing.filter(|_| enabled) {
        let pointer_dbl = ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary))
            && ui.rect_contains_pointer(rect);
        let escape = escape_pressed(ui);
        let te = egui::TextEdit::singleline(&mut buf)
            .id(id.with("edit"))
            .font(semibold(VALUE_PT))
            .text_color(col(t.text))
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::ZERO)
            .align(Align2::CENTER_CENTER)
            .desired_width(rect.width());
        let r = ui.put(rect, te);
        let enter = ui.input(|i| i.key_pressed(Key::Enter));
        if pointer_dbl {
            ui.data_mut(|d| d.remove::<String>(id));
            out.reset = true;
        } else if escape || enter || r.lost_focus() {
            ui.data_mut(|d| d.remove::<String>(id));
            if !escape {
                out.typed = parse_value(&buf, unit);
            }
        } else {
            ui.data_mut(|d| d.insert_temp(id, buf));
            r.request_focus();
        }
        return out;
    }
    if resp.hovered() || resp.dragged() {
        p.rect_stroke(rect, ROUND, Stroke::new(1.0, col(t.dim)), StrokeKind::Inside);
    }
    text_within(
        ui,
        rect,
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        semibold(VALUE_PT),
        col(t.text),
    );
    if !enabled {
        return out;
    }
    if resp.dragged() {
        let dy = resp.drag_delta().y;
        let fine = ui.input(|i| i.modifiers.shift);
        out.drag = -dy / if fine { 600.0 } else { 150.0 };
    }
    if resp.double_clicked() {
        out.reset = true;
    } else if resp.clicked() {
        let buf = text.strip_suffix(" dB").unwrap_or(text).to_string();
        ui.data_mut(|d| d.insert_temp(id, buf));
    }
    out
}

/// Rotary control for a normalised send or pan. A bipolar arc starts at the centre.
pub fn knob(
    ui: &mut egui::Ui,
    rect: Rect,
    id: Id,
    v: &mut f32,
    reset: f32,
    tooltip: &str,
    bipolar: bool,
) -> egui::Response {
    let mut resp = ui.interact(rect, id, Sense::click_and_drag());
    if resp.dragged() {
        let speed = if ui.input(|i| i.modifiers.shift) { 600.0 } else { 150.0 };
        *v = (*v - resp.drag_delta().y / speed).clamp(0.0, 1.0);
        resp.mark_changed();
    }
    if resp.double_clicked() {
        *v = reset;
        resp.mark_changed();
    }
    paint_knob(ui, rect, *v, bipolar);
    if resp.hovered() || resp.dragged() {
        resp.show_tooltip_text(tooltip);
    }
    resp
}

/// Paint without registering an interaction when the MIDI overlay owns the control.
pub(super) fn paint_knob(ui: &egui::Ui, rect: Rect, v: f32, bipolar: bool) {
    let t = theme();
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.5 - 1.5;
    let point = |f: f32| c + r * egui::Vec2::angled((1.5 * f + 0.75) * std::f32::consts::PI);
    let arc = |from: f32, to: f32, color| {
        let points = (0..=24).map(|i| point(from + (to - from) * i as f32 / 24.0)).collect();
        ui.painter().add(egui::Shape::line(points, Stroke::new(2.5, color)));
    };
    arc(0.0, 1.0, col_a(t.dim, 140));
    let start = if bipolar { 0.5 } else { 0.0 };
    if (v - start).abs() > 0.002 {
        arc(start, v, col(t.cyan));
    }
    ui.painter().line_segment([c, point(v)], Stroke::new(1.5, col(t.text)));
}

/// Rounded frame of a combo box with its text (truncated with "…") and the ▼ arrow.
/// Returns the click response; the caller opens the popup.
pub fn combo_frame(ui: &mut egui::Ui, id: Id, rect: Rect, text: &str, enabled: bool) -> egui::Response {
    let resp = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });
    let t = theme();
    // No border at rest, the hovered widget stroke of the style otherwise.
    let p = ui.painter();
    let radius = CornerRadius::same(ROUND as u8);
    p.rect_filled(rect, radius, col(t.field));
    if resp.hovered() && enabled {
        let stroke = ui.visuals().widgets.hovered.bg_stroke;
        p.rect_stroke(rect, radius, stroke, StrokeKind::Inside);
    }
    // Arrow: a ▼ about 9 wide, 5 high, near the right end (measured on screen 11).
    let c = egui::pos2(rect.max.x - 11.0, rect.center().y);
    let arrow_col = if crate::ui::style::is_light(&t) {
        col(t.dim)
    } else {
        Color32::from_rgb(0xD7, 0xD7, 0xD7)
    };
    p.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(c.x - 4.5, c.y - 2.5),
            egui::pos2(c.x + 4.5, c.y - 2.5),
            egui::pos2(c.x, c.y + 2.5),
        ],
        arrow_col,
        Stroke::NONE,
    ));
    let max_w = (rect.width() - 26.0).max(1.0);
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), mono(TEXT_PT), col(t.text));
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
    let galley = ui.ctx().fonts_mut(|f| f.layout_job(job));
    let pos = egui::pos2(rect.min.x + 5.0, rect.center().y - galley.size().y / 2.0);
    p.galley(pos, galley, col(t.text));
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn knob_frame(ctx: &egui::Context, v: &mut f32, bipolar: bool, shift: bool, mut events: Vec<egui::Event>) -> bool {
        events.insert(
            0,
            egui::Event::ModifiersChanged(egui::Modifiers {
                shift,
                ..Default::default()
            }),
        );
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        let mut changed = false;
        let mut out = ctx.run_ui(input, |ui| {
            let rect = Rect::from_center_size(egui::pos2(250.0, 250.0), egui::vec2(24.0, 24.0));
            let reset = if bipolar { 0.5 } else { 0.0 };
            changed |= knob(ui, rect, Id::unique("knob"), v, reset, "Level", bipolar).changed();
        });
        out.textures_delta.clear();
        changed
    }

    fn button_event(pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: egui::pos2(250.0, 250.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn knob_drag_and_fine_drag_clamp_in_both_modes() {
        for bipolar in [false, true] {
            let ctx = egui::Context::default();
            let mut v = 0.5;
            let moved = |y| egui::Event::PointerMoved(egui::pos2(250.0, y));
            knob_frame(&ctx, &mut v, bipolar, false, vec![moved(250.0)]);
            assert!(!knob_frame(&ctx, &mut v, bipolar, false, vec![button_event(true)]));
            assert!(knob_frame(&ctx, &mut v, bipolar, false, vec![moved(235.0)]));
            assert!((v - 0.6).abs() < 1e-6);
            assert!(knob_frame(&ctx, &mut v, bipolar, true, vec![moved(175.0)]));
            assert!((v - 0.7).abs() < 1e-6);
            knob_frame(&ctx, &mut v, bipolar, false, vec![moved(10.0)]);
            assert_eq!(v, 1.0);
            knob_frame(&ctx, &mut v, bipolar, false, vec![moved(400.0)]);
            assert_eq!(v, 0.0);
        }
    }

    #[test]
    fn knob_double_click_resets_send_and_pan() {
        for bipolar in [false, true] {
            let ctx = egui::Context::default();
            let mut v = 0.8;
            knob_frame(&ctx, &mut v, bipolar, false, vec![]);
            let click = || vec![button_event(true), button_event(false)];
            assert!(!knob_frame(&ctx, &mut v, bipolar, false, click()));
            assert_eq!(v, 0.8);
            assert!(knob_frame(&ctx, &mut v, bipolar, false, click()));
            assert_eq!(v, if bipolar { 0.5 } else { 0.0 });
        }
    }

    #[test]
    fn parser_rules() {
        assert_eq!(parse_value("-6", "dB"), Some(-6.0));
        assert_eq!(parse_value(" -6.5 dB ", "dB"), Some(-6.5));
        assert_eq!(parse_value("-6.5dB", "dB"), Some(-6.5));
        assert_eq!(parse_value("-inf", "dB"), Some(-1000.0));
        assert_eq!(parse_value("INF", "dB"), Some(-1000.0));
        assert_eq!(parse_value("c", "pan"), Some(0.0));
        assert_eq!(parse_value("C", "bal"), Some(0.0));
        assert_eq!(parse_value("50L", "pan"), Some(-50.0));
        assert_eq!(parse_value("30r", "bal"), Some(30.0));
        assert_eq!(parse_value("25 l", "pan"), Some(-25.0));
        assert_eq!(parse_value("-50L", "pan"), Some(-50.0));
        assert_eq!(parse_value("-50r", "pan"), Some(50.0));
        assert_eq!(parse_value("-50", "pan"), Some(-50.0));
        assert_eq!(parse_value("75 %", "%"), Some(75.0));
        assert_eq!(parse_value("75%%", "%"), Some(75.0));
        assert_eq!(parse_value("100 ms", "ms"), Some(100.0));
        assert_eq!(parse_value("2 s", "s"), Some(2.0));
        assert_eq!(parse_value("abc", "dB"), None);
        assert_eq!(parse_value("", "dB"), None);
        assert_eq!(parse_value("nan", "dB"), None);
        assert_eq!(parse_value("0.0", "dB"), Some(0.0));
    }

    #[test]
    fn escape_in_raw_events() {
        let key = |key, pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(has_escape(&[key(Key::A, true), key(Key::Escape, true)]));
        assert!(!has_escape(&[key(Key::Escape, false)]));
        assert!(!has_escape(&[key(Key::Enter, true)]));
        assert!(!has_escape(&[]));
    }
}
