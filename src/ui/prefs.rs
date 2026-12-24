//! Preferences window. Spec: `ui-preferences`, `audio-devices`
//! section 2.3, `midi` sections 2.2 and 2.7.
use super::{App, ops, style};
use crate::audio;
use crate::audio::programs::{Dir, OWN_DEVICE};
use crate::midi;
use crate::model::{Input, Kind, Out, Strip};
use crate::model::{Target, Theme};
use crate::persist;
use crate::shell::autostart;
use eframe::egui;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// How often the device lists are re-read while the window is open (listing talks to the
/// audio server, so not every frame).
const LIST_PERIOD: Duration = Duration::from_secs(2);
/// Width of the window: at first, and at least. The user stretches it from its corner.
const WIDTH: f32 = 420.0;
const MIN_WIDTH: f32 = 390.0;
/// Least height of the scrolled part, however low the window sits or the user folds it.
const MIN_BODY: f32 = 90.0;
/// Height of the title bar and of a section's header.
const HEAD_H: f32 = 34.0;
const SECTION_H: f32 = 31.0;
/// Height of a setting's row and its controls, and the width of its name.
const ROW_H: f32 = 22.0;
const NAME_W: f32 = 150.0;
/// Space kept between the window and the edges of the app.
const EDGE: f32 = 12.0;
/// The help of MIDI Map Mode.
const MAP_TIP: &str = "Click a blue control in the mixer, then press the button on your controller.";
/// Audio device rows and the texts of their empty choice. The empty output is the default
/// device of the system.
const INPUT_ROW: &str = "Microphone";
const NO_INPUT: &str = "None";
const OUTPUT_ROW: &str = "Headphones or Speakers";
const DEFAULT_OUTPUT: &str = "System default";
const FALLBACK_RATES: [u32; 3] = [44100, 48000, 96000];
const FALLBACK_BLOCKS: [usize; 4] = [64, 128, 256, 512];

/// The sections in display order: the app, then (after a gap) the sound.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Section {
    General,
    Appearance,
    Audio,
    PlugIns,
    Midi,
}

const SECTIONS: [(Section, &str); 5] = [
    (Section::General, "General"),
    (Section::Appearance, "Appearance"),
    (Section::Audio, "Audio"),
    (Section::PlugIns, "Plug-Ins"),
    (Section::Midi, "MIDI"),
];

/// State owned by this module.
pub struct State {
    /// `show_prefs` of the previous frame, to detect opening.
    was_open: bool,
    input_at_open: String,
    /// When the device lists were last read.
    listed: Option<Instant>,
    inputs: Vec<String>,
    outputs: Vec<String>,
    midi_ports: Vec<String>,
    /// Autostart state, read when the window opens and after each toggle.
    autostart: bool,
    /// The "Add plugin folder path" buffer.
    folder: String,
    /// Which of [`SECTIONS`] are unfolded.
    unfolded: [bool; SECTIONS.len()],
    width: f32,
    /// Height the user gave the window; `None` follows the content.
    height: Option<f32>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            was_open: false,
            input_at_open: String::new(),
            listed: None,
            inputs: Vec::new(),
            outputs: Vec::new(),
            midi_ports: Vec::new(),
            autostart: false,
            folder: String::new(),
            unfolded: SECTIONS.map(|(s, _)| s == Section::Audio),
            width: WIDTH,
            height: None,
        }
    }
}

/// Effects collected while drawing and applied after the window, like the original.
#[derive(Default)]
struct After {
    midi_changed: bool,
    rescan: bool,
    remove_map: Option<usize>,
    remove_dir: Option<usize>,
}

/// Shows the window while `app.show_prefs` is set.
pub fn show(app: &mut App, ui: &mut egui::Ui) {
    if !app.show_prefs {
        finish_input_change(app);
        return;
    }
    let now = Instant::now();
    if !app.prefs_ui.was_open {
        let st = &mut app.prefs_ui;
        st.was_open = true;
        st.input_at_open = app.sess.audio.wasapi_in.clone();
        st.midi_ports = audio::midi_inputs();
        st.autostart = autostart::enabled();
        st.listed = None;
    }
    if app.prefs_ui.listed.is_none_or(|t| now.duration_since(t) >= LIST_PERIOD) {
        let st = &mut app.prefs_ui;
        st.inputs = audio::devices(true).into_iter().map(|d| d.name).collect();
        st.outputs = audio::devices(false).into_iter().map(|d| d.name).collect();
        st.listed = Some(now);
    }
    // Keep the periodic refresh going while nothing else repaints.
    ui.ctx().request_repaint_after(LIST_PERIOD);

    let before = app.sess.audio.clone();
    let mut after = After::default();
    let open = window(app, ui.ctx(), &mut after);
    if !open {
        app.show_prefs = false;
    }

    if let Some(i) = after.remove_map
        && i < app.sess.maps.len()
    {
        app.sess.maps.remove(i);
        app.dirty = true;
    }
    // Spec 2.5: removing a folder sets no flag (no rescan, no dirty).
    if let Some(i) = after.remove_dir
        && i < app.sess.plugin_dirs.len()
    {
        app.sess.plugin_dirs.remove(i);
    }
    if after.rescan {
        app.start_scan();
    }
    if after.midi_changed {
        app.reopen_midi();
        app.dirty = true;
    }
    if app.sess.audio != before {
        app.restart_audio();
        app.dirty = true;
    }
    if !open {
        finish_input_change(app);
    }
}

