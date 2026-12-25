//! One UI frame: order of the parts, keyboard shortcuts, dropped files, loading overlay,
//! status bar. Spec: `ui-main` sections 2.1 to 2.3, 2.6 and 2.9.
use super::style::{col, theme};
use super::{Action, App, Cmd, browser, devices, dialogs, mixer, ops, perfmon, prefs, strip, topbar};
use eframe::egui;
use egui::{Color32, Key, Modifiers};

/// State owned by this module.
#[derive(Default)]
pub struct State {}

/// Text of the full-window overlay shown while plugins load (ui-main 2.1 step 2).
pub const LOADING_TEXT: &str = "LOADING PLUGINS...";

/// Map Mode help text of the status bar (ui-main 2.5).
pub const MAP_HELP: &str = "MIDI Map Mode: click a blue control, then press a button or turn a knob on your controller. Right-click removes. Ctrl+M exits.   ";

/// Prefix of the Map Mode text when no MIDI input is connected (ui-main 2.5, 81 characters).
pub const NO_MIDI_PREFIX: &str = "No MIDI input is on: Settings > MIDI, tick your controller's port.  ";

/// Status bar fill while Map Mode is on.
pub const MAP_BAR: Color32 = Color32::from_rgb(52, 56, 96);

/// Status bar height (exact) and the top panel height are fixed by the spec.
pub const STATUS_H: f32 = 20.0;

const C: Modifiers = Modifiers::CTRL;
const CS: Modifiers = Modifiers {
    ctrl: true,
    shift: true,
    ..Modifiers::NONE
};
const CA: Modifiers = Modifiers {
    ctrl: true,
    alt: true,
    ..Modifiers::NONE
};
const N: Modifiers = Modifiers::NONE;

/// The global shortcuts, tested in this order (ui-main 2.2). Specific patterns come before
/// the patterns they contain, since egui ignores extra Shift and Alt.
pub const SHORTCUTS: [(Modifiers, Key, Action, i32); 31] = [
    (CS, Key::Z, Action::Redo, 0),
    (C, Key::Z, Action::Undo, 0),
    (C, Key::Y, Action::Redo, 0),
    (CS, Key::S, Action::SavePresetAs, 0),
    (C, Key::S, Action::SavePreset, 0),
    (CA, Key::T, Action::InsertReturn, 0),
    (CS, Key::T, Action::InsertMidi, 0),
    (C, Key::T, Action::InsertAudio, 0),
    (C, Key::R, Action::Rename, 0),
    (C, Key::Comma, Action::Preferences, 0),
    (CS, Key::G, Action::Ungroup, 0),
    (C, Key::G, Action::Group, 0),
    (C, Key::D, Action::Duplicate, 0),
    (C, Key::A, Action::SelectAll, 0),
    (C, Key::M, Action::MapMode, 0),
    (N, Key::Delete, Action::Delete, 0),
    (N, Key::Backspace, Action::Delete, 0),
    (N, Key::U, Action::Fold, 0),
    (N, Key::S, Action::SoloSelected, 0),
    (N, Key::Num0, Action::ActiveSelected, 0),
    (N, Key::Escape, Action::Escape, 0),
    (N, Key::ArrowLeft, Action::Move, -1),
    (N, Key::ArrowRight, Action::Move, 1),
    (N, Key::F1, Action::ToggleActive, 0),
    (N, Key::F2, Action::ToggleActive, 1),
    (N, Key::F3, Action::ToggleActive, 2),
    (N, Key::F4, Action::ToggleActive, 3),
    (N, Key::F5, Action::ToggleActive, 4),
    (N, Key::F6, Action::ToggleActive, 5),
    (N, Key::F7, Action::ToggleActive, 6),
    (N, Key::F8, Action::ToggleActive, 7),
];

/// Meter fall factor for a frame of `dt` seconds: -24 dB/s, `dt` capped at 0.1 s.
pub fn decay_factor(dt: f32) -> f32 {
    10f32.powf(dt.clamp(0.0, 0.1) * -24.0 / 20.0)
}

/// New displayed peak from the peak taken from the engine and the previous display.
pub fn decay(new_peak: f32, shown: f32, k: f32) -> f32 {
    new_peak.max(shown * k)
}

/// Version label at the right end of the status bar: "v" and Bubbleton's version.
pub fn version_text() -> String {
    format!("v{}", crate::model::VERSION)
}

/// Status bar text: the status message, or in Map Mode the help text in front of it.
pub fn status_text(map_mode: bool, midi_open: bool, status: &str) -> String {
    if !map_mode {
        return status.to_string();
    }
    let prefix = if midi_open { "" } else { NO_MIDI_PREFIX };
    format!("{prefix}{MAP_HELP}{status}")
}

