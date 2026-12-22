//! Top panel: menus File / Create / Edit / Options and the right-hand indicators.
//! Spec: `ui-main` sections 2.4 and 2.5.
use super::style::{col, theme};
use super::{Action, App, Cmd};
use crate::audio::Info;
use eframe::egui;
use egui::{Align, Align2, Color32, FontId, Layout, Sense, vec2};
use std::sync::atomic::Ordering;
use std::time::Duration;

/// State owned by this module.
#[derive(Default)]
pub struct State {
    pub(super) monitor: super::perfmon::State,
}

/// Top panel height, exact.
pub const TOP_H: f32 = 28.0;

const CPU_TIP: &str = "Audio processing load (time spent / buffer duration). Click for the Performance Monitor.";
const MIDI_TIP: &str = "MIDI Map Mode (Ctrl+M): click a control, then press a button on your controller";
/// How long the MIDI dot stays lit after a message.
const MIDI_LIT: Duration = Duration::from_millis(200);

/// One menu entry: label (its name, then a tab and its shortcut, see [`menu_item`]) or a
/// separator (`None`), and its action.
type Entry = Option<(&'static str, Action, i32)>;

/// A menu button for `label`: the name, and the shortcut after a tab right-aligned to the
/// menu's edge. Every menu with shortcuts uses it, so they all line up the same way (the
/// original padded each label with spaces, which lined up differently from menu to menu).
pub(super) fn menu_item(label: &str) -> egui::Button<'_> {
    match label.split_once('\t') {
        Some((name, keys)) => egui::Button::new(name).shortcut_text(keys),
        None => egui::Button::new(label),
    }
}

pub const CREATE_MENU: [Entry; 3] = [
    Some(("Insert Audio Track\tCtrl+T", Action::InsertAudio, 0)),
    Some(("Insert MIDI Track\tCtrl+Shift+T", Action::InsertMidi, 0)),
    Some(("Insert Return Track\tCtrl+Alt+T", Action::InsertReturn, 0)),
];

pub const EDIT_MENU: [Entry; 19] = [
    Some(("Undo\tCtrl+Z", Action::Undo, 0)),
    Some(("Redo\tCtrl+Y", Action::Redo, 0)),
    None,
    Some(("Copy\tCtrl+C", Action::Copy, 0)),
    Some(("Paste\tCtrl+V", Action::Paste, 0)),
    Some(("Duplicate\tCtrl+D", Action::Duplicate, 0)),
    Some(("Delete\tDel", Action::Delete, 0)),
    Some(("Move Left\t←", Action::Move, -1)),
    Some(("Move Right\t→", Action::Move, 1)),
    Some(("Rename\tCtrl+R", Action::Rename, 0)),
    Some(("Select All Tracks\tCtrl+A", Action::SelectAll, 0)),
    None,
    Some(("Group\tCtrl+G", Action::Group, 0)),
    Some(("Ungroup\tCtrl+Shift+G", Action::Ungroup, 0)),
    Some(("Fold/Unfold Group\tU", Action::Fold, 0)),
    None,
    Some(("Solo Selected\tS", Action::SoloSelected, 0)),
    Some(("(De)activate Selected\t0", Action::ActiveSelected, 0)),
    Some(("MIDI Map Mode\tCtrl+M", Action::MapMode, 0)),
];

pub const SAVE_PRESET: &str = "Save Preset\tCtrl+S";
pub const SAVE_PRESET_AS: &str = "Save Preset As...\tCtrl+Shift+S";
pub const LOAD_PRESET: &str = "Load Preset";
pub const NO_PRESETS: &str = "No presets saved yet";
pub const OPEN_PRESETS: &str = "Open Presets Folder";
pub const OPEN_RACKS: &str = "Open Racks Folder";
pub const OPEN_IRS: &str = "Open Impulse Responses Folder";
/// Where an "Open ... Folder" entry points.
type FolderFn = fn() -> std::path::PathBuf;
/// The "Open ... Folder" entries of the File menu, in menu order, after "Load Preset".
pub const FOLDER_ITEMS: [(&str, FolderFn); 3] = [
    (OPEN_PRESETS, crate::paths::presets_dir),
    (OPEN_RACKS, crate::paths::racks_dir),
    (OPEN_IRS, crate::paths::ir_dir),
];
pub const FILE_HIDE: &str = if cfg!(target_os = "macos") {
    "Minimize"
} else {
    "Hide to Tray\tX"
};
pub const QUIT: &str = "Quit Bubbleton";
pub const PREFERENCES: &str = "Preferences...\tCtrl+,";
pub const OPTIONS_HIDE: &str = if cfg!(target_os = "macos") {
    "Minimize"
} else {
    "Hide to Tray"
};

/// Text of the audio status label (audio-devices 2.3 "Top-bar status"). `sr` and the latency
/// use f64 formatting, so 48000.0 prints "48000".
pub fn audio_text(info: Option<&Info>) -> String {
    match info {
        None => "No audio device".to_string(),
        Some(i) => format!("{}  {} Hz  {} smp  {:.1} ms", i.out_name, i.sr, i.block, i.latency_ms),
    }
}