// Device edits restart audio immediately. Apply the strip change only once,
// on closing Preferences, even if the user tried several microphones.
fn finish_input_change(app: &mut App) {
    if !std::mem::take(&mut app.prefs_ui.was_open)
        || !app.programs().supports(Dir::Rec)
        || app.sess.audio.wasapi_in.is_empty()
        || app.sess.audio.wasapi_in == app.prefs_ui.input_at_open
    {
        return;
    }
    add_mic(app, app.audio.as_ref().map_or(0, |b| b.info().in_ch));
}

fn add_mic(app: &mut App, channels: usize) {
    let external = |s: &Strip| s.kind == Kind::Track && !s.is_midi() && s.in_dev.is_empty() && s.input != Input::None;
    if app.chans.iter().any(|c| external(&c.s) && c.s.out_dev == OWN_DEVICE) {
        return;
    }
    app.begin_edits();
    for c in &mut app.chans {
        let s = &mut c.s;
        if external(s) && s.name.ends_with(" Audio") && s.plugins.is_empty() && s.out == Out::Master {
            Dir::Play.select(s);
        }
    }
    let mut mic = Strip::new(Kind::Track, "Mic", 0, app.n_returns());
    mic.input = if channels == 1 {
        Input::Mono(0)
    } else {
        Input::Stereo(0)
    };
    Dir::Rec.select(&mut mic);
    ops::insert_mic(app, mic);
    app.status =
        r#"Your microphone is on the "Mic" track. Pick "Mic" as the microphone in Discord and other programs."#.into();
}

/// Where the window first opens: under the menus, in the empty space between the tracks and
/// the returns when it fits there, so that the levels stay in view; else centred.
fn first_pos(content: egui::Rect, free: egui::Rangef, width: f32) -> egui::Pos2 {
    let x = if free.span() >= width {
        free.center()
    } else {
        content.center().x
    } - width / 2.0;
    egui::pos2(x.max(content.left()), content.top() + super::topbar::TOP_H + 16.0)
}

/// Draws the window; false once its close button was clicked.
fn window(app: &mut App, ctx: &egui::Context, after: &mut After) -> bool {
    let t = style::theme();
    let content = ctx.content_rect();
    let width = app.prefs_ui.width.min(content.width() - 2.0 * EDGE).max(MIN_WIDTH);
    let mut open = true;
    let frame = egui::Frame::window(&ctx.global_style())
        .inner_margin(0.0)
        .corner_radius(8.0)
        .fill(style::col(t.panel))
        .stroke(egui::Stroke::new(1.0, style::col(style::mix(t.panel, t.cyan, 0.72))))
        .shadow(egui::Shadow {
            offset: [0, 10],
            blur: 30,
            spread: 3,
            color: egui::Color32::from_black_alpha(if style::is_light(&t) { 51 } else { 128 }),
        });
    egui::Area::new(egui::Id::unique("Preferences"))
        .kind(egui::UiKind::Window)
        .default_pos(first_pos(content, app.mixer_ui.free_x(), width))
        .constrain(true)
        .show(ctx, |ui| {
            frame.show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                let top = ui.max_rect().top();
                let room = content.bottom() - EDGE - top;
                // An area offers its last size: without this, a folded window stays small.
                ui.set_max_height(room);
                open = title_bar(app, ui, &t);
                let height = app.prefs_ui.height.map_or(room, |h| h.min(room));
                let body = egui::ScrollArea::vertical()
                    .max_height((height - HEAD_H).max(MIN_BODY))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        egui::Frame::new().inner_margin(5.0).show(ui, |ui| {
                            for (i, (which, _)) in SECTIONS.iter().enumerate() {
                                if i > 0 {
                                    let gap = if *which == Section::Audio { 12.0 } else { 3.0 };
                                    ui.add_space(gap);
                                }
                                section(app, ui, i, after, &t);
                            }
                        });
                    });
                grip(app, ui, HEAD_H + body.content_size.y, &t);
            });
        });
    open
}

