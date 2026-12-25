//! Save Preset, Save Rack and What's new windows.
//! Spec: `ui-main` section 2.8, `app-shell` section 2.7.
use super::App;
use super::style::{col, theme};
use eframe::egui;

/// State owned by this module.
#[derive(Default)]
pub struct State {
    /// Name buffer of the Save Preset dialog; `None` = closed.
    pub save: Option<String>,
    /// Top-level rack and its editable filename, while the dialog is open.
    pub save_rack: Option<SaveRack>,
    /// Release notes newer than the version the user last saw.
    pub whats_new_items: Vec<(&'static str, &'static str)>,
}

/// Location and initial name supplied by the rack's context menu.
pub struct SaveRack {
    pub strip: usize,
    pub dev: usize,
    pub name: String,
}

pub const SAVE_TITLE: &str = "Save Preset";
const SAVE_HELP: &str = "Saves all tracks, returns, plugins and MIDI mappings.";
const SAVE_HINT: &str = "Preset name";
pub const WHATS_NEW_TITLE: &str = concat!("What's new in Bubbleton ", env!("CARGO_PKG_VERSION"));

/// Bubbleton release notes, newest first. Keep older entries for users who skip releases.
pub const CHANGELOG: &[(&str, &str, &str)] = &[
    (
        "0.5.0",
        "Safer sessions",
        "A damaged value no longer resets the whole mixer, a save that fails tells you, and the last five good sessions are kept next to the current one.",
    ),
    (
        "0.5.0",
        "Map footswitches",
        "MIDI Map Mode (Ctrl+M) now learns program changes, so footswitches that send them can switch tracks, solos and devices.",
    ),
    (
        "0.5.0",
        "Settings in one click",
        "The Settings button at the top replaces the Options menu and opens the former Preferences. Hide to Tray (Minimize on macOS) is in the File menu.",
    ),
    (
        "0.4.0",
        "Faders are soap bubbles",
        "Each bubble shows its volume, stretches when you move it, ripples with the sound and bursts when you mute the track. Dragging, Shift for fine moves and double-click for 0 dB work as before.",
    ),
    (
        "0.4.0",
        "Night and Pearl",
        "Two new themes, one dark and one light. Your colours stay as they are until you pick one in Settings.",
    ),
    #[cfg(target_os = "linux")]
    (
        "0.3.0",
        "Plugins that crash no longer stop the sound",
        "Each plugin runs in a process of its own and is started again once if it crashes or freezes. A red sign on its tile tells you. Click the tile to reload a plugin that stays bypassed.",
    ),
    (
        "0.2.0",
        "RL-EQ",
        "A built-in equalizer with up to 100 bands, dynamic and spectral bands, and Zero Latency, Natural Phase or Linear Phase. Click its tile to open a resizable window with a spectrum analyzer.",
    ),
    (
        "0.2.0",
        "RL-2A and Voice Cleaner",
        "RL-2A is a tube-style leveling compressor with Comp and Limit modes. Voice Cleaner reduces steady hum and background noise on microphone tracks.",
    ),
    (
        "0.2.0",
        "CLAP plugins",
        "Bubbleton now loads CLAP plugins next to VST3 and VST2, with their editors, MIDI and sidechains. Rescan your plugins in Settings to list them.",
    ),
    (
        "0.2.0",
        "Undo, copy and paste",
        "Undo and Redo in the Edit menu cover the last 100 changes. Copy, cut and paste devices or tracks, and select several devices at once to move, group or delete them.",
    ),
    #[cfg(target_os = "linux")]
    (
        "0.2.0",
        "Programs in Audio From and Audio To",
        "Choose a running program in Audio From to hear it on a track, or in Audio To to let it record a strip. This needs PipeWire with WirePlumber.",
    ),
    (
        "0.2.0",
        "Performance Monitor",
        "Click CPU to see each device's load and latency. Strips that stay silent for 30 seconds pause their plugins, and wake at once on sound or MIDI.",
    ),
    (
        "0.2.0",
        "Favourites and Ableton themes",
        "Right-click a plugin in the browser to pin it to the top. Drop an Ableton Live theme (.ask) onto the window to use its colours.",
    ),
    (
        "0.1.0",
        "Welcome to Bubbleton",
        "Bubbleton is a live mixer and plugin host for macOS and Linux. Create audio, MIDI, group and return tracks, route your mix, and host VST3 and VST2 plugins.",
    ),
    (
        "0.1.0",
        if cfg!(target_os = "macos") {
            "Core Audio and Core MIDI"
        } else {
            "Audio and MIDI through PipeWire"
        },
        "Pick your input and output device and tick your MIDI inputs in Settings. Choose additional devices per track under Audio From and Audio To.",
    ),
    (
        "0.1.0",
        "Built-in effects and tools",
        "Includes Limiter, Utility, Adaptive Gate (with Learn Noise), IR Loader, IR Capture and a Strobe Tuner right in the device strip.",
    ),
    (
        "0.1.0",
        "Sidechaining and smart memory",
        "Route any track, group or return as a sidechain into Adaptive Gate or sidechain-capable plugins. Switching off a track, rack or plugin unloads it to save memory.",
    ),
    (
        "0.1.0",
        "Racks, folding and expanded mixer",
        "Drag plugins in and out of parallel Audio Effect Racks, save racks as .bubbletonrack files, double-click titles to fold devices, and expand sends and pan into knobs.",
    ),
    (
        "0.1.0",
        "Themes and presets",
        "Pick Classic Dark, Classic Light, Cool Dark or Warm Dark in Settings, or drop a theme .json file onto the window. Files live in Documents/Bubbleton.",
    ),
];