/// CPU box text and whether it is drawn in the warning colour. `load` 1.0 = 100 %.
pub fn cpu_text(load: f32) -> (String, bool) {
    let pct = (load * 100.0).round() as i32;
    (format!("CPU {pct} %"), pct >= 90)
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let t = theme();
    let frame = egui::Frame::new().fill(col(t.panel)).inner_margin(egui::Margin {
        left: 6,
        right: 6,
        top: 4,
        bottom: 4,
    });
    egui::Panel::top("top_bar")
        .exact_size(TOP_H)
        .resizable(false)
        .show_separator_line(true)
        .frame(frame)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.menu_button("File", |ui| file_menu(app, ui));
                ui.menu_button("Create", |ui| entries(app, ui, &CREATE_MENU));
                ui.menu_button("Edit", |ui| entries(app, ui, &EDIT_MENU));
                ui.menu_button("Options", |ui| options_menu(app, ui));
                if !app.sess.preset.is_empty() {
                    ui.label(egui::RichText::new(format!("Preset: {}", app.sess.preset)).color(col(t.dim)));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| indicators(app, ui));
            });
        });
}

fn queue(app: &mut App, ui: &egui::Ui, a: Action, p: i32) {
    app.queue(Cmd::Action(a, p));
    ui.close();
}

fn entries(app: &mut App, ui: &mut egui::Ui, list: &[Entry]) {
    for e in list {
        match e {
            Some((label, a, p)) => {
                // Undo and Redo with nothing to step to look disabled and do nothing.
                let enabled = match a {
                    Action::Undo => app.can_step(false),
                    Action::Redo => app.can_step(true),
                    _ => true,
                };
                if ui.add_enabled(enabled, menu_item(label)).clicked() {
                    queue(app, ui, *a, *p);
                }
            }
            None => {
                ui.separator();
            }
        }
    }
}

fn file_menu(app: &mut App, ui: &mut egui::Ui) {
    if ui.add(menu_item(SAVE_PRESET)).clicked() {
        queue(app, ui, Action::SavePreset, 0);
    }
    if ui.add(menu_item(SAVE_PRESET_AS)).clicked() {
        queue(app, ui, Action::SavePresetAs, 0);
    }
    ui.menu_button(LOAD_PRESET, |ui| {
        let names = crate::persist::list_presets();
        if names.is_empty() {
            ui.label(NO_PRESETS);
        }
        for n in names {
            if ui.button(&n).clicked() {
                app.queue(Cmd::LoadPreset(n));
                ui.close();
            }
        }
    });
    for (label, dir) in FOLDER_ITEMS {
        if ui.button(label).clicked() {
            let dir = dir();
            // Choice: failures are silent, as the original's `explorer` call reports nothing.
            let _ = std::fs::create_dir_all(&dir);
            let _ = open::that_detached(&dir);
            ui.close();
        }
    }
    ui.separator();
    if ui.add(menu_item(FILE_HIDE)).clicked() {
        hide(ui);
    }
    if ui.button(QUIT).clicked() {
        crate::shell::request_quit();
        ui.close();
    }
}

fn options_menu(app: &mut App, ui: &mut egui::Ui) {
    if ui.add(menu_item(PREFERENCES)).clicked() {
        queue(app, ui, Action::Preferences, 0);
    }
    if ui.add(menu_item(OPTIONS_HIDE)).clicked() {
        hide(ui);
    }
}

fn hide(ui: &egui::Ui) {
    crate::shell::HIDE.store(true, Ordering::SeqCst);
    ui.ctx().request_repaint();
    ui.close();
}