/// The title, "Fold all" and the close button. False once closed. The rest of the bar moves
/// the window.
fn title_bar(app: &mut App, ui: &mut egui::Ui, t: &Theme) -> bool {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), HEAD_H), egui::Sense::hover());
    let radius = egui::CornerRadius {
        nw: 8,
        ne: 8,
        sw: 0,
        se: 0,
    };
    ui.painter().rect_filled(rect, radius, style::col(t.strip_sel));
    ui.painter().text(
        rect.left_center() + egui::vec2(12.0, 0.0),
        egui::Align2::LEFT_CENTER,
        "Preferences",
        style::bold(13.0),
        style::col(t.text),
    );
    let colour = |r: &egui::Response| {
        if r.hovered() {
            style::col(t.text)
        } else {
            quiet(t, t.strip_sel)
        }
    };
    let close = egui::Rect::from_center_size(rect.right_center() - egui::vec2(18.0, 0.0), egui::Vec2::splat(24.0));
    let x = ui.interact(close, egui::Id::unique(("Preferences", "close")), egui::Sense::click());
    x.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Close"));
    let stroke = egui::Stroke::new(1.3, colour(&x));
    let cross = egui::Rect::from_center_size(close.center(), egui::Vec2::splat(10.0));
    ui.painter()
        .line_segment([cross.left_top(), cross.right_bottom()], stroke);
    ui.painter()
        .line_segment([cross.right_top(), cross.left_bottom()], stroke);

    let any = app.prefs_ui.unfolded.contains(&true);
    let text = if any { "Fold all" } else { "Open all" };
    let fold = egui::Rect::from_min_max(
        egui::pos2(close.left() - 64.0, close.top()),
        egui::pos2(close.left() - 2.0, close.bottom()),
    );
    let all = ui.interact(
        fold,
        egui::Id::unique(("Preferences", "fold_all")),
        egui::Sense::click(),
    );
    all.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
    ui.painter().text(
        fold.right_center() - egui::vec2(6.0, 0.0),
        egui::Align2::RIGHT_CENTER,
        text,
        style::mono(12.0),
        colour(&all),
    );
    if all.clicked() {
        app.prefs_ui.unfolded = [!any; SECTIONS.len()];
    }
    !x.clicked()
}

/// The corner that stretches the window. `full` is the height that shows everything.
fn grip(app: &mut App, ui: &mut egui::Ui, full: f32, t: &Theme) {
    let win = ui.min_rect();
    let corner = win.right_bottom();
    let rect = egui::Rect::from_min_max(corner - egui::Vec2::splat(14.0), corner);
    let r = ui
        .interact(rect, egui::Id::unique(("Preferences", "grip")), egui::Sense::drag())
        .on_hover_cursor(egui::CursorIcon::ResizeNwSe);
    if let Some(p) = r.interact_pointer_pos().filter(|_| r.dragged()) {
        let widest = (ui.ctx().content_rect().right() - EDGE - win.left()).max(MIN_WIDTH);
        app.prefs_ui.width = (p.x - win.left()).clamp(MIN_WIDTH, widest);
        let h = (p.y - win.top()).max(HEAD_H + MIN_BODY);
        // Past the content it follows the content again.
        app.prefs_ui.height = (h < full).then_some(h);
    }
    let stroke = egui::Stroke::new(1.0, style::col(t.dim));
    for d in [4.0, 8.0] {
        let c = corner - egui::Vec2::splat(3.0);
        ui.painter()
            .line_segment([c - egui::vec2(d, 0.0), c - egui::vec2(0.0, d)], stroke);
    }
}

/// `dim` made readable on `bg`: the names of the settings and the help texts.
fn quiet(t: &Theme, bg: [u8; 3]) -> egui::Color32 {
    style::col(style::with_contrast(t.dim, bg, 5.0))
}

fn quiet_text(s: impl Into<String>) -> egui::RichText {
    let t = style::theme();
    egui::RichText::new(s.into()).color(quiet(&t, t.strip_bg))
}

/// What a folded section says on the right, and whether it is a warning.
fn summary(app: &App, section: Section) -> (String, bool) {
    let st = &app.prefs_ui;
    match section {
        Section::General if st.autostart => ("Starts at login".into(), false),
        Section::General => ("Does not start at login".into(), false),
        Section::Appearance => (theme_label(&app.sess.theme, &style::theme()).to_owned(), false),
        Section::Audio => audio_summary(
            &app.sess.audio.wasapi_in,
            app.audio.as_ref().map(|b| b.info().latency_ms),
        ),
        Section::PlugIns if app.scanning => ("Scanning...".into(), false),
        Section::PlugIns => (count(app.sess.plugins.len(), "plugin"), false),
        Section::Midi => (midi_summary(&app.sess.midi_in, app.sess.maps.len()), false),
    }
}

fn audio_summary(mic: &str, latency_ms: Option<f64>) -> (String, bool) {
    let Some(ms) = latency_ms else {
        return ("No audio device".into(), true);
    };
    let name = if mic.is_empty() { "No microphone" } else { mic };
    (format!("{name}, {ms:.1} ms"), mic.is_empty())
}

fn midi_summary(inputs: &[String], maps: usize) -> String {
    let inputs = match inputs {
        [] => "No input".to_owned(),
        [one] => one.clone(),
        more => count(more.len(), "input"),
    };
    if maps == 0 {
        inputs
    } else {
        format!("{inputs}, {}", count(maps, "mapping"))
    }
}

fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Section `i` of [`SECTIONS`]: its header, and its settings while unfolded.
fn section(app: &mut App, ui: &mut egui::Ui, i: usize, after: &mut After, t: &Theme) {
    let (which, title) = SECTIONS[i];
    let mut fold = egui::collapsing_header::CollapsingState::load_with_default_open(
        ui.ctx(),
        egui::Id::unique(("Preferences", title)),
        false,
    );
    fold.set_open(app.prefs_ui.unfolded[i]);
    let bg = if fold.is_open() {
        t.strip_bg
    } else {
        style::mix(t.panel, t.strip_bg, 0.55)
    };
    egui::Frame::new()
        .fill(style::col(bg))
        .corner_radius(6.0)
        .show(ui, |ui| {
            if section_header(app, ui, which, title, fold.openness(ui.ctx()), t).clicked() {
                app.prefs_ui.unfolded[i] ^= true;
                ui.ctx().request_repaint();
            }
            fold.show_body_unindented(ui, |ui| {
                let margin = egui::Margin {
                    left: 25,
                    right: 11,
                    top: 3,
                    bottom: 12,
                };
                egui::Frame::new().inner_margin(margin).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    control_style(ui, t);
                    match which {
                        Section::General => general_section(app, ui),
                        Section::Appearance => appearance_section(app, ui),
                        Section::Audio => audio_section(app, ui),
                        Section::PlugIns => plugins_section(app, ui, after),
                        Section::Midi => midi_section(app, ui, after, t),
                    }
                });
            });
        });
}

fn section_header(
    app: &App,
    ui: &mut egui::Ui,
    which: Section,
    title: &str,
    openness: f32,
    t: &Theme,
) -> egui::Response {
    let size = egui::vec2(ui.available_width(), SECTION_H);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let (text, warn) = summary(app, which);
    resp.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::DisclosureTriangle,
            true,
            openness > 0.5,
            format!("{title}: {text}"),
        )
    });
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(rect, 6.0, style::col(t.strip_bg));
    }
    if resp.has_focus() {
        p.rect_stroke(
            rect,
            6.0,
            egui::Stroke::new(1.0, style::col(t.cyan)),
            egui::StrokeKind::Inside,
        );
    }
    let turn = egui::emath::Rot2::from_angle(openness * std::f32::consts::FRAC_PI_2);
    let at = egui::pos2(rect.left() + 13.0, rect.center().y);
    let arrow = [(-3.0, -4.5), (3.0, 0.0), (-3.0, 4.5)].map(|(x, y)| at + turn * egui::vec2(x, y));
    let arrow_colour = if openness > 0.5 || resp.hovered() {
        style::col(t.text)
    } else {
        quiet(t, t.strip_bg)
    };
    p.add(egui::Shape::convex_polygon(
        arrow.to_vec(),
        arrow_colour,
        egui::Stroke::NONE,
    ));
    let name = p.text(
        egui::pos2(rect.left() + 25.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        title,
        style::semibold(13.0),
        style::col(t.text),
    );
    if openness < 1.0 {
        let colour = if warn {
            style::col(style::with_contrast(t.amber, t.strip_bg, 4.5))
        } else {
            quiet(t, t.strip_bg)
        };
        let right = rect.right() - 11.0;
        let font = style::mono(12.0);
        let text = style::elide(ui, &text, font.clone(), right - name.right() - 16.0);
        ui.painter().text(
            egui::pos2(right, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            text,
            font,
            colour.gamma_multiply(1.0 - openness),
        );
    }
    resp
}

/// Sizes and colours of the controls: flat buttons in `off`, as on the device tiles.
fn control_style(ui: &mut egui::Ui, t: &Theme) {
    let s = ui.style_mut();
    s.spacing.item_spacing = egui::vec2(8.0, 6.0);
    s.spacing.interact_size.y = ROW_H;
    s.spacing.button_padding = egui::vec2(8.0, 1.0);
    let w = &mut s.visuals.widgets;
    for v in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        v.corner_radius = egui::CornerRadius::same(5);
        v.expansion = 0.0;
        v.weak_bg_fill = style::col(t.off);
    }
    w.inactive.bg_stroke = egui::Stroke::NONE;
}

/// A row: the setting's name, then its control in the space left.
fn row<R>(ui: &mut egui::Ui, name: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(NAME_W, ROW_H), egui::Sense::hover());
        let t = style::theme();
        ui.painter().text(
            rect.left_center(),
            egui::Align2::LEFT_CENTER,
            name,
            style::mono(12.0),
            quiet(&t, t.strip_bg),
        );
        add(ui)
    })
    .inner
}

/// A combo box over the width left, with the fill of the mixer's fields.
fn combo(ui: &mut egui::Ui, id: &str, text: String, add: impl FnOnce(&mut egui::Ui)) {
    let field = style::col(style::theme().field);
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for v in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            v.weak_bg_fill = field;
        }
        egui::ComboBox::from_id_salt(id)
            .width(ui.available_width())
            .truncate()
            .selected_text(text)
            .show_ui(ui, |ui| {
                // The hovered line needs the usual highlight again.
                let t = style::theme();
                ui.visuals_mut().widgets.hovered.weak_bg_fill = style::col(t.strip_sel);
                add(ui);
            });
    });
}