/// All headings and bodies for callers opening the window without a version filter.
pub const WHATS_NEW: &[(&str, &str)] = &{
    let mut items = [("", ""); CHANGELOG.len()];
    let mut i = 0;
    while i < CHANGELOG.len() {
        let (_, heading, body) = CHANGELOG[i];
        items[i] = (heading, body);
        i += 1;
    }
    items
};

/// Entries since the previous launch, in display order.
pub fn entries_since(seen: &str) -> Vec<(&'static str, &'static str)> {
    CHANGELOG
        .iter()
        .filter(|(version, _, _)| crate::model::version_newer(version, seen))
        .map(|&(_, heading, body)| (heading, body))
        .collect()
}

/// The name a submitted buffer is saved under: the buffer without `\ / : * ? " < > |`, or
/// `None` when nothing is left (the dialog then stays open).
pub fn submit_name(buf: &str) -> Option<String> {
    let clean = crate::persist::clean_preset_name(buf);
    (!clean.is_empty()).then_some(clean)
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    save_dialog(app, ui);
    save_rack_dialog(app, ui);
    whats_new(app, ui);
}

/// Opens the Save Preset dialog (Save Preset As, or Save Preset without a current name).
pub fn open_save(app: &mut App) {
    app.dialog_ui.save = Some(app.sess.preset.clone());
}

fn save_dialog(app: &mut App, ui: &mut egui::Ui) {
    let Some(mut buf) = app.dialog_ui.save.take() else {
        return;
    };
    let mut open = true;
    let mut submit = false;
    egui::Window::new(SAVE_TITLE)
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        // No position: egui's automatic placement puts it at (16, 16), as in screen 28a.
        .show(ui.ctx(), |ui| {
            ui.add(egui::Label::new(SAVE_HELP).wrap());
            let edit = egui::TextEdit::singleline(&mut buf)
                .hint_text(SAVE_HINT)
                .desired_width(240.0);
            ui.add(edit).request_focus();
            submit = ui.button("Save").clicked();
        });
    let (enter, escape) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
    if (submit || enter)
        && let Some(name) = submit_name(&buf)
    {
        app.save_preset(&name);
        return;
    }
    if open && !escape {
        app.dialog_ui.save = Some(buf);
    }
}

/// Open the rack name editor with the rack's current name.
pub fn open_save_rack(app: &mut App, strip: usize, dev: usize, name: String) {
    app.dialog_ui.save_rack = Some(SaveRack { strip, dev, name });
}

fn rack_name(buf: &str) -> Option<String> {
    let clean = crate::persist::clean_rack_name(buf);
    (!clean.is_empty()).then_some(clean)
}

fn save_rack_dialog(app: &mut App, ui: &mut egui::Ui) {
    let Some(mut dialog) = app.dialog_ui.save_rack.take() else {
        return;
    };
    let mut open = true;
    let mut submit = false;
    egui::Window::new("Save Rack")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .show(ui.ctx(), |ui| {
            ui.add(egui::Label::new(
                "Saves this rack with all its plugins and their settings as a file you can send.\nAnyone with the same plugins drops it onto Bubbleton to add it.",
            ).wrap());
            ui.add(egui::TextEdit::singleline(&mut dialog.name).hint_text("Rack name").desired_width(240.0))
                .request_focus();
            submit = ui.button("Save").clicked();
        });
    if !open || super::widgets::escape_pressed(ui) {
        return;
    }
    if (submit || ui.input(|i| i.key_pressed(egui::Key::Enter)))
        && let Some(clean) = rack_name(&dialog.name)
    {
        save_rack(app, dialog.strip, dialog.dev, clean);
    } else {
        app.dialog_ui.save_rack = Some(dialog);
    }
}