/// Right-hand indicators, drawn right to left: CPU box, MIDI dot, "MIDI" button, audio label.
fn indicators(app: &mut App, ui: &mut egui::Ui) {
    let t = theme();

    let (rect, resp) = ui.allocate_exact_size(vec2(78.0, 18.0), Sense::click());
    let (text, hot) = cpu_text(app.engine.cpu.get());
    ui.painter().rect_filled(rect, 2.0, col(t.field));
    let c = col(if hot { t.orange } else { t.text });
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, text, FontId::monospace(11.5), c);
    if resp.on_hover_text(CPU_TIP).clicked() {
        app.top_ui.monitor.open = !app.top_ui.monitor.open;
    }

    let (rect, _) = ui.allocate_exact_size(vec2(8.0, 18.0), Sense::hover());
    let lit = app.last_midi.is_some_and(|t0| t0.elapsed() < MIDI_LIT);
    ui.painter()
        .circle_filled(rect.center(), 3.0, col(if lit { t.text } else { t.field }));

    let (rect, resp) = ui.allocate_exact_size(vec2(40.0, 18.0), Sense::click());
    let (fill, tc) = if app.map_mode {
        (col(t.map), Color32::WHITE)
    } else {
        (col(t.field), col(t.text))
    };
    ui.painter().rect_filled(rect, 2.0, fill);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        "MIDI",
        FontId::monospace(11.5),
        tc,
    );
    if resp.on_hover_text(MIDI_TIP).clicked() {
        app.act(Action::MapMode);
    }

    let info = app.audio.as_ref().map(|b| b.info());
    let label = egui::Label::new(
        egui::RichText::new(audio_text(info))
            .font(FontId::monospace(11.0))
            .color(col(t.dim)),
    )
    .sense(Sense::click())
    .selectable(false);
    if ui.add(label).clicked() {
        app.act(Action::Preferences);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_status_text() {
        assert_eq!(audio_text(None), "No audio device");
        let info = Info {
            rates: vec![],
            blocks: vec![],
            sr: 48000.0,
            block: 256,
            in_ch: 2,
            out_ch: 2,
            latency_ms: 5.333,
            out_name: "Built-in Audio".into(),
        };
        assert_eq!(audio_text(Some(&info)), "Built-in Audio  48000 Hz  256 smp  5.3 ms");
    }

    #[test]
    fn cpu_box() {
        assert_eq!(cpu_text(0.0), ("CPU 0 %".to_string(), false));
        assert_eq!(cpu_text(0.894), ("CPU 89 %".to_string(), false));
        assert_eq!(cpu_text(0.896), ("CPU 90 %".to_string(), true));
        assert_eq!(cpu_text(f32::NAN).0, "CPU 0 %");
        assert_eq!(cpu_text(f32::INFINITY).0, "CPU 2147483647 %");
    }

    #[test]
    fn menu_strings() {
        let labels: Vec<&str> = EDIT_MENU.iter().flatten().map(|e| e.0).collect();
        assert_eq!(labels.len(), 16);
        assert_eq!(EDIT_MENU.iter().filter(|e| e.is_none()).count(), 3);
        assert_eq!(labels[6], "Move Left\t←");
        assert_eq!(EDIT_MENU[7].map(|e| e.2), Some(-1));
        assert_eq!(EDIT_MENU[8].map(|e| e.2), Some(1));
        assert_eq!(SAVE_PRESET, "Save Preset\tCtrl+S");
        assert_eq!(CREATE_MENU[1].map(|e| e.0), Some("Insert MIDI Track\tCtrl+Shift+T"));
        let folders = FOLDER_ITEMS.map(|(label, dir)| (label, dir()));
        assert_eq!(
            folders.each_ref().map(|f| f.0),
            [
                "Open Presets Folder",
                "Open Racks Folder",
                "Open Impulse Responses Folder"
            ]
        );
        assert_eq!(folders[1].1, crate::paths::racks_dir());
        assert_eq!(folders[2].1, crate::paths::ir_dir());
    }

    /// The Edit menu's entries drawn in a plain panel, with `events`: the colour each label
    /// was drawn in, by its first word, and where.
    fn edit_menu(
        app: &mut App,
        ctx: &egui::Context,
        events: Vec<egui::Event>,
    ) -> Vec<(String, egui::Color32, egui::Pos2)> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400., 600.))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| entries(app, ui, &EDIT_MENU));
        out.textures_delta.clear();
        out.shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => Some((
                    t.galley
                        .job
                        .text
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_owned(),
                    t.fallback_color,
                    t.pos + t.galley.rect.center().to_vec2(),
                )),
                _ => None,
            })
            .collect()
    }

    fn color_of(drawn: &[(String, egui::Color32, egui::Pos2)], word: &str) -> (egui::Color32, egui::Pos2) {
        drawn
            .iter()
            .find(|(w, ..)| w == word)
            .map(|(_, c, p)| (*c, *p))
            .unwrap_or_else(|| panic!("{word} not drawn: {drawn:?}"))
    }

    #[test]
    fn undo_and_redo_are_disabled_with_nothing_to_step_to() {
        use crate::model::Session;
        let mut app = App::blank(Session::default());
        app.begin_edits();
        let ctx = egui::Context::default();
        let drawn = edit_menu(&mut app, &ctx, vec![]);
        let (copy, _) = color_of(&drawn, "Copy");
        let (undo, at) = color_of(&drawn, "Undo");
        assert_ne!(undo, copy, "Undo looks enabled with an empty history");
        assert_ne!(color_of(&drawn, "Redo").0, copy);
        // A click on it queues nothing.
        let click = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        edit_menu(&mut app, &ctx, vec![egui::Event::PointerMoved(at)]);
        edit_menu(&mut app, &ctx, vec![click(true)]);
        edit_menu(&mut app, &ctx, vec![click(false)]);
        assert!(app.cmds.is_empty());
        // An edit not recorded yet is there to undo; once undone, Redo has it.
        app.chans[0].s.vol = -6.;
        let drawn = edit_menu(&mut app, &ctx, vec![]);
        assert_eq!(color_of(&drawn, "Undo").0, copy);
        assert_ne!(color_of(&drawn, "Redo").0, copy);
        app.undo_redo(false);
        let drawn = edit_menu(&mut app, &ctx, vec![]);
        assert_ne!(color_of(&drawn, "Undo").0, copy);
        assert_eq!(color_of(&drawn, "Redo").0, copy);
    }
}