/// Draws one frame into the root `ui` of the window. Called by the eframe wrapper in `shell`.
pub fn frame(app: &mut App, ui: &mut egui::Ui) {
    app.map_ctrls.clear();
    app.begin_edits();
    app.tick_before_ui();

    let k = decay_factor(ui.input(|i| i.unstable_dt));
    for ch in &mut app.chans {
        for side in 0..2 {
            ch.disp[side] = decay(ch.meter.peak[side].swap(0.0), ch.disp[side], k);
        }
    }

    if app.loading {
        loading_overlay(ui);
        super::style::draw_scanlines(ui.ctx());
        return;
    }

    shortcuts(app, ui);

    let dropped: Vec<std::path::PathBuf> = ui.input(|i| {
        i.raw
            .dropped_files
            .iter()
            .map(|f| f.path().to_path_buf())
            .filter(|p| !p.as_os_str().is_empty())
            .collect()
    });
    for p in dropped {
        dropped_file(app, ui.ctx(), &p);
    }

    topbar::show(app, ui);
    status_bar(app, ui);
    devices::show(app, ui);
    mixer::show(app, ui);
    ops::run(app);
    prefs::show(app, ui);
    browser::show(app, ui);
    dialogs::show(app, ui);
    perfmon::show(app, ui);
    strip::map_overlay(app, ui);
    ops::run(app);
    super::leveler::windows(app, ui.ctx());
    super::eq::windows(app, ui.ctx());
    if let Some(label) = app.core.clipboard.label.take() {
        ui.ctx().copy_text(label);
    }
    app.flush_engine();
    // One gesture is one undo entry: nothing is committed while a button is held, in this
    // window or in an editor window, nor in the frame of its release.
    let main = ui.input(|i| i.pointer.any_down() || i.pointer.any_released());
    let editors = super::device_windows::take_pointer_busy();
    if super::device_windows::take_wheel_turned() | super::device_windows::wheel_in(ui) {
        app.core.history.wheel_change = Some(std::time::Instant::now());
        // Commit the burst once it is over even when nothing else redraws.
        ui.ctx().request_repaint_after(super::history::WHEEL_QUIET);
    }
    app.finish_edits(main || editors);
    super::style::draw_scanlines(ui.ctx());
}

/// One dropped file (main-window-misc 2.2), by its lower-cased name: a theme (`.json`, `.ask`),
/// a rack, a WAV (a Bubbleton addition: an IR Loader with that file), or else a plugin, which the
/// loader recognises as CLAP, VST3 or VST2. Each file sets the status, so after a drop of
/// several files the last one's text stays.
pub(super) fn dropped_file(app: &mut App, ctx: &egui::Context, path: &std::path::Path) {
    use crate::model::{self, PluginDesc};
    let p = path.to_string_lossy().to_lowercase();
    if (p.len() > 4 && p.ends_with(".json")) || p.ends_with(".ask") {
        match crate::persist::import_theme_file(path) {
            Ok((stem, theme)) => {
                app.status = super::style::apply_theme(ctx, &stem, theme);
                app.sess.theme = stem;
                app.dirty = true;
            }
            Err(e) => app.status = e,
        }
    } else if p.ends_with(".bubbletonrack") {
        app.load_rack(app.cur, path);
    } else {
        let desc = if p.ends_with(".wav") {
            let mut desc = PluginDesc::builtin(model::BUILTIN_IRLOADER, "IR Loader");
            desc.state = model::hex_encode(&crate::builtin::irloader::IrLoader::picked_state(path));
            desc
        } else {
            // A file that is not a plugin fails to load and reports "Could not load {path}".
            PluginDesc::builtin(&path.to_string_lossy(), "")
        };
        let target = super::BrowserTarget {
            strip: app.cur,
            chain: None,
        };
        ops::exec(app, Cmd::InsertDev(target, desc));
    }
}

/// Fills the whole window with `win_bg` and centres the loading text. Nothing else is drawn,
/// so nothing is interactive.
fn loading_overlay(ui: &mut egui::Ui) {
    let t = theme();
    let rect = ui.ctx().content_rect();
    let p = ui.painter();
    p.rect_filled(rect, 0.0, col(t.win_bg));
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        LOADING_TEXT,
        egui::FontId::monospace(16.0),
        col(t.text),
    );
}

