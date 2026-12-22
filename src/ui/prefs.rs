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
/// Width of the audio combo boxes (spec 2.2).
const COMBO_W: f32 = 220.0;
/// Cell margins of the Audio grid.
const GRID_MARGIN: egui::Margin = egui::Margin {
    left: 6,
    right: 6,
    top: 3,
    bottom: 3,
};
/// Audio device rows and the texts of their empty choice. The empty output is the default
/// device of the system.
const INPUT_ROW: &str = "Microphone";
const NO_INPUT: &str = "None";
const OUTPUT_ROW: &str = "Headphones or Speakers";
const DEFAULT_OUTPUT: &str = "System default";
const FALLBACK_RATES: [u32; 3] = [44100, 48000, 96000];
const FALLBACK_BLOCKS: [usize; 4] = [64, 128, 256, 512];

/// State owned by this module.
#[derive(Default)]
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
    let mut open = true;
    let ctx = ui.ctx().clone();
    egui::Window::new("Preferences")
        .open(&mut open)
        .resizable(false)
        .collapsible(false)
        .vscroll(true)
        .show(&ctx, |ui| contents(app, ui, &mut after));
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

fn contents(app: &mut App, ui: &mut egui::Ui, after: &mut After) {
    let t = style::theme();
    audio_section(app, ui);
    ui.separator();
    midi_section(app, ui, after, &t);
    ui.separator();
    plugins_section(app, ui, after);
    ui.separator();
    appearance_section(app, ui);
    ui.separator();
    general_section(app, ui);
}

fn audio_section(app: &mut App, ui: &mut egui::Ui) {
    ui.heading("Audio");
    let info = app.audio.as_ref().map(|b| b.info().clone());
    let st = &app.prefs_ui;
    let cfg = &mut app.sess.audio;
    // Cell margins 6/6/3/3 (stored as one constant in the original): 22 px row pitch and the
    // controls at x 172 in screen 06.
    egui::Grid::new("prefs_audio").cell_margin(GRID_MARGIN).show(ui, |ui| {
        ui.label(INPUT_ROW);
        device_combo(ui, "prefs_in", &mut cfg.wasapi_in, NO_INPUT, &st.inputs);
        ui.end_row();

        ui.label(OUTPUT_ROW);
        device_combo(ui, "prefs_out", &mut cfg.wasapi_out, DEFAULT_OUTPUT, &st.outputs);
        ui.end_row();

        let rates = info.as_ref().map_or(FALLBACK_RATES.to_vec(), |i| i.rates.clone());
        ui.label("Sample Rate");
        egui::ComboBox::from_id_salt("prefs_sr")
            .width(COMBO_W)
            .selected_text(cfg.sr.to_string())
            .show_ui(ui, |ui| {
                for r in rates {
                    ui.selectable_value(&mut cfg.sr, r, r.to_string());
                }
            });
        ui.end_row();

        let blocks = info.as_ref().map_or(FALLBACK_BLOCKS.to_vec(), |i| i.blocks.clone());
        ui.label("Buffer Size");
        egui::ComboBox::from_id_salt("prefs_block")
            .width(COMBO_W)
            .selected_text(block_text(cfg.block))
            .show_ui(ui, |ui| {
                for b in blocks {
                    ui.selectable_value(&mut cfg.block, b, block_text(b));
                }
            });
        ui.end_row();

        if let Some(i) = &info {
            ui.label("Overall Latency");
            ui.label(latency_text(i.latency_ms, i.in_ch, i.out_ch));
            ui.end_row();
        }
    });
}

/// A device combo whose first item (`empty`) stands for the empty name.
fn device_combo(ui: &mut egui::Ui, id: &str, value: &mut String, empty: &str, names: &[String]) {
    let shown = if value.is_empty() {
        empty.to_string()
    } else {
        value.clone()
    };
    egui::ComboBox::from_id_salt(id)
        .width(COMBO_W)
        .selected_text(shown)
        .show_ui(ui, |ui| {
            ui.selectable_value(value, String::new(), empty);
            for n in names {
                ui.selectable_value(value, n.clone(), n.as_str());
            }
        });
}

fn block_text(n: usize) -> String {
    format!("{n} Samples")
}

fn latency_text(ms: f64, in_ch: usize, out_ch: usize) -> String {
    format!("{ms:.2} ms   ({in_ch} in / {out_ch} out channels)")
}