/// A checkbox whose box takes the accent colour while on.
fn check(ui: &mut egui::Ui, on: &mut bool, label: &str, enabled: bool) -> egui::Response {
    let t = style::theme();
    ui.scope(|ui| {
        let mark = egui::Stroke::new(2.0, style::readable_on(&t, t.field, style::col(t.cyan)));
        let w = &mut ui.visuals_mut().widgets;
        for v in [&mut w.inactive, &mut w.hovered, &mut w.active] {
            v.corner_radius = egui::CornerRadius::same(4);
            v.bg_fill = style::col(if *on { t.cyan } else { t.field });
            v.fg_stroke = mark;
            v.bg_stroke = egui::Stroke::new(1.0, style::col(if *on { t.cyan } else { t.dim }));
        }
        ui.add_enabled(enabled, egui::Checkbox::new(on, label))
    })
    .inner
}

/// The dark box around a list of folders or mappings.
fn list(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let margin = egui::Margin {
        left: 8,
        right: 3,
        top: 3,
        bottom: 3,
    };
    egui::Frame::new()
        .fill(style::col(style::theme().field))
        .corner_radius(5.0)
        .inner_margin(margin)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            add(ui);
        });
}

/// A line of a [`list`]: `text`, cut when too long, then `extra` (laid out from the right) and
/// a remove button. True when that was clicked.
fn list_line(ui: &mut egui::Ui, text: &str, tip: &str, extra: impl FnOnce(&mut egui::Ui)) -> bool {
    let size = egui::vec2(ui.available_width(), 21.0);
    ui.allocate_ui_with_layout(size, egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let gone = ui
            .add(
                egui::Button::new(quiet_text("x"))
                    .frame(false)
                    .min_size(egui::vec2(20.0, 19.0)),
            )
            .on_hover_text(tip)
            .clicked();
        extra(ui);
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.add(egui::Label::new(text).truncate());
        });
        gone
    })
    .inner
}

fn audio_section(app: &mut App, ui: &mut egui::Ui) {
    let info = app.audio.as_ref().map(|b| b.info().clone());
    let st = &app.prefs_ui;
    let cfg = &mut app.sess.audio;
    row(ui, INPUT_ROW, |ui| {
        device_combo(ui, "prefs_in", &mut cfg.wasapi_in, NO_INPUT, &st.inputs);
    });
    row(ui, OUTPUT_ROW, |ui| {
        device_combo(ui, "prefs_out", &mut cfg.wasapi_out, DEFAULT_OUTPUT, &st.outputs);
    });
    let rates = info.as_ref().map_or(FALLBACK_RATES.to_vec(), |i| i.rates.clone());
    row(ui, "Sample Rate", |ui| {
        combo(ui, "prefs_sr", cfg.sr.to_string(), |ui| {
            for r in rates {
                ui.selectable_value(&mut cfg.sr, r, r.to_string());
            }
        });
    });
    let blocks = info.as_ref().map_or(FALLBACK_BLOCKS.to_vec(), |i| i.blocks.clone());
    row(ui, "Buffer Size", |ui| {
        combo(ui, "prefs_block", block_text(cfg.block), |ui| {
            for b in blocks {
                ui.selectable_value(&mut cfg.block, b, block_text(b));
            }
        });
    });
    if let Some(i) = &info {
        row(ui, "Overall Latency", |ui| {
            ui.label(egui::RichText::new(format!("{:.2} ms", i.latency_ms)).font(style::semibold(12.0)));
            ui.add(egui::Label::new(quiet_text(channels_text(i.in_ch, i.out_ch))).truncate());
        });
    }
}

/// A device combo whose first item (`empty`) stands for the empty name.
fn device_combo(ui: &mut egui::Ui, id: &str, value: &mut String, empty: &str, names: &[String]) {
    let shown = if value.is_empty() {
        empty.to_string()
    } else {
        value.clone()
    };
    combo(ui, id, shown, |ui| {
        ui.selectable_value(value, String::new(), empty);
        for n in names {
            ui.selectable_value(value, n.clone(), n.as_str());
        }
    });
}

fn block_text(n: usize) -> String {
    format!("{n} Samples")
}

fn channels_text(in_ch: usize, out_ch: usize) -> String {
    format!("{in_ch} in / {out_ch} out channels")
}