/// Tests the shortcut table, only while no widget has keyboard focus. The first match is consumed
/// and queued, in table order. While a menu or combo popup is open, Escape is left to egui so it
/// closes the popup (observed on the original, runtime-ui 2.4) and does not run action 16.
/// Likewise while a save dialog is open: egui drops the focus of its name field on
/// Escape before this runs, and the dialog must still see the key to cancel (ui-main 2.6).
fn shortcuts(app: &mut App, ui: &mut egui::Ui) {
    if ui.memory(|m| m.focused().is_some()) {
        return;
    }
    let popup = egui::Popup::is_any_open(ui.ctx()) || app.dialog_ui.save.is_some() || app.dialog_ui.save_rack.is_some();
    let hit = ui.input_mut(|i| {
        SHORTCUTS
            .iter()
            .filter(|(_, key, _, _)| !(popup && *key == Key::Escape))
            .find(|(m, key, _, _)| {
                // Also accept Command on Mac. Leave Cmd+M to the system for Minimize.
                i.consume_key(*m, *key)
                    || (cfg!(target_os = "macos")
                        && m.ctrl
                        && *key != Key::M
                        && i.consume_key(
                            Modifiers {
                                command: true,
                                ctrl: false,
                                ..*m
                            },
                            *key,
                        ))
            })
            .map(|&(_, _, a, p)| (a, p))
    });
    if let Some((a, p)) = hit {
        app.queue(Cmd::Action(a, p));
    }
    // egui turns Ctrl+C/X/V into these events, never into key presses. The pasted text is
    // not read: the clipboard is internal, the system clipboard only carries its label. A
    // copied image arrives as `PasteImage` and still means Paste.
    ui.input(|i| {
        for event in &i.events {
            match event {
                egui::Event::Copy => app.act(Action::Copy),
                egui::Event::Cut => app.queue(Cmd::Cut),
                egui::Event::Paste(_) | egui::Event::PasteImage(_) => app.act(Action::Paste),
                _ => {}
            }
        }
    });
}