fn midi_section(app: &mut App, ui: &mut egui::Ui, after: &mut After, t: &Theme) {
    ui.heading("MIDI");
    ui.label(style::dim_text("Tick the MIDI inputs Bubbleton should listen to."));
    for name in &app.prefs_ui.midi_ports {
        let was = app.sess.midi_in.iter().any(|n| n == name);
        let mut on = was;
        ui.checkbox(&mut on, name.as_str());
        if on != was {
            if on {
                app.sess.midi_in.push(name.clone());
            } else {
                app.sess.midi_in.retain(|n| n != name);
            }
            after.midi_changed = true;
        }
    }
    if app.prefs_ui.midi_ports.is_empty() {
        ui.label("No MIDI inputs found (plug in a controller, then Refresh).");
    }
    ui.horizontal(|ui| {
        if ui.button("Refresh").clicked() {
            app.prefs_ui.midi_ports = audio::midi_inputs();
        }
        let text = if app.map_mode {
            "Exit MIDI Map Mode"
        } else {
            "MIDI Map Mode  (Ctrl+M)"
        };
        if ui.button(text).clicked() {
            app.map_mode = !app.map_mode;
            app.midi.map_mode.store(app.map_mode, Ordering::Relaxed);
            app.armed = None;
        }
    });
    ui.label(style::dim_text(
        "To map: turn on MIDI Map Mode, click a blue control, then press the button on your controller.",
    ));
    if app.sess.maps.is_empty() {
        return;
    }
    ui.label(format!("Mappings ({})", app.sess.maps.len()));
    for i in 0..app.sess.maps.len() {
        let name = target_name(app, app.sess.maps[i].target);
        let mut changed = false;
        let map = &mut app.sess.maps[i];
        ui.horizontal(|ui| {
            if ui.small_button("x").on_hover_text("Remove mapping").clicked() {
                after.remove_map = Some(i);
            }
            ui.label(midi::row_text(map.msg, &name));
            if midi::has_range(map) {
                let tgt = map.target;
                ui.label(style::dim_text("Min"));
                changed |= range_field(ui, &mut map.min, 0.0, tgt, t);
                ui.label(style::dim_text("Max"));
                changed |= range_field(ui, &mut map.max, 1.0, tgt, t);
            }
        });
        if changed {
            app.dirty = true;
        }
    }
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
const FIELD_SIZE: egui::Vec2 = egui::vec2(60.0, 16.0);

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
        p.rect_filled(rect, 2.0, style::col(t.field));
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
    ui.heading("Plug-Ins");
    for (i, d) in app.sess.plugin_dirs.iter().enumerate() {
        ui.horizontal(|ui| {
            if ui.small_button("x").clicked() {
                after.remove_dir = Some(i);
            }
            ui.label(d.as_str());
        });
    }
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut app.prefs_ui.folder)
                .hint_text("Add plugin folder path")
                .desired_width(260.0),
        );
        if ui.button("Add").clicked() {
            let p = app.prefs_ui.folder.trim().to_string();
            if !p.is_empty() {
                app.sess.plugin_dirs.push(p);
                app.prefs_ui.folder.clear();
                after.rescan = true;
            }
        }
    });
    if ui
        .add_enabled(!app.scanning, egui::Button::new("Rescan Plug-Ins"))
        .clicked()
    {
        after.rescan = true;
    }
    ui.label(format!("{} plugins found", app.sess.plugins.len()));
}

fn theme_label<'a>(name: &'a str, current: &Theme) -> &'a str {
    if name.is_empty() {
        style::preset_name(current)
    } else {
        name
    }
}

fn appearance_section(app: &mut App, ui: &mut egui::Ui) {
    ui.heading("Appearance");
    let current = style::theme();
    let selected = theme_label(&app.sess.theme, &current);
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.label("Theme");
        egui::ComboBox::from_id_salt("prefs_theme")
            .width(180.0)
            .selected_text(selected)
            .show_ui(ui, |ui| {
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
        if ui.button("Themes Folder").clicked() {
            let dir = crate::paths::themes_dir();
            if std::fs::create_dir_all(&dir).is_ok() {
                let _ = open::that_detached(dir);
            }
        }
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
    ui.label(style::dim_text(
        "Make your own: Export Theme, edit the R,G,B values, then Reload. Drop a Bubbleton theme (.json) or an Ableton Live theme (.ask) onto the window to add it.",
    ));
    ui.horizontal(|ui| {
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
            style::set_theme(Theme::DEFAULT);
            style::apply(ui.ctx());
            persist::delete_theme();
            app.sess.theme.clear();
            app.dirty = true;
        }
    });
}

fn general_section(app: &mut App, ui: &mut egui::Ui) {
    ui.heading("General");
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
    if ui
        .add_enabled(autostart::available(), egui::Checkbox::new(&mut on, label))
        .on_disabled_hover_text("Start at login requires the installed Bubbleton.app")
        .changed()
    {
        autostart::set(on);
        st.autostart = autostart::enabled();
    }
    ui.label(style::dim_text(help));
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
        assert_eq!(latency_text(5.333, 2, 2), "5.33 ms   (2 in / 2 out channels)");
        assert_eq!(latency_text(10.0, 0, 8), "10.00 ms   (0 in / 8 out channels)");
        assert_eq!(block_text(128), "128 Samples");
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