fn midi_section(app: &mut App, ui: &mut egui::Ui, after: &mut After, t: &Theme) {
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), ROW_H),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            if ui.button("Refresh").clicked() {
                app.prefs_ui.midi_ports = audio::midi_inputs();
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let text = if app.prefs_ui.midi_ports.is_empty() {
                    "No MIDI inputs found. Plug in a controller."
                } else {
                    "Tick the MIDI inputs Bubbleton should listen to."
                };
                ui.add(egui::Label::new(quiet_text(text)).truncate());
            });
        },
    );
    for name in &app.prefs_ui.midi_ports {
        let was = app.sess.midi_in.iter().any(|n| n == name);
        let mut on = was;
        check(ui, &mut on, name, true);
        if on != was {
            if on {
                app.sess.midi_in.push(name.clone());
            } else {
                app.sess.midi_in.retain(|n| n != name);
            }
            after.midi_changed = true;
        }
    }
    let button = if app.map_mode {
        egui::Button::new(egui::RichText::new("Exit MIDI Map Mode").color(egui::Color32::WHITE)).fill(style::col(t.map))
    } else {
        egui::Button::new("MIDI Map Mode  (Ctrl+M)")
    };
    if ui.add(button).on_hover_text(MAP_TIP).clicked() {
        app.map_mode = !app.map_mode;
        app.midi.map_mode.store(app.map_mode, Ordering::Relaxed);
        app.armed = None;
    }
    if app.map_mode {
        ui.label(quiet_text(MAP_TIP));
    }
    if app.sess.maps.is_empty() {
        return;
    }
    list(ui, |ui| {
        for i in 0..app.sess.maps.len() {
            let name = target_name(app, app.sess.maps[i].target);
            let mut changed = false;
            let map = &mut app.sess.maps[i];
            let text = midi::row_text(map.msg, &name);
            let gone = list_line(ui, &text, "Remove mapping", |ui| {
                if midi::has_range(map) {
                    let tgt = map.target;
                    changed |= range_field(ui, &mut map.max, 1.0, tgt, t);
                    ui.label(quiet_text("Max"));
                    changed |= range_field(ui, &mut map.min, 0.0, tgt, t);
                    ui.label(quiet_text("Min"));
                }
            });
            if gone {
                after.remove_map = Some(i);
            }
            if changed {
                app.dirty = true;
            }
        }
    });
}

/// [`midi::target_name`] looked up in `app.chans` (the runtime strip list).
fn target_name(app: &App, target: Target) -> String {
    let Some(c) = app.chans.iter().find(|c| c.s.id == target.strip()) else {
        return "(deleted)".to_string();
    };
    let dev = match target {
        Target::DevOn(_, i) => c.s.plugins.get(i as usize).map_or("", |p| p.name.as_str()),
        _ => "",
    };
    midi::target_text(target, &c.s.name, "", dev)
}

/// Size of a Min/Max field. The original's size is not known (spec open question 2); chosen
/// to fit "-inf dB" in the 10.5 pt font.
const FIELD_SIZE: egui::Vec2 = egui::vec2(56.0, 17.0);

/// The Min/Max drag field of a mapping row: vertical drag (up increases), Shift for fine
/// steps, double-click resets to `reset`. Returns true when the value changed.
fn range_field(ui: &mut egui::Ui, v: &mut f32, reset: f32, target: Target, t: &Theme) -> bool {
    let (rect, resp) = ui.allocate_exact_size(FIELD_SIZE, egui::Sense::click_and_drag());
    let old = *v;
    if resp.double_clicked() {
        *v = reset;
    } else if resp.dragged() {
        let fine = ui.input(|i| i.modifiers.shift);
        *v = drag_value(*v, resp.drag_delta().y, fine);
    }
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect_filled(rect, 4.0, style::col(t.strip_bg));
        p.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            range_text(target, *v),
            style::mono(10.5),
            style::col(t.text),
        );
    }
    *v != old
}

/// New value after a vertical drag of `dy` points (up = negative = larger), clamped to 0..1.
fn drag_value(v: f32, dy: f32, fine: bool) -> f32 {
    let speed = if fine { 600.0 } else { 150.0 };
    (v - dy / speed).clamp(0.0, 1.0)
}

/// Display of a Min/Max value: dB for Vol and Send, the pan text for Pan.
fn range_text(target: Target, v: f32) -> String {
    match target {
        Target::Pan(_) => pan_text(v * 2.0 - 1.0),
        _ => midi::range_db_text(target, v),
    }
}

/// The strip pan text (ui-strip spec): "C", "{n}L", "{n}R" with n = round(pan * 50).
fn pan_text(pan: f32) -> String {
    let n = (pan * 50.0).round() as i32;
    match n {
        0 => "C".to_string(),
        n if n < 0 => format!("{}L", -n),
        n => format!("{n}R"),
    }
}

fn plugins_section(app: &mut App, ui: &mut egui::Ui, after: &mut After) {
    if !app.sess.plugin_dirs.is_empty() {
        list(ui, |ui| {
            for (i, d) in app.sess.plugin_dirs.iter().enumerate() {
                if list_line(ui, d, "Remove folder", |_| ()) {
                    after.remove_dir = Some(i);
                }
            }
        });
    }
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), ROW_H),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            let add = ui.button("Add").clicked();
            ui.add(
                egui::TextEdit::singleline(&mut app.prefs_ui.folder)
                    .hint_text("Add plugin folder path")
                    .desired_width(f32::INFINITY),
            );
            let p = app.prefs_ui.folder.trim().to_string();
            if add && !p.is_empty() {
                app.sess.plugin_dirs.push(p);
                app.prefs_ui.folder.clear();
                after.rescan = true;
            }
        },
    );
    ui.horizontal(|ui| {
        if ui
            .add_enabled(!app.scanning, egui::Button::new("Rescan Plug-Ins"))
            .clicked()
        {
            after.rescan = true;
        }
        ui.label(quiet_text(format!("{} found", count(app.sess.plugins.len(), "plugin"))));
    });
}