fn save_rack(app: &mut App, strip: usize, dev: usize, clean: String) {
    let Some(chan) = app.chans.get_mut(strip) else { return };
    let Some(rack) = chan.s.plugins.get_mut(dev).filter(|p| p.is_rack()) else {
        return;
    };
    if let Some(live) = chan.live.get(dev) {
        crate::device::sync_states(std::slice::from_mut(rack), std::slice::from_ref(live));
    }
    rack.name.clone_from(&clean);
    app.dirty = true;
    app.status = match crate::persist::save_rack(&clean, rack) {
        Ok(path) => {
            super::browser::rack_saved(&mut app.sess, &path);
            let _ = open::that_detached(crate::paths::racks_dir());
            format!("Saved rack '{clean}' in Documents/Bubbleton/Racks. Send that file; others drop it on Bubbleton.")
        }
        Err(e) => format!("Could not save rack: {e}"),
    };
}

fn whats_new(app: &mut App, ui: &mut egui::Ui) {
    if !app.whats_new {
        app.dialog_ui.whats_new_items.clear();
        return;
    }
    let items = if app.dialog_ui.whats_new_items.is_empty() {
        WHATS_NEW
    } else {
        &app.dialog_ui.whats_new_items
    };
    let t = theme();
    let mut open = true;
    let mut got_it = false;
    egui::Window::new(WHATS_NEW_TITLE)
        .open(&mut open)
        .default_size([380.0, 420.0])
        .vscroll(true)
        // Choice: not collapsible, like the Save Preset window (the original's flags are unknown).
        .collapsible(false)
        .show(ui.ctx(), |ui| {
            ui.set_max_width(380.0);
            for &(head, body) in items {
                ui.label(egui::RichText::new(head).strong().color(col(t.orange)));
                ui.add(egui::Label::new(body).wrap());
                ui.add_space(6.0);
            }
            got_it = ui.button("Got it").clicked();
        });
    app.whats_new = open && !got_it;
    if !app.whats_new {
        app.dialog_ui.whats_new_items.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_name_rule() {
        assert_eq!(submit_name(r#"My: "Live" Set?"#), Some("My Live Set".to_string()));
        assert_eq!(submit_name("  été  "), Some("  été  ".to_string()));
        assert_eq!(submit_name(r#"\/:*?"<>|"#), None);
        assert_eq!(submit_name(""), None);
    }

    #[test]
    fn rack_name_rule() {
        assert_eq!(rack_name("  été  "), Some("été".into()));
        assert_eq!(rack_name(" / Bass:* "), Some(" Bass".into()));
        assert_eq!(rack_name(r#"  \/:*?"<>| "#), None);
        assert_eq!(rack_name("  "), None);
    }

    #[test]
    fn rack_dialog_rejects_empty_name_and_cancels_on_escape() {
        let mut app = App::blank(crate::model::Session::default());
        app.chans[0].s.plugins.push(crate::model::PluginDesc::rack());
        open_save_rack(&mut app, 0, 0, " ?* ".into());
        let ctx = egui::Context::default();
        for key in [egui::Key::Enter, egui::Key::Escape] {
            let input = egui::RawInput {
                events: vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| show(&mut app, ui));
            out.textures_delta.clear();
            assert_eq!(app.dialog_ui.save_rack.is_some(), key == egui::Key::Enter);
            assert!(!app.dirty);
        }
    }

    #[test]
    fn changelog_filters_by_version() {
        assert_eq!(entries_since(""), WHATS_NEW);
        assert_eq!(entries_since("0.0.9"), WHATS_NEW);
        assert!(entries_since(crate::model::VERSION).is_empty());
        assert!(entries_since("999.0.0").is_empty());
        assert!(entries_since("bad").is_empty());
    }

    #[test]
    fn whats_new_texts() {
        assert!(WHATS_NEW_TITLE.ends_with(crate::model::VERSION));
        assert!(!WHATS_NEW.is_empty());
        assert!(
            WHATS_NEW
                .iter()
                .all(|(head, body)| !head.is_empty() && body.ends_with('.'))
        );
    }
}