fn status_bar(app: &mut App, ui: &mut egui::Ui) {
    let t = theme();
    let midi_open = app.audio.as_ref().is_some_and(|b| b.midi_open() > 0);
    let (fill, colour) = if app.map_mode {
        (MAP_BAR, Color32::WHITE)
    } else {
        (col(t.panel), col(t.dim))
    };
    let text = status_text(app.map_mode, midi_open, &app.status);
    let frame = egui::Frame::new().fill(fill).inner_margin(egui::Margin {
        left: 8,
        right: 8,
        top: 2,
        bottom: 2,
    });
    egui::Panel::bottom("status_bar")
        .exact_size(STATUS_H)
        .resizable(false)
        .show_separator_line(true)
        .frame(frame)
        .show(ui, |ui| {
            // The version sits at the right end, in `dim` even in Map Mode; it is not clickable.
            let rect = ui.max_rect();
            let version = ui
                .painter()
                .layout_no_wrap(version_text(), egui::FontId::proportional(11.0), col(t.dim));
            let at = egui::pos2(
                rect.right() - version.size().x,
                rect.center().y - version.size().y / 2.0,
            );
            let status_w = (rect.width() - version.size().x - 8.0).max(0.0);
            ui.painter().galley(at, version, col(t.dim));
            // Long texts wrap and the second line is clipped by the bar, as in the original: the
            // text is painted, not allocated, so it cannot make the bar taller.
            let galley = ui
                .painter()
                .layout(text, egui::FontId::monospace(11.0), colour, status_w);
            ui.painter()
                .with_clip_rect(rect.expand2(egui::vec2(8.0, 2.0)))
                .galley(rect.min, galley, colour);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_table_order() {
        assert_eq!(SHORTCUTS.len(), 31);
        assert_eq!(SHORTCUTS[0], (CS, Key::Z, Action::Redo, 0));
        assert_eq!(SHORTCUTS[1], (C, Key::Z, Action::Undo, 0));
        assert_eq!(SHORTCUTS[2], (C, Key::Y, Action::Redo, 0));
        assert_eq!(SHORTCUTS[3], (CS, Key::S, Action::SavePresetAs, 0));
        assert_eq!(SHORTCUTS[4], (C, Key::S, Action::SavePreset, 0));
        assert_eq!(SHORTCUTS[5], (CA, Key::T, Action::InsertReturn, 0));
        assert_eq!(SHORTCUTS[9], (C, Key::Comma, Action::Preferences, 0));
        assert_eq!(SHORTCUTS[14], (C, Key::M, Action::MapMode, 0));
        assert_eq!(SHORTCUTS[16], (N, Key::Backspace, Action::Delete, 0));
        assert_eq!(SHORTCUTS[19], (N, Key::Num0, Action::ActiveSelected, 0));
        assert_eq!(SHORTCUTS[21], (N, Key::ArrowLeft, Action::Move, -1));
        assert_eq!(SHORTCUTS[22], (N, Key::ArrowRight, Action::Move, 1));
        for n in 0..8 {
            let (m, _, a, p) = SHORTCUTS[23 + n];
            assert_eq!((m, a, p), (N, Action::ToggleActive, n as i32));
        }
        assert_eq!(SHORTCUTS[30].1, Key::F8);
    }

    #[test]
    fn decay_is_24_db_per_second() {
        // 0.1 s at -24 dB/s = -2.4 dB.
        let k = decay_factor(0.1);
        assert!((20.0 * k.log10() + 2.4).abs() < 1e-4);
        // dt is capped at 0.1 s.
        assert_eq!(decay_factor(0.5), k);
        assert_eq!(decay_factor(0.0), 1.0);
        assert_eq!(decay(0.5, 1.0, 0.5), 0.5);
        assert_eq!(decay(0.8, 1.0, 0.5), 0.8);
    }

    #[test]
    fn status_texts() {
        assert_eq!(NO_MIDI_PREFIX.chars().count(), 68);
        assert_eq!(status_text(false, false, "Found 0 plugins"), "Found 0 plugins");
        assert_eq!(
            status_text(true, false, "Found 0 plugins"),
            "No MIDI input is on: Settings > MIDI, tick your controller's port.  MIDI Map Mode: click a blue control, then press a button or turn a knob on your controller. Right-click removes. Ctrl+M exits.   Found 0 plugins"
        );
        assert!(status_text(true, true, "x").starts_with("MIDI Map Mode:"));
    }
}

#[cfg(test)]
mod headless {
    use super::*;
    use crate::model::Session;

    fn input(t: f64, events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, 760.0))),
            time: Some(t),
            events,
            ..Default::default()
        }
    }

    fn key(k: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    /// Runs `n` frames, the first one with `events`.
    fn run(
        app: &mut App,
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        n: usize,
        f: &mut dyn FnMut(&mut App, &mut egui::Ui),
    ) {
        let mut ev = events;
        for k in 0..n {
            let t = ctx.input(|i| i.time) + 0.033 * (k + 1) as f64;
            let mut out = ctx.run_ui(input(t, std::mem::take(&mut ev)), |ui| f(app, ui));
            out.textures_delta.clear();
        }
    }

    /// A primary click at `p` (move, press, release), then a settling frame.
    fn click(app: &mut App, ctx: &egui::Context, p: egui::Pos2) {
        let f = &mut |app: &mut App, ui: &mut egui::Ui| frame(app, ui);
        let button = |pressed| egui::Event::PointerButton {
            pos: p,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: N,
        };
        run(app, ctx, vec![egui::Event::PointerMoved(p)], 1, f);
        run(app, ctx, vec![button(true)], 1, f);
        run(app, ctx, vec![button(false)], 2, f);
    }

    fn parts(app: &mut App, ui: &mut egui::Ui) {
        topbar::show(app, ui);
        dialogs::show(app, ui);
    }

    /// The top bar and both dialogs draw without panicking, each dialog open in turn; the
    /// Save Preset rules for an empty name and Escape.
    #[test]
    fn topbar_and_dialogs() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        run(&mut app, &ctx, vec![], 3, &mut parts);
        dialogs::open_save(&mut app);
        run(&mut app, &ctx, vec![], 3, &mut parts);
        assert_eq!(app.dialog_ui.save.as_deref(), Some(""));
        // Enter with an empty (or fully filtered) name keeps the dialog open.
        app.dialog_ui.save = Some("?*".into());
        run(&mut app, &ctx, vec![key(Key::Enter, N)], 2, &mut parts);
        assert!(app.dialog_ui.save.is_some());
        run(&mut app, &ctx, vec![key(Key::Escape, N)], 2, &mut parts);
        assert!(app.dialog_ui.save.is_none());
        app.whats_new = true;
        app.map_mode = true;
        app.sess.preset = "BubbletonDefault".into();
        app.last_midi = Some(std::time::Instant::now());
        run(&mut app, &ctx, vec![], 3, &mut parts);
        assert!(app.whats_new);
    }

    /// Texts painted in the last pass of `ctx` running `frame`, after `n` idle frames with the
    /// pointer resting at `p`.
    fn texts_after_hover(app: &mut App, ctx: &egui::Context, p: egui::Pos2, n: usize) -> Vec<String> {
        run(app, ctx, vec![egui::Event::PointerMoved(p)], 1, &mut |app, ui| {
            frame(app, ui)
        });
        let mut texts = Vec::new();
        for k in 0..n {
            let t = ctx.input(|i| i.time) + 0.033 * (k + 1) as f64;
            let mut out = ctx.run_ui(input(t, vec![]), |ui| frame(app, ui));
            out.textures_delta.clear();
            texts.clear();
            for s in out.shapes {
                if let egui::epaint::Shape::Text(ts) = s.shape {
                    texts.push(ts.galley.text().to_string());
                }
            }
        }
        texts
    }

    #[test]
    fn cpu_box_opens_monitor_and_controls_use_the_normal_sync_path() {
        use crate::model::{BUILTIN_UTILITY, PluginDesc};
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        let mut rack = PluginDesc::rack();
        rack.chains.as_mut().unwrap()[0]
            .plugins
            .push(PluginDesc::builtin(BUILTIN_UTILITY, "Utility"));
        let ch = &mut app.chans[0];
        ch.s.plugins.push(rack);
        ch.live = crate::device::load_chain(&ch.s.plugins, 48000.0, 64, &mut vec![]);
        run(&mut app, &ctx, vec![], 3, &mut frame);
        let cpu = egui::pos2(1060.0, 13.0);
        click(&mut app, &ctx, cpu);
        assert!(app.top_ui.monitor.open);
        run(&mut app, &ctx, vec![], 3, &mut frame);
        let out = ctx.run_ui(input(ctx.input(|i| i.time) + 0.033, vec![]), |ui| frame(&mut app, ui));
        let center = |label| {
            out.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::epaint::Shape::Text(t) if t.galley.text() == label => Some(t.visual_bounding_rect().center()),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {label}"))
        };
        let on = egui::pos2(center("On").x, center("1 Audio · Audio Effect Rack · Utility").y);
        click(&mut app, &ctx, center("Park idle plugins"));
        assert!(app.dirty && !app.sess.park && !app.engine.park.load(std::sync::atomic::Ordering::Relaxed));
        app.dirty = false;
        click(&mut app, &ctx, on);
        assert!(app.dirty && !app.chans[0].s.plugins[0].chains.as_ref().unwrap()[0].plugins[0].enabled);
        let crate::device::Live::Rack(chains) = &app.chans[0].live[0] else {
            panic!()
        };
        assert!(chains[0][0].is_none());
        click(&mut app, &ctx, cpu);
        assert!(!app.top_ui.monitor.open);
    }

    /// Hover texts of the top bar (screens 29c, 29d) appear after resting on the widget.
    #[test]
    fn topbar_tooltips() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        run(&mut app, &ctx, vec![], 3, &mut |app, ui| frame(app, ui));
        let texts = texts_after_hover(&mut app, &ctx, egui::pos2(1060.0, 13.0), 40);
        assert!(
            texts.iter().any(
                |t| t == "Audio processing load (time spent / buffer duration). Click for the Performance Monitor."
            ),
            "{texts:?}"
        );
        // Escape closes an open menu and nothing else; afterwards hover texts appear again.
        app.map_mode = true;
        click(&mut app, &ctx, egui::pos2(125.0, 13.0));
        assert!(egui::Popup::is_any_open(&ctx), "Edit menu open");
        run(&mut app, &ctx, vec![key(Key::Escape, N)], 3, &mut |app, ui| {
            frame(app, ui)
        });
        assert!(!egui::Popup::is_any_open(&ctx), "menu closed by Escape");
        assert!(app.map_mode, "the Escape that closed the menu did not run action 16");
        run(&mut app, &ctx, vec![key(Key::Escape, N)], 2, &mut |app, ui| {
            frame(app, ui)
        });
        assert!(!app.map_mode, "a second Escape runs action 16");
        let texts = texts_after_hover(&mut app, &ctx, egui::pos2(1060.0, 13.0), 40);
        assert!(
            texts.iter().any(
                |t| t == "Audio processing load (time spent / buffer duration). Click for the Performance Monitor."
            ),
            "{texts:?}"
        );
    }

    /// Settings is a button of its own: one click opens the window, without a menu.
    #[test]
    fn settings_button_opens_the_window() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        run(&mut app, &ctx, vec![], 3, &mut |app, ui| frame(app, ui));
        assert!(!app.show_prefs);
        click(&mut app, &ctx, egui::pos2(185.0, 13.0));
        assert!(app.show_prefs && !egui::Popup::is_any_open(&ctx));
    }

    #[derive(Debug)]
    struct DropPath(std::path::PathBuf);

    impl egui::DroppedFile for DropPath {
        fn path(&self) -> &std::path::Path {
            &self.0
        }

        fn bytes(&self) -> Result<Vec<u8>, String> {
            std::fs::read(&self.0).map_err(|e| e.to_string())
        }
    }

    #[test]
    fn drop_theme_and_rack_in_the_current_strip() {
        let Some(dir) = crate::ui::app::isolated_home() else {
            return;
        };
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        app.cur = 1;
        let theme_path = dir.join("Blue.JSON");
        let bytes = br#"{"panel":[201,202,203],"scanlines":7}"#;
        std::fs::write(&theme_path, bytes).unwrap();
        let rack_path = dir.join("Drums.BubbletonRack");
        std::fs::write(
            &rack_path,
            serde_json::to_vec(&crate::model::PluginDesc::rack()).unwrap(),
        )
        .unwrap();
        let drop = |app: &mut App, path, time| {
            let mut raw = input(time, vec![]);
            raw.dropped_files.push(std::sync::Arc::new(DropPath(path)));
            let mut out = ctx.run_ui(raw, |ui| frame(app, ui));
            out.textures_delta.clear();
        };
        drop(&mut app, theme_path.clone(), 0.1);
        assert!(app.dirty);
        assert_eq!(app.status, "Theme: Blue");
        assert_eq!(app.sess.theme, "Blue");
        assert_eq!(theme().scanlines, 7);
        assert_eq!(crate::persist::load_theme(), Some(theme()));
        assert_eq!(
            std::fs::read(crate::paths::themes_dir().join("Blue.JSON")).unwrap(),
            bytes
        );
        // Another theme of the same file name: saved beside it, and selected.
        let other = dir.join("Downloads").join("Blue.JSON");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(&other, br#"{"panel":[1,2,3]}"#).unwrap();
        drop(&mut app, other, 0.15);
        assert_eq!(app.status, "Theme: Blue 2");
        assert_eq!(app.sess.theme, "Blue 2");
        assert_eq!(theme().panel, [1, 2, 3]);
        let themes = crate::paths::themes_dir();
        assert_eq!(std::fs::read(themes.join("Blue.JSON")).unwrap(), bytes);
        assert!(themes.join("Blue 2.JSON").is_file());
        drop(&mut app, theme_path.clone(), 0.17);
        assert_eq!(app.sess.theme, "Blue");
        std::fs::write(&theme_path, b"{").unwrap();
        drop(&mut app, theme_path, 0.2);
        assert_eq!(app.status, "Not a valid theme file");
        assert_eq!(app.sess.theme, "Blue");
        drop(&mut app, rack_path, 0.3);
        assert_eq!(app.status, "Loaded rack 'Drums'");
        assert!(app.chans[0].s.plugins.is_empty());
        assert_eq!(app.chans[1].s.plugins.len(), 1);
        assert!(app.chans[1].s.plugins[0].is_rack());

        // Anything else is tried as a plugin; a file that is not one says so.
        let text = dir.join("notes.txt");
        std::fs::write(&text, b"hello").unwrap();
        drop(&mut app, text.clone(), 0.4);
        // Tried on the loader thread, behind the overlay.
        assert!(app.loading);
        for i in 0..400 {
            let mut out = ctx.run_ui(input(0.41 + i as f64 * 0.001, vec![]), |ui| frame(&mut app, ui));
            out.textures_delta.clear();
            if !app.loading {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.status, format!("Could not load {}", text.display()));
        assert_eq!(app.chans[1].s.plugins.len(), 1);
        // A Live theme that cannot be read.
        let ask = dir.join("Broken.ask");
        std::fs::write(&ask, b"<Ableton></Ableton>").unwrap();
        drop(&mut app, ask, 0.5);
        assert_eq!(app.status, crate::persist::ASK_INVALID);
        assert_eq!(app.sess.theme, "Blue");
        // A WAV makes an IR Loader with that file.
        let wav = dir.join("Room.wav");
        crate::dsp::wav::write(&wav, 48000, &[&[0.5]], crate::dsp::wav::Format::Float32).unwrap();
        drop(&mut app, wav.clone(), 0.6);
        let ir = &app.chans[1].s.plugins[1];
        assert_eq!(ir.path, crate::model::BUILTIN_IRLOADER);
        assert!(crate::model::hex_decode(&ir.state).ends_with(wav.to_string_lossy().as_bytes()));
        let normalize_off = |state: &str| crate::model::hex_decode(state)[8..12] == 0f32.to_le_bytes();
        assert!(!normalize_off(&ir.state));
        // A capture loads with Normalize off, as "Load IR..." does: its level was measured.
        let capture = dir.join("Captured IR 001.wav");
        crate::dsp::wav::write_capture(&capture, 48000, &[&[3.0]], crate::dsp::wav::Format::Pcm24, 4.0).unwrap();
        drop(&mut app, capture, 0.65);
        assert_eq!(app.chans[1].s.plugins.len(), 3);
        assert!(normalize_off(&app.chans[1].s.plugins[2].state), "Normalize stays on");

        // Several files in one frame: handled in order, the last status stays.
        let green = dir.join("Green.json");
        std::fs::write(&green, br#"{"panel":[1,2,3]}"#).unwrap();
        let mut raw = input(0.7, vec![]);
        for p in [green, text.clone()] {
            raw.dropped_files.push(std::sync::Arc::new(DropPath(p)));
        }
        let mut out = ctx.run_ui(raw, |ui| frame(&mut app, ui));
        out.textures_delta.clear();
        for i in 0..400 {
            let mut out = ctx.run_ui(input(0.71 + i as f64 * 0.001, vec![]), |ui| frame(&mut app, ui));
            out.textures_delta.clear();
            if !app.loading {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.sess.theme, "Green");
        assert_eq!(app.status, format!("Could not load {}", text.display()));
        assert!(crate::paths::themes_dir().join("Green.json").is_file());
    }

    /// "v" and the version, 11 pt, `dim`, at the right end of the status bar, in Map Mode too;
    /// a long status wraps before it.
    #[test]
    fn status_bar_shows_the_version_at_the_right_end() {
        assert_eq!(version_text(), format!("v{}", env!("CARGO_PKG_VERSION")));
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        app.status = "x".repeat(400);
        for map_mode in [false, true] {
            app.map_mode = map_mode;
            let mut found = None;
            let mut longest = 0.0f32;
            for k in 0..2 {
                let mut out = ctx.run_ui(input(0.1 + 0.05 * k as f64, vec![]), |ui| frame(&mut app, ui));
                out.textures_delta.clear();
                for s in out.shapes {
                    if let egui::epaint::Shape::Text(ts) = s.shape {
                        if ts.galley.text() == version_text() {
                            found = Some((
                                ts.pos,
                                ts.galley.rect,
                                ts.fallback_color,
                                ts.galley.job.sections[0].format.font_id.clone(),
                            ));
                        } else if ts.galley.text().contains("xxx") {
                            longest = ts.galley.rect.width();
                        }
                    }
                }
            }
            let (pos, rect, colour, font) = found.expect("version label");
            assert_eq!(font, egui::FontId::proportional(11.0));
            assert_eq!(colour, col(theme().dim));
            // The bar's inner rect ends 8 px before the 1100 px window edge.
            assert!((pos.x + rect.width() - 1092.0).abs() < 0.5, "{pos:?} {rect:?}");
            assert!(pos.y > 740.0 - 1.0, "{pos:?}");
            assert!(
                longest > 0.0 && longest <= 1084.0 - rect.width() - 8.0 + 0.5,
                "{longest}"
            );
        }
    }

    #[test]
    fn save_rack_escape_is_reserved_for_the_dialog() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        app.map_mode = true;
        dialogs::open_save_rack(&mut app, 0, 0, "Test".into());
        run(&mut app, &ctx, vec![key(Key::Escape, N)], 1, &mut frame);
        assert!(app.dialog_ui.save_rack.is_none());
        assert!(app.map_mode);
    }

    /// Copy sends the label to the system clipboard; Cut without a device does nothing; Paste
    /// ignores the pasted text, and a focused text field keeps its paste.
    #[test]
    fn clipboard_events_send_a_label_and_ignore_paste_text() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        let name = app.chans[0].s.name.clone();
        let mut out = ctx.run_ui(input(0.0, vec![egui::Event::Copy]), |ui| frame(&mut app, ui));
        out.textures_delta.clear();
        assert!(
            out.platform_output
                .commands
                .iter()
                .any(|c| matches!(c, egui::OutputCommand::CopyText(t) if t == &name))
        );
        assert_eq!(app.status, format!("Copied {name}"));
        let n = app.chans.len();
        run(
            &mut app,
            &ctx,
            vec![egui::Event::Cut, egui::Event::Paste("other".into())],
            1,
            &mut frame,
        );
        assert_eq!(app.chans.len(), n + 1);
        assert_eq!(app.chans[1].s.name, name);
        run(&mut app, &ctx, vec![key(Key::R, C)], 2, &mut frame);
        run(&mut app, &ctx, vec![egui::Event::Paste("field".into())], 1, &mut frame);
        assert_eq!(app.chans.len(), n + 1);
        assert!(app.rename.as_ref().unwrap().1.contains("field"));
    }

    #[test]
    fn history_keys_use_the_first_match_and_respect_text_focus() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        let initial = app.chans.len();
        for (events, added) in [
            (vec![key(Key::T, C)], 1),
            (vec![key(Key::Z, C), key(Key::T, C)], 0),
            (vec![key(Key::Z, CS)], 1),
            (vec![key(Key::Z, C)], 0),
            (vec![key(Key::Y, C)], 1),
            (vec![key(Key::R, C)], 1),
            (vec![key(Key::Z, C)], 1),
        ] {
            run(&mut app, &ctx, events, 2, &mut frame);
            assert_eq!(app.chans.len(), initial + added);
        }
        assert!(app.rename.is_some());
    }

    /// Whole frames: idle, a shortcut going through `ops::run`, both windows open, loading.
    #[test]
    fn whole_frame() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        run(&mut app, &ctx, vec![], 3, &mut |app, ui| frame(app, ui));
        // Ctrl+S without a current preset opens the Save Preset dialog.
        run(&mut app, &ctx, vec![key(Key::S, C)], 1, &mut |app, ui| frame(app, ui));
        assert!(app.dialog_ui.save.is_some());
        app.whats_new = true;
        run(&mut app, &ctx, vec![], 3, &mut |app, ui| frame(app, ui));
        app.dialog_ui.save = None;
        // One frame for egui to drop the focus of the closed name field.
        run(&mut app, &ctx, vec![], 2, &mut |app, ui| frame(app, ui));
        assert!(ctx.memory(|m| m.focused().is_none()));
        // Ctrl+M toggles Map Mode (status bar in its Map Mode look).
        run(&mut app, &ctx, vec![key(Key::M, C)], 2, &mut |app, ui| frame(app, ui));
        assert!(app.map_mode);
        // File menu by pointer: click "File", then the first entry (Save Preset).
        app.dialog_ui.save = None;
        click(&mut app, &ctx, egui::pos2(25.0, 14.0));
        assert!(egui::Popup::is_any_open(&ctx), "File menu open");
        click(&mut app, &ctx, egui::pos2(60.0, 45.0));
        assert!(!egui::Popup::is_any_open(&ctx), "menu closed after an entry");
        assert!(app.dialog_ui.save.is_some(), "Save Preset entry ran");
        // Escape cancels the dialog (its name field has the focus) and nothing else.
        run(&mut app, &ctx, vec![], 2, &mut |app, ui| frame(app, ui));
        assert!(ctx.memory(|m| m.focused().is_some()), "name field focused");
        run(&mut app, &ctx, vec![key(Key::Escape, N)], 2, &mut |app, ui| {
            frame(app, ui)
        });
        assert!(app.dialog_ui.save.is_none(), "Escape closed Save Preset");
        assert!(app.map_mode, "Escape in the dialog did not run action 16");
        // `App::tick` recomputes `loading` from the loader, so the overlay is drawn on its own.
        run(&mut app, &ctx, vec![], 1, &mut |_, ui| loading_overlay(ui));
    }

    /// Runs one frame of the whole window with `events`, then a settling frame, and returns
    /// the texts of that last frame with where they were drawn.
    fn drawn_texts(app: &mut App, ctx: &egui::Context, events: Vec<egui::Event>) -> Vec<(String, egui::Rect)> {
        run(app, ctx, events, 1, &mut |app, ui| frame(app, ui));
        let t = ctx.input(|i| i.time) + 0.033;
        let mut out = ctx.run_ui(input(t, vec![]), |ui| frame(app, ui));
        out.textures_delta.clear();
        out.shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::epaint::Shape::Text(t) => {
                    Some((t.galley.text().to_string(), t.galley.rect.translate(t.pos.to_vec2())))
                }
                _ => None,
            })
            .collect()
    }

    /// The right edges of the shortcut texts drawn, which must all be one column.
    fn shortcut_column(texts: &[(String, egui::Rect)], menu: &str) -> f32 {
        let keys: Vec<f32> = texts
            .iter()
            .filter(|(t, _)| t.starts_with("Ctrl+") || t == "Del")
            .map(|(_, r)| r.right())
            .collect();
        assert!(
            keys.len() >= 5,
            "{menu}: shortcuts not drawn apart from their names: {texts:?}"
        );
        let (lo, hi) = keys
            .iter()
            .fold((f32::MAX, f32::MIN), |(lo, hi), &x| (lo.min(x), hi.max(x)));
        assert!(hi - lo < 0.5, "{menu}: shortcuts end at {keys:?}");
        hi
    }

    #[test]
    fn menu_shortcuts_are_right_aligned_the_same_way_in_every_menu() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        let texts = drawn_texts(&mut app, &ctx, vec![]);
        let find = |texts: &[(String, egui::Rect)], s: &str| {
            texts
                .iter()
                .find(|(t, _)| t == s)
                .map(|(_, r)| r.center())
                .unwrap_or_else(|| panic!("{s} not drawn"))
        };
        let press = |p, button, pressed| egui::Event::PointerButton {
            pos: p,
            button,
            pressed,
            modifiers: N,
        };
        // The Edit menu.
        let edit = find(&texts, "Edit");
        drawn_texts(&mut app, &ctx, vec![egui::Event::PointerMoved(edit)]);
        drawn_texts(&mut app, &ctx, vec![press(edit, egui::PointerButton::Primary, true)]);
        let texts = drawn_texts(&mut app, &ctx, vec![press(edit, egui::PointerButton::Primary, false)]);
        let menu = texts.iter().find(|(t, _)| t == "Undo").expect("Edit menu open").1;
        let right = shortcut_column(&texts, "Edit");
        // Right-aligned: no name reaches past the column's left, every key ends on it.
        assert!(right > menu.right() + 20., "{right} {menu:?}");
        drawn_texts(&mut app, &ctx, vec![key(Key::Escape, N)]);
        // A track's right-click menu.
        let name = app.chans[0].s.name.clone();
        let texts = drawn_texts(&mut app, &ctx, vec![]);
        // The strip header's name, not the device panel's title at the bottom.
        let strip = texts
            .iter()
            .find(|(t, r)| *t == name && r.top() < 100.)
            .map(|(_, r)| r.center())
            .expect("strip header drawn");
        drawn_texts(&mut app, &ctx, vec![egui::Event::PointerMoved(strip)]);
        drawn_texts(&mut app, &ctx, vec![press(strip, egui::PointerButton::Secondary, true)]);
        let texts = drawn_texts(
            &mut app,
            &ctx,
            vec![press(strip, egui::PointerButton::Secondary, false)],
        );
        assert!(texts.iter().any(|(t, _)| t == "Rename"), "strip menu open: {texts:?}");
        shortcut_column(&texts, "strip");
    }
}