fn theme_label<'a>(name: &'a str, current: &Theme) -> &'a str {
    if name.is_empty() {
        style::preset_name(current)
    } else {
        name
    }
}

fn appearance_section(app: &mut App, ui: &mut egui::Ui) {
    let current = style::theme();
    let selected = theme_label(&app.sess.theme, &current);
    let mut picked = None;
    row(ui, "Theme", |ui| {
        let layout = egui::Layout::right_to_left(egui::Align::Center);
        ui.with_layout(layout, |ui| {
            if ui.button("Folder").on_hover_text("Open the themes folder").clicked() {
                let dir = crate::paths::themes_dir();
                if std::fs::create_dir_all(&dir).is_ok() {
                    let _ = open::that_detached(dir);
                }
            }
            combo(ui, "prefs_theme", selected.to_owned(), |ui| {
                for &(name, preset) in &style::PRESETS {
                    if ui.selectable_label(selected == name, name).clicked() {
                        picked = Some((name.to_owned(), Some(preset)));
                    }
                }
                for (stem, path) in persist::list_themes() {
                    if ui.selectable_label(selected == stem, stem.as_str()).clicked() {
                        picked = Some((stem, persist::read_theme_file(&path).ok()));
                    }
                }
            });
        });
    });
    if let Some((name, preset)) = picked {
        if let Some(t) = preset {
            app.status = style::apply_theme(ui.ctx(), &name, t);
            app.sess.theme = name;
            app.dirty = true;
        } else {
            app.status = format!("'{name}' is not a valid theme file");
        }
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        if ui
            .button("Export Theme")
            .on_hover_text("Write the current colours to theme.json and open it")
            .clicked()
            && persist::save_theme(&style::theme()).is_ok()
        {
            // Errors of the launcher are ignored, as the original ignores notepad's.
            let _ = open::that_detached(crate::paths::theme_file());
        }
        if ui.button("Reload Theme").clicked() {
            match persist::load_theme() {
                Some(th) => {
                    style::set_theme(th);
                    style::apply(ui.ctx());
                    app.status = "Theme reloaded".to_string();
                }
                None => app.status = "No valid theme.json to reload".to_string(),
            }
        }
        if ui.button("Reset to Default").clicked() {
            app.status = style::apply_theme(ui.ctx(), "Night", Theme::NIGHT);
            app.sess.theme = "Night".to_string();
            app.dirty = true;
        }
    });
    ui.label(quiet_text(
        "To make your own, export the theme, edit its R,G,B values, then reload. You can also drop a Bubbleton (.json) or Ableton Live (.ask) theme onto the window.",
    ));
}

fn general_section(app: &mut App, ui: &mut egui::Ui) {
    let st = &mut app.prefs_ui;
    let mut on = st.autostart;
    let (label, help) = if cfg!(target_os = "macos") {
        (
            "Start at login",
            "Minimize the window to keep audio running. Closing it quits Bubbleton.",
        )
    } else {
        (
            "Start at login (in the tray)",
            "Closing the window hides Bubbleton to the tray. Audio keeps running until you quit Bubbleton.",
        )
    };
    if check(ui, &mut on, label, autostart::available())
        .on_disabled_hover_text("Start at login requires the installed Bubbleton.app")
        .changed()
    {
        autostart::set(on);
        st.autostart = autostart::enabled();
    }
    ui.label(quiet_text(help));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_label_keeps_the_session_name_after_reload() {
        assert_eq!(theme_label("Studio", &Theme::WARM_DARK), "Studio");
        assert_eq!(theme_label("", &Theme::DEFAULT), "Classic Dark");
        assert_eq!(theme_label("", &Theme::COOL_DARK), "Cool Dark");
        assert_eq!(
            theme_label(
                "",
                &Theme {
                    scanlines: 46,
                    ..Theme::DEFAULT
                }
            ),
            "Custom"
        );
    }

    #[test]
    fn texts() {
        assert_eq!(channels_text(2, 2), "2 in / 2 out channels");
        assert_eq!(block_text(128), "128 Samples");
    }

    #[test]
    fn summaries() {
        assert_eq!(audio_summary("Mic", Some(10.66)), ("Mic, 10.7 ms".into(), false));
        assert_eq!(audio_summary("", Some(5.0)), ("No microphone, 5.0 ms".into(), true));
        assert_eq!(audio_summary("Mic", None), ("No audio device".into(), true));
        let two = ["Launchkey".to_owned(), "nanoKONTROL".to_owned()];
        assert_eq!(midi_summary(&[], 0), "No input");
        assert_eq!(midi_summary(&two[..1], 1), "Launchkey, 1 mapping");
        assert_eq!(midi_summary(&two, 3), "2 inputs, 3 mappings");
        assert_eq!(count(0, "plugin"), "0 plugins");
    }

    #[test]
    fn opens_between_tracks_and_returns_when_it_fits() {
        let app = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, 760.0));
        assert_eq!(first_pos(app, egui::Rangef::new(300.0, 800.0), 420.0).x, 340.0);
        assert_eq!(first_pos(app, egui::Rangef::new(600.0, 800.0), 420.0).x, 340.0);
        assert_eq!(first_pos(app, egui::Rangef::new(900.0, 800.0), 420.0).x, 340.0);
        assert!(first_pos(app, egui::Rangef::new(0.0, 0.0), 420.0).y >= super::super::topbar::TOP_H);
    }

    #[test]
    fn drag_maths() {
        assert!((drag_value(0.5, -15.0, false) - 0.6).abs() < 1e-6);
        assert!((drag_value(0.5, -60.0, true) - 0.6).abs() < 1e-6);
        assert!((drag_value(0.5, 15.0, false) - 0.4).abs() < 1e-6);
        assert_eq!(drag_value(0.95, -150.0, false), 1.0);
        assert_eq!(drag_value(0.05, 150.0, false), 0.0);
    }

    #[test]
    fn range_texts() {
        assert_eq!(range_text(Target::Vol(1), 0.62), "-12.0 dB");
        assert_eq!(range_text(Target::Vol(1), 0.85), "0.0 dB");
        assert_eq!(range_text(Target::Vol(1), 0.0), "-inf dB");
        // Send: 0.85 x 1.0 = unity.
        assert_eq!(range_text(Target::Send(1, 0), 1.0), "0.0 dB");
        assert_eq!(range_text(Target::Pan(1), 0.5), "C");
        assert_eq!(range_text(Target::Pan(1), 0.0), "50L");
        assert_eq!(range_text(Target::Pan(1), 1.0), "50R");
        assert_eq!(range_text(Target::Pan(1), 0.6), "10R");
    }

    #[test]
    fn new_devices_only_when_available() {
        use crate::ui::{Action, Cmd};
        for available in [false, true] {
            let mut a = App::blank(crate::model::Session::default());
            a.core.programs.view.available = available;
            ops::exec(&mut a, Cmd::Action(Action::InsertAudio, 0));
            let track = &a.chans[a.cur].s;
            assert_eq!(track.in_dev == OWN_DEVICE, available);
            if available {
                assert_eq!(track.input, Input::Stereo(0));
                assert_eq!(
                    a.status,
                    r#""3 Audio" is now an output device for other programs. Pick it as a program's output, or choose another Audio From."#
                );
            }
            ops::exec(&mut a, Cmd::Action(Action::InsertMidi, 0));
            assert!(a.chans[a.cur].s.in_dev.is_empty());
            ops::exec(&mut a, Cmd::Action(Action::InsertReturn, 0));
            let ret = &a.chans[a.cur].s;
            assert_eq!(ret.out_dev == OWN_DEVICE, available);
            if available {
                assert_eq!(ret.out, Out::Ext(Input::Stereo(0)));
                assert_eq!(
                    a.status,
                    r#""Return" is now an input device for other programs. To hear this return in your mix instead, set its Audio To to Master."#
                );
            } else {
                assert_eq!(ret.out, Out::Master);
            }
            assert!(a.chans[0].s.in_dev.is_empty());
        }
    }

    #[test]
    fn microphone_only_on_changed_input_and_only_once() {
        let mut a = App::blank(crate::model::Session::default());
        a.chans[1].s.name = "Guitar".into();
        for (available, before, after) in [
            (false, "", "Mic"),
            (true, "Mic", "Mic"),
            (true, "Mic", ""),
            (true, "", "Mic"),
            (true, "Mic", "New"),
        ] {
            a.prefs_ui.was_open = true;
            a.prefs_ui.input_at_open = before.into();
            a.sess.audio.wasapi_in = after.into();
            a.core.programs.view.available = available;
            finish_input_change(&mut a);
            if !(available && !after.is_empty() && after != before) {
                assert_eq!(a.chans.len(), 5);
            }
        }
        assert_eq!(a.chans.len(), 6);
        let s = &a.chans[0].s;
        assert_eq!(
            (s.name.as_str(), s.id, s.color, s.input, s.out_dev.as_str()),
            ("Mic", 6, 0, Input::Stereo(0), OWN_DEVICE)
        );
        assert_eq!(s.sends, [-70., -70.]);
        assert_eq!(a.sel, [0]);
        assert_eq!(a.chans[1].s.in_dev, OWN_DEVICE);
        assert!(a.chans[2].s.in_dev.is_empty());
        assert_eq!(
            a.status,
            r#"Your microphone is on the "Mic" track. Pick "Mic" as the microphone in Discord and other programs."#
        );
        let mut b = App::blank(crate::model::Session::default());
        add_mic(&mut b, 1);
        assert_eq!(b.chans[0].s.input, Input::Mono(0));
    }
}
