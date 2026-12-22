//! Plugin browser window. Specs: `clap-scan-browser` 2.13 and `select-edits` 2.3.
use super::style::{col, readable_on, theme};
use super::{App, BrowserTarget, Cmd, DevLoc};
use crate::builtin;
use crate::model::{Entry, PluginDesc, RACK_NAME, Session, Theme};
use eframe::egui;
use std::path::PathBuf;

/// State owned by this module.
#[derive(Default)]
pub struct State {
    /// The search text. Kept when the window is closed and opened again (a choice: the spec
    /// leaves it open).
    search: String,
    /// The window was shown in the previous frame (the search field takes the focus on open).
    was_open: bool,
    /// Selection survives filtering and rescans by key. The anchor stays a display index.
    selected: Vec<String>,
    anchor: usize,
    /// Cached filtered rows and the inputs they were built from.
    cached_query: String,
    cached_chain: bool,
    cached_sig: (usize, usize, usize, usize),
    cached_favs: Vec<String>,
    cached_hidden_racks: Vec<String>,
    cached_racks: Vec<(String, PathBuf)>,
    cached_rows: Vec<Row>,
}

impl State {
    /// Only a plain plugin click or a rack click produces an insertion.
    fn click(&mut self, index: usize, mods: egui::Modifiers) -> Option<Item> {
        let row = self.cached_rows.get(index)?;
        let Some(key) = &row.key else { return Some(row.item) };
        let first = self.cached_rows.partition_point(|r| r.key.is_none());
        let i = index - first;
        if mods.shift {
            let plugins = &self.cached_rows[first..];
            let end = self.anchor.max(i).min(plugins.len() - 1);
            self.selected = plugins[self.anchor.min(i)..=end]
                .iter()
                .filter_map(|r| r.key.clone())
                .collect();
        } else if mods.command || mods.ctrl {
            toggle(&mut self.selected, key);
            self.anchor = i;
        } else {
            return Some(row.item);
        }
        None
    }

    fn drag(&mut self, index: usize, plugins: &[Entry]) -> Vec<PluginDesc> {
        let Some(key) = self.cached_rows.get(index).and_then(|row| row.key.as_ref()) else {
            return Vec::new();
        };
        if !self.selected.contains(key) {
            self.selected.clear();
            self.selected.push(key.clone());
        }
        // Resolve keys against the current rows, in display order. A rescan may have
        // removed selected plugins or assigned their former indices to others.
        let selected: std::collections::HashSet<_> = self.selected.iter().collect();
        self.cached_rows
            .iter()
            .filter(|row| row.key.as_ref().is_some_and(|key| selected.contains(key)))
            .filter_map(|row| match row.item {
                // A row built before a rescan may name an index that now holds another plugin.
                Item::Plugin(i) => plugins
                    .get(i)
                    .filter(|e| row.key.as_ref() == Some(&entry_key(e)))
                    .map(entry_desc),
                item => desc(item, plugins),
            })
            .collect()
    }
}

#[derive(Clone)]
struct PluginDrag(Vec<PluginDesc>);

/// Ignore portions of a drop target covered by the browser or another window.
pub(super) fn drag_pointer(ui: &egui::Ui, rect: egui::Rect) -> Option<egui::Pos2> {
    if ui.rect_contains_pointer(rect) && egui::DragAndDrop::has_payload_of_type::<PluginDrag>(ui.ctx()) {
        ui.ctx().pointer_interact_pos()
    } else {
        None
    }
}

/// Consume the drag once, deferring the device edit until drawing is complete.
pub(super) fn drop_at(app: &mut App, ui: &egui::Ui, to: DevLoc) {
    if ui.input(|i| i.pointer.primary_released())
        && let Some(drag) = egui::DragAndDrop::take_payload::<PluginDrag>(ui.ctx())
    {
        app.queue(Cmd::DropPlugins(to, std::sync::Arc::unwrap_or_clone(drag).0));
    }
}

fn release_modifiers(input: &egui::InputState) -> egui::Modifiers {
    input
        .events
        .iter()
        .rev()
        .find_map(|e| match e {
            egui::Event::PointerButton {
                pressed: false,
                modifiers,
                ..
            } => Some(*modifiers),
            _ => None,
        })
        .unwrap_or(input.modifiers)
}

/// Keep the search and anchor across openings, but start with no selected plugins.
pub(super) fn close(app: &mut App) {
    app.browser = None;
    app.browser_ui.was_open = false;
    app.browser_ui.selected.clear();
}

/// Match the actual file stem after filename cleanup, and only after a successful save.
pub(super) fn rack_saved(sess: &mut Session, path: &std::path::Path) {
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
        sess.hidden_racks.retain(|name| name != stem);
    }
}

fn plugins_sig(plugins: &[Entry]) -> (usize, usize, usize, usize) {
    (
        plugins.as_ptr() as usize,
        plugins.len(),
        plugins.first().map_or(0, |e| e.name.len()),
        plugins.last().map_or(0, |e| e.name.len()),
    )
}

/// What a browser row inserts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Rack,
    SavedRack(usize),
    /// Index in `builtin::LIST`.
    Builtin(usize),
    /// Index in the plugin catalogue.
    Plugin(usize),
}

/// One row: its text, whether it is drawn in orange, and what it inserts.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    text: String,
    orange: bool,
    item: Item,
    key: Option<String>,
    favourite: bool,
}

/// Racks cannot nest. Favourites keep the same built-ins-then-catalogue order as other plugins.
fn rows(chain_target: bool, sess: &Session, racks: &[(String, PathBuf)], query: &str) -> Vec<Row> {
    let q = query.to_lowercase();
    let keep = |name: &str| q.is_empty() || name.to_lowercase().contains(&q);
    let mut v = Vec::new();
    if !chain_target {
        if keep(RACK_NAME) {
            v.push(Row {
                text: format!("{RACK_NAME}   (parallel chains)"),
                orange: true,
                item: Item::Rack,
                key: None,
                favourite: false,
            });
        }
        for (i, (stem, _)) in racks.iter().enumerate() {
            if keep(stem) && !sess.hidden_racks.contains(stem) {
                v.push(Row {
                    text: format!("{stem}   (saved rack)"),
                    orange: true,
                    item: Item::SavedRack(i),
                    key: None,
                    favourite: false,
                });
            }
        }
    }
    let first_plugin = v.len();
    let mut plugin = |item, name: &str, tag: &str, key: String| {
        let favourite = sess.favs.contains(&key);
        let star = if favourite { "* " } else { "" };
        v.push(Row {
            text: format!("{star}{name}   {tag}"),
            orange: matches!(item, Item::Builtin(_)),
            item,
            key: Some(key),
            favourite,
        });
    };
    for (i, (path, name)) in builtin::LIST.iter().enumerate() {
        if keep(name) {
            plugin(Item::Builtin(i), name, "(built-in)", format!("{path}|"));
        }
    }
    for (i, e) in sess.plugins.iter().enumerate() {
        if keep(&e.name) {
            let fmt = if e.vst3 {
                "VST3"
            } else if crate::device::is_clap_path(&e.path) {
                "CLAP"
            } else {
                "VST2"
            };
            plugin(Item::Plugin(i), &e.name, fmt, entry_key(e));
        }
    }
    v[first_plugin..].sort_by_key(|row| !row.favourite);
    v
}

/// The favourite and selection key of a catalogue entry.
fn entry_key(e: &Entry) -> String {
    format!("{}|{}", e.path, e.cid)
}

fn toggle(keys: &mut Vec<String>, key: &str) {
    if keys.iter().any(|k| k == key) {
        keys.retain(|k| k != key);
    } else {
        keys.push(key.to_owned());
    }
}

fn edit_row(app: &mut App, index: usize) {
    let Some(row) = app.browser_ui.cached_rows.get(index) else {
        return;
    };
    if let Some(key) = &row.key {
        toggle(&mut app.sess.favs, key);
    } else if let Item::SavedRack(i) = row.item
        && let Some((stem, _)) = app.browser_ui.cached_racks.get(i)
    {
        app.sess.hidden_racks.push(stem.clone());
    } else {
        return;
    }
    app.dirty = true;
}

fn row_menu(ui: &mut egui::Ui, row: &Row) -> bool {
    match row.item {
        Item::Rack => false,
        Item::SavedRack(_) => ui
            .button("Remove from List")
            .on_hover_text(
                "The rack's file stays in the Racks folder (File menu). Saving a rack with this name brings it back.",
            )
            .clicked(),
        _ => ui
            .button(if row.favourite {
                "Remove from Favorites"
            } else {
                "Add to Favorites"
            })
            .clicked(),
    }
}

/// The description a row inserts, `None` for a catalogue index that no longer exists.
fn desc(item: Item, plugins: &[Entry]) -> Option<PluginDesc> {
    match item {
        Item::Rack => Some(PluginDesc::rack()),
        Item::SavedRack(_) => None,
        Item::Builtin(i) => builtin::LIST.get(i).map(|(path, name)| PluginDesc::builtin(path, name)),
        Item::Plugin(i) => plugins.get(i).map(entry_desc),
    }
}

/// A new device description for a catalogue entry: on, with no stored state.
fn entry_desc(e: &Entry) -> PluginDesc {
    PluginDesc {
        uid: 0,
        path: e.path.clone(),
        cid: e.cid.clone(),
        name: e.name.clone(),
        enabled: true,
        state: String::new(),
        chains: None,
        sidechain: None,
        folded: false,
    }
}

fn title(target: BrowserTarget) -> &'static str {
    if target.chain.is_some() {
        "Add Audio Effect to Chain"
    } else {
        "Add Audio Effect"
    }
}

fn choose(app: &mut App, target: BrowserTarget, item: Item) {
    if let Item::SavedRack(i) = item {
        if target.chain.is_none()
            && let Some((_, path)) = app.browser_ui.cached_racks.get(i)
        {
            app.queue(Cmd::LoadRack(target.strip, path.clone()));
            close(app);
        }
    } else if let Some(d) = desc(item, &app.sess.plugins) {
        app.queue(Cmd::InsertDev(target, d));
    }
}

/// Shows the browser while open. A click queues an insert or a rack load.
pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let Some(target) = app.browser else {
        close(app);
        return;
    };
    let just_opened = !app.browser_ui.was_open;
    app.browser_ui.was_open = true;
    let t = theme();
    let ctx = ui.ctx().clone();
    let mut open = true;
    let mut chosen = None;
    let mut edit = None;
    let mut rescan = false;
    let scanning = app.scanning;
    let plugins = &app.sess.plugins;
    let st = &mut app.browser_ui;
    egui::Window::new(title(target))
        // One window whatever the title, so it keeps its place between strip and chain targets.
        .id(egui::Id::unique("bubbleton_plugin_browser"))
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_width(340.0)
        .max_height(420.0)
        .show(&ctx, |ui| {
            ui.horizontal(|ui| {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut st.search)
                        .hint_text("Search")
                        .desired_width(200.0),
                );
                if just_opened {
                    r.request_focus();
                }
                if ui.add_enabled(!scanning, egui::Button::new("Rescan")).clicked() {
                    rescan = true;
                }
            });
            if scanning {
                ui.label("Scanning plugins...");
            }
            let chain_target = target.chain.is_some();
            let racks = if chain_target {
                Vec::new()
            } else {
                crate::persist::list_racks()
            };
            let sig = plugins_sig(plugins);
            if just_opened
                || st.cached_chain != chain_target
                || st.cached_sig != sig
                || st.cached_query != st.search
                || st.cached_racks != racks
                || st.cached_favs != app.sess.favs
                || st.cached_hidden_racks != app.sess.hidden_racks
            {
                st.cached_rows = rows(chain_target, &app.sess, &racks, &st.search);
                st.cached_favs.clone_from(&app.sess.favs);
                st.cached_hidden_racks.clone_from(&app.sess.hidden_racks);
                st.cached_racks = racks;
                st.cached_query.clear();
                st.cached_query.push_str(&st.search);
                st.cached_chain = chain_target;
                st.cached_sig = sig;
            }
            let row_h = ui
                .spacing()
                .interact_size
                .y
                .max(ui.text_style_height(&egui::TextStyle::Button) + 2.0 * ui.spacing().button_padding.y);
            egui::ScrollArea::vertical().auto_shrink([false, true]).show_rows(
                ui,
                row_h,
                st.cached_rows.len(),
                |ui, range| {
                    for index in range {
                        let row = &st.cached_rows[index];
                        let selected = row.key.as_ref().is_some_and(|key| st.selected.contains(key));
                        let color = row_color(&t, row.orange, selected.then(|| ui.visuals().selection.bg_fill));
                        let label = egui::RichText::new(&row.text).color(color);
                        let mut r = if row.key.is_some() {
                            ui.add(egui::Button::selectable(selected, label).sense(egui::Sense::click_and_drag()))
                        } else {
                            ui.selectable_label(false, label)
                        };
                        if let Item::Plugin(i) = row.item
                            && let Some(e) = plugins.get(i)
                        {
                            r = r.on_hover_text(&e.path);
                        }
                        if row.item != Item::Rack {
                            r.context_menu(|ui| {
                                if row_menu(ui, row) {
                                    edit = Some(index);
                                    ui.close();
                                }
                            });
                        }
                        if r.drag_started_by(egui::PointerButton::Primary) {
                            r.dnd_set_drag_payload(PluginDrag(st.drag(index, plugins)));
                        } else if r.clicked() {
                            chosen = st.click(index, ui.input(release_modifiers));
                        }
                    }
                },
            );
        });
    if rescan {
        app.start_scan();
    }
    if let Some(index) = edit {
        edit_row(app, index);
    }
    if let Some(item) = chosen {
        choose(app, target, item);
    }
    if !open {
        close(app);
    }
}

/// A row's text colour: orange for built-ins and racks, else the theme's text. On the
/// selection fill it is whatever of the theme reads there at 4.5:1, row by row.
fn row_color(t: &Theme, orange: bool, selection: Option<egui::Color32>) -> egui::Color32 {
    let preferred = if orange { t.orange } else { t.text };
    selection.map_or(col(preferred), |fill| readable_on(t, preferred, fill))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BUILTIN_IRCAPTURE, BUILTIN_LIMITER, Session};

    fn cat() -> Vec<Entry> {
        vec![
            Entry {
                name: "ZamComp".into(),
                path: "/p/ZamComp.vst3".into(),
                cid: "AB".into(),
                vst3: true,
            },
            Entry {
                name: "Wolf Shaper".into(),
                path: "/p/wolf.so".into(),
                cid: String::new(),
                vst3: false,
            },
            Entry {
                name: "ZaMaximX2".into(),
                path: "/p/max.so".into(),
                cid: String::new(),
                vst3: false,
            },
        ]
    }

    fn texts(v: &[Row]) -> Vec<&str> {
        v.iter().map(|r| r.text.as_str()).collect()
    }

    #[test]
    fn row_texts_and_order() {
        let c = Session {
            plugins: cat(),
            ..Default::default()
        };
        let racks = vec![
            ("GuitarRoomMic".into(), "GuitarRoomMic.bubbletonrack".into()),
            ("Microphone".into(), "Microphone.bubbletonrack".into()),
        ];
        let all = rows(false, &c, &racks, "");
        assert_eq!(
            texts(&all),
            vec![
                "Audio Effect Rack   (parallel chains)",
                "GuitarRoomMic   (saved rack)",
                "Microphone   (saved rack)",
                "RL-EQ   (built-in)",
                "RL-2A   (built-in)",
                "Limiter   (built-in)",
                "Utility   (built-in)",
                "Adaptive Gate   (built-in)",
                "Voice Cleaner   (built-in)",
                "IR Loader   (built-in)",
                "IR Capture   (built-in)",
                "Strobe Tuner   (built-in)",
                "ZamComp   VST3",
                "Wolf Shaper   VST2",
                "ZaMaximX2   VST2",
            ]
        );
        let orange = 3 + crate::model::BUILTINS.len();
        assert!(all[..orange].iter().all(|r| r.orange) && all[orange..].iter().all(|r| !r.orange));
        // A chain target offers no rack.
        let chain = rows(true, &c, &racks, "");
        assert_eq!(chain, all[3..]);
        assert!(rows(true, &c, &racks, "mic").is_empty());
        assert_eq!(
            texts(&rows(false, &c, &racks, "mIc")),
            ["GuitarRoomMic   (saved rack)", "Microphone   (saved rack)"]
        );
        assert_eq!(chain[0].item, Item::Builtin(0));
    }

    #[test]
    fn favourites_after_visible_racks_keep_catalogue_order() {
        let mut sess = Session {
            plugins: cat(),
            favs: vec![
                "/p/max.so|".into(),
                "/p/ZamComp.vst3|AB".into(),
                "builtin:utility|".into(),
            ],
            hidden_racks: vec!["Room".into()],
            ..Default::default()
        };
        sess.plugins.push(Entry {
            name: "ZamVerb".into(),
            path: "/p/verb.ClAp".into(),
            cid: "org.verb".into(),
            vst3: false,
        });
        let racks = vec![
            ("Room".into(), "Room.bubbletonrack".into()),
            ("room".into(), "room.bubbletonrack".into()),
        ];
        let all = rows(false, &sess, &racks, "");
        assert_eq!(
            texts(&all[..6]),
            [
                "Audio Effect Rack   (parallel chains)",
                "room   (saved rack)",
                "* Utility   (built-in)",
                "* ZamComp   VST3",
                "* ZaMaximX2   VST2",
                "RL-EQ   (built-in)",
            ]
        );
        assert!(all[2].orange && !all[3].orange);
        assert_eq!(
            texts(&rows(true, &sess, &racks, "ZAm")),
            ["* ZamComp   VST3", "* ZaMaximX2   VST2", "ZamVerb   CLAP"]
        );
        assert!(rows(false, &sess, &racks, "*").is_empty());
    }

    #[test]
    fn favourites_and_hidden_racks_survive_saving_without_removing_files() {
        let dir = std::env::temp_dir().join(format!("bubbleton-browser-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("session.json");
        let rack = dir.join("Quest.bubbletonrack");
        let bytes = serde_json::to_vec(&PluginDesc::rack()).unwrap();
        std::fs::write(&rack, &bytes).unwrap();
        let mut app = App::blank(Session {
            plugins: cat(),
            ..Default::default()
        });
        app.browser_ui.cached_racks = vec![("Quest".into(), rack.clone())];
        app.browser_ui.cached_rows = rows(false, &app.sess, &app.browser_ui.cached_racks, "quest");
        edit_row(&mut app, 0);
        assert!(app.dirty);
        assert_eq!(app.sess.hidden_racks, ["Quest"]);
        app.dirty = false;
        app.browser_ui.cached_rows = rows(true, &app.sess, &[], "zamcomp");
        edit_row(&mut app, 0);
        assert!(app.dirty);
        app.sess.strips = app.chans.iter().map(|ch| ch.s.clone()).collect();
        crate::persist::save_session_to(&file, &app.sess).unwrap();
        (app.sess, _) = crate::persist::load_session_from(&file);
        assert_eq!(app.sess.favs, ["/p/ZamComp.vst3|AB"]);
        assert!(rows(false, &app.sess, &app.browser_ui.cached_racks, "quest").is_empty());
        assert_eq!(std::fs::read(&rack).unwrap(), bytes);
        rack_saved(&mut app.sess, &rack);
        assert_eq!(
            texts(&rows(false, &app.sess, &app.browser_ui.cached_racks, "quest")),
            ["Quest   (saved rack)"]
        );
        app.browser_ui.cached_rows = rows(true, &app.sess, &[], "");
        edit_row(&mut app, 0);
        assert!(app.sess.favs.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn choosing_filtered_rack_loads_its_path_and_closes() {
        let mut app = App::blank(Session::default());
        let target = BrowserTarget { strip: 2, chain: None };
        app.browser = Some(target);
        app.browser_ui.cached_racks = vec![
            ("A".into(), "A.bubbletonrack".into()),
            ("B".into(), "B.bubbletonrack".into()),
        ];
        let filtered = rows(false, &app.sess, &app.browser_ui.cached_racks, "b");
        choose(&mut app, target, filtered[0].item);
        assert_eq!(app.cmds, [Cmd::LoadRack(2, "B.bubbletonrack".into())]);
        assert_eq!(app.browser, None);
    }

    #[test]
    fn filter() {
        let c = Session {
            plugins: cat(),
            ..Default::default()
        };
        assert_eq!(
            texts(&rows(false, &c, &[], "ZAM")),
            vec!["ZamComp   VST3", "ZaMaximX2   VST2"]
        );
        assert_eq!(
            texts(&rows(false, &c, &[], "ir ")),
            vec!["IR Loader   (built-in)", "IR Capture   (built-in)"]
        );
        assert_eq!(
            texts(&rows(false, &c, &[], "rack")),
            vec!["Audio Effect Rack   (parallel chains)"]
        );
        assert!(rows(true, &c, &[], "rack").is_empty());
        // The suffixes are not part of what is searched.
        assert!(rows(false, &c, &[], "vst").is_empty());
        assert!(rows(false, &c, &[], "built-in").is_empty());
    }

    #[test]
    fn ranges_use_filtered_plugin_indices_and_keep_the_ctrl_anchor() {
        let sess = Session {
            plugins: cat(),
            ..Default::default()
        };
        let racks = vec![("Zam Rack".into(), "Zam Rack.bubbletonrack".into())];
        let mut st = State {
            cached_rows: rows(false, &sess, &racks, "Zam"),
            ..Default::default()
        };
        let shift = egui::Modifiers::SHIFT;
        let ctrl = egui::Modifiers::CTRL;
        assert_eq!(st.click(0, shift), Some(Item::SavedRack(0)));
        assert_eq!(st.click(2, shift), None);
        assert_eq!(st.selected, ["/p/ZamComp.vst3|AB", "/p/max.so|"]);
        assert_eq!(st.click(2, ctrl), None);
        assert_eq!(st.selected, ["/p/ZamComp.vst3|AB"]);
        assert_eq!(st.anchor, 1);
        assert_eq!(st.click(1, shift | ctrl), None);
        assert_eq!(st.selected, ["/p/ZamComp.vst3|AB", "/p/max.so|"]);
        assert_eq!(st.click(2, shift), None);
        assert_eq!(st.selected, ["/p/max.so|"]);
        st.cached_rows = rows(false, &sess, &[], "wolf");
        assert_eq!(st.click(0, egui::Modifiers::COMMAND), None);
        assert_eq!(st.selected, ["/p/max.so|", "/p/wolf.so|"]);
        assert_eq!(st.click(0, egui::Modifiers::NONE), Some(Item::Plugin(1)));
        assert_eq!(st.selected.len(), 2);
        assert_eq!(st.click(0, shift), None);
        assert_eq!(st.selected, ["/p/wolf.so|"]);
    }

    #[test]
    fn drag_uses_current_rows_after_search_and_rescan() {
        let mut sess = Session {
            plugins: cat(),
            favs: vec!["/p/max.so|".into()],
            ..Default::default()
        };
        let mut st = State {
            cached_rows: rows(false, &sess, &[], "zam"),
            ..Default::default()
        };
        st.click(1, egui::Modifiers::CTRL);
        st.click(0, egui::Modifiers::CTRL);
        assert_eq!(
            st.drag(1, &sess.plugins),
            [entry_desc(&sess.plugins[2]), entry_desc(&sess.plugins[0])]
        );
        st.cached_rows = rows(false, &sess, &[], "max");
        assert_eq!(st.drag(0, &sess.plugins), [entry_desc(&sess.plugins[2])]);
        assert_eq!(st.selected.len(), 2);

        st.cached_rows = rows(false, &sess, &[], "");
        st.click(st.cached_rows.len() - 1, egui::Modifiers::CTRL);
        sess.plugins.truncate(1);
        st.cached_rows = rows(false, &sess, &[], "zam");
        assert_eq!(st.drag(0, &sess.plugins), [entry_desc(&sess.plugins[0])]);
        assert!(st.drag(50, &sess.plugins).is_empty());
        // Rows from before a rescan that put another plugin at the same index insert nothing.
        sess.plugins[0].path = "/p/Other.vst3".into();
        assert!(st.drag(0, &sess.plugins).is_empty());
        sess.plugins[0].path = "/p/ZamComp.vst3".into();
        st.click(0, egui::Modifiers::SHIFT);
        assert_eq!(st.selected, ["/p/ZamComp.vst3|AB"]);
        st.cached_rows = rows(false, &sess, &[], "limiter");
        assert_eq!(
            st.drag(0, &sess.plugins),
            [PluginDesc::builtin(BUILTIN_LIMITER, "Limiter")]
        );
        assert_eq!(st.selected, ["builtin:limiter|"]);
    }

    /// Escape and the close button only clear `app.browser`; the next frame drops the selection.
    #[test]
    fn selection_cleared_while_closed() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        app.browser = Some(BrowserTarget { strip: 0, chain: None });
        app.browser_ui.selected = vec!["builtin:utility|".into()];
        app.browser_ui.anchor = 3;
        let run = |app: &mut App| {
            ctx.run_ui(input(vec![], 0.0), |ui| show(app, ui))
                .textures_delta
                .clear()
        };
        run(&mut app);
        assert_eq!(app.browser_ui.selected.len(), 1);
        app.browser = None;
        run(&mut app);
        assert!(app.browser_ui.selected.is_empty());
        assert_eq!(app.browser_ui.anchor, 3, "the anchor is never reset");
    }

    #[test]
    fn descriptions() {
        let c = cat();
        assert_eq!(desc(Item::Rack, &c), Some(PluginDesc::rack()));
        let capture = crate::model::BUILTINS
            .iter()
            .position(|b| b.0 == BUILTIN_IRCAPTURE)
            .unwrap();
        assert_eq!(
            desc(Item::Builtin(capture), &c),
            Some(PluginDesc::builtin(BUILTIN_IRCAPTURE, "IR Capture"))
        );
        let d = desc(Item::Plugin(0), &c).unwrap();
        assert_eq!(
            d,
            PluginDesc {
                uid: 0,
                path: "/p/ZamComp.vst3".into(),
                cid: "AB".into(),
                name: "ZamComp".into(),
                enabled: true,
                state: String::new(),
                chains: None,
                sidechain: None,
                folded: false,
            }
        );
        assert_eq!(desc(Item::Plugin(9), &c), None);
        assert_eq!(title(BrowserTarget { strip: 0, chain: None }), "Add Audio Effect");
        assert_eq!(
            title(BrowserTarget {
                strip: 0,
                chain: Some((1, 0))
            }),
            "Add Audio Effect to Chain"
        );
    }

    fn input(events: Vec<egui::Event>, t: f64) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, 760.0))),
            time: Some(t),
            events,
            ..Default::default()
        }
    }

    fn press(pos: egui::Pos2, down: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: down,
            modifiers: Default::default(),
        }
    }

    /// Runs the window headless, then clicks the "Limiter" row and checks the queued insert.
    #[test]
    fn headless_click_inserts() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session {
            plugins: cat(),
            ..Default::default()
        });
        let target = BrowserTarget { strip: 1, chain: None };
        app.browser = Some(target);
        let mut t = 0.0;
        let mut rects: Vec<(String, egui::Rect)> = Vec::new();
        let mut step = |app: &mut App, ev: Vec<egui::Event>| {
            t += 0.05;
            let mut out = ctx.run_ui(input(ev, t), |ui| show(app, ui));
            out.textures_delta.clear();
            out
        };
        for _ in 0..3 {
            let out = step(&mut app, vec![]);
            rects = row_rects(&out);
        }
        assert!(app.browser_ui.was_open);
        assert!(ctx.memory(|m| m.focused().is_some()), "the search field has the focus");
        let (_, r) = rects
            .iter()
            .find(|(s, _)| s.starts_with("Limiter"))
            .expect("Limiter row drawn");
        let at = r.center();
        step(&mut app, vec![egui::Event::PointerMoved(at)]);
        step(&mut app, vec![press(at, true)]);
        step(
            &mut app,
            vec![egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::CTRL,
            }],
        );
        assert!(app.cmds.is_empty());
        assert_eq!(app.browser_ui.selected, ["builtin:limiter|"]);
        let anchor = app.browser_ui.anchor;
        assert_ne!(anchor, 0);
        step(&mut app, vec![press(at, true)]);
        step(&mut app, vec![press(at, false)]);
        assert_eq!(
            app.cmds,
            vec![Cmd::InsertDev(target, PluginDesc::builtin(BUILTIN_LIMITER, "Limiter"))]
        );
        super::super::ops::run(&mut app);
        assert!(app.browser.is_none() && app.browser_ui.selected.is_empty());
        assert_eq!(app.browser_ui.anchor, anchor);
        assert_eq!(app.chans[1].s.plugins.len(), 1);
        step(&mut app, vec![]);
        assert!(!app.browser_ui.was_open && app.cmds.is_empty());
    }

    /// Exercise the egui payload from a real drag through the same drawing order as a frame.
    fn drag_pair(app: &mut App, end: egui::Pos2) {
        let ctx = egui::Context::default();
        app.browser = Some(BrowserTarget { strip: 0, chain: None });
        app.browser_ui.selected = vec!["builtin:utility|".into(), "builtin:limiter|".into()];
        let mut time = 0.0;
        let mut frame = |events| {
            time += 0.05;
            let mut out = ctx.run_ui(input(events, time), |ui| {
                app.map_ctrls.clear();
                super::super::devices::show(app, ui);
                super::super::mixer::show(app, ui);
                super::super::ops::run(app);
                show(app, ui);
                super::super::ops::run(app);
            });
            out.textures_delta.clear();
            out
        };
        frame(vec![]);
        frame(vec![]);
        let start = row_rects(&frame(vec![]))
            .into_iter()
            .find(|(text, _)| text == "Utility   (built-in)")
            .unwrap()
            .1
            .center();
        frame(vec![egui::Event::PointerMoved(start)]);
        frame(vec![press(start, true)]);
        frame(vec![egui::Event::PointerMoved(end)]);
        assert!(egui::DragAndDrop::has_payload_of_type::<PluginDrag>(&ctx));
        frame(vec![press(end, false)]);
        assert!(
            app.browser.is_none() && app.browser_ui.selected.is_empty(),
            "drop at {end:?}"
        );
    }

    fn existing() -> Vec<PluginDesc> {
        ["A", "B"].map(|name| PluginDesc::builtin(BUILTIN_LIMITER, name)).into()
    }

    fn names(descs: &[PluginDesc]) -> Vec<&str> {
        descs.iter().map(|d| d.name.as_str()).collect()
    }

    #[test]
    fn headless_multi_drop_at_panel_gap_keeps_device_references() {
        let mut app = App::blank(Session::default());
        let ch = &mut app.chans[0];
        ch.s.plugins = existing();
        ch.live = crate::device::load_chain(&ch.s.plugins, 48000.0, 128, &mut Vec::new());
        let sid = ch.s.id;
        let editor = match &ch.live[1] {
            crate::device::Live::Dev(d) => d.clone(),
            _ => panic!("B not loaded"),
        };
        use crate::model::{Map, Target::DevOn};
        let map = |i| Map {
            msg: [0xB0, i as u8],
            target: DevOn(sid, i),
            min: 0.0,
            max: 1.0,
        };
        app.sess.maps = vec![map(0), map(1)];
        app.armed = Some(DevOn(sid, 1));
        app.devsel = Some(DevLoc {
            strip: 0,
            dev: 1,
            chain: None,
        });
        drag_pair(&mut app, egui::pos2(195.0, 690.0));
        assert_eq!(names(&app.chans[0].s.plugins), ["A", "Limiter", "Utility", "B"]);
        // Maps, the armed control and the selection still name A and B.
        let targets: Vec<_> = app.sess.maps.iter().map(|m| m.target).collect();
        assert_eq!(targets, [DevOn(sid, 0), DevOn(sid, 3)]);
        assert_eq!(app.armed, Some(DevOn(sid, 3)));
        // An open editor is keyed by its instance, which is the same one at its new index.
        assert!(matches!(&app.chans[0].live[3], crate::device::Live::Dev(d) if std::sync::Arc::ptr_eq(d, &editor)));
        assert_eq!(app.devsel.unwrap().dev, 3);
        assert!(app.need_rebuild && app.dirty);
        let live = app.chans[0]
            .live
            .iter()
            .filter_map(|l| match l {
                crate::device::Live::Dev(d) => Some(d.name.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(live, names(&app.chans[0].s.plugins));
    }

    #[test]
    fn headless_multi_drop_at_gap_inside_rack_and_on_empty_chain() {
        let mut app = App::blank(Session::default());
        let mut rack = PluginDesc::rack();
        let chains = rack.chains.as_mut().unwrap();
        chains[0].plugins = existing();
        chains.push(crate::model::ChainDesc::new("Chain 2"));
        let ch = &mut app.chans[0];
        ch.s.plugins = vec![rack];
        ch.live = crate::device::load_chain(&ch.s.plugins, 48000.0, 128, &mut Vec::new());
        // B is selected inside the chain the drop lands in.
        let b = DevLoc {
            strip: 0,
            dev: 0,
            chain: Some((0, 1)),
        };
        app.devsel = Some(b);
        drag_pair(&mut app, egui::pos2(437.0, 690.0));
        assert_eq!(
            app.devsel,
            Some(DevLoc {
                chain: Some((0, 3)),
                ..b
            })
        );
        drag_pair(&mut app, egui::pos2(110.0, 696.0));
        assert_eq!(app.devsel.and_then(|d| d.chain), Some((0, 3)));
        let ch = &app.chans[0];
        assert_eq!(ch.s.plugins.len(), 1);
        let chains = ch.s.plugins[0].chains.as_ref().unwrap();
        assert_eq!(names(&chains[0].plugins), ["A", "Limiter", "Utility", "B"]);
        assert_eq!(names(&chains[1].plugins), ["Limiter", "Utility"]);
        let crate::device::Live::Rack(live) = &ch.live[0] else {
            panic!("missing rack")
        };
        for (c, l) in chains.iter().zip(live) {
            assert_eq!(
                names(&c.plugins),
                l.iter().flatten().map(|d| d.name.as_str()).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn headless_multi_drop_on_strip_header_appends_to_that_strip() {
        let mut app = App::blank(Session::default());
        app.chans[1].s.plugins = existing();
        drag_pair(&mut app, egui::pos2(110.0, 9.0));
        assert_eq!(names(&app.chans[1].s.plugins), ["A", "B", "Limiter", "Utility"]);
        assert!(app.chans[0].s.plugins.is_empty());
    }

    /// Whole frames: a click on the drop zone opens the browser with the search field focused,
    /// so typed text filters at once (24a: focused field; the opening click must not take it).
    #[test]
    fn opened_by_click_keeps_search_focus() {
        let ctx = egui::Context::default();
        let mut app = App::blank(Session {
            plugins: cat(),
            ..Default::default()
        });
        let mut t = 0.0;
        let mut step = |app: &mut App, ev: Vec<egui::Event>| {
            t += 0.05;
            ctx.run_ui(input(ev, t), |ui| super::super::frame::frame(app, ui))
                .textures_delta
                .clear();
        };
        for _ in 0..3 {
            step(&mut app, vec![]);
        }
        let at = egui::pos2(560.0, 690.0);
        step(&mut app, vec![egui::Event::PointerMoved(at)]);
        step(&mut app, vec![press(at, true)]);
        step(&mut app, vec![press(at, false)]);
        for _ in 0..3 {
            step(&mut app, vec![]);
        }
        assert!(app.browser.is_some(), "browser opened");
        step(&mut app, vec![egui::Event::Text("zam".into())]);
        step(&mut app, vec![]);
        assert_eq!(app.browser_ui.search, "zam");
    }

    /// Screen rects of the texts painted this frame, from the output shapes.
    fn row_rects(out: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
        let mut v = Vec::new();
        for cs in &out.shapes {
            collect(&cs.shape, &mut v);
        }
        v
    }

    fn collect(s: &egui::Shape, v: &mut Vec<(String, egui::Rect)>) {
        match s {
            egui::Shape::Text(t) => v.push((t.galley.text().to_string(), t.visual_bounding_rect())),
            egui::Shape::Vec(list) => list.iter().for_each(|s| collect(s, v)),
            _ => {}
        }
    }

    #[test]
    fn selected_rows_read_at_4_5_to_1_in_every_built_in_theme() {
        use crate::ui::style::{PRESETS, contrast, visuals};
        for (name, t) in PRESETS {
            // The fill egui draws under a selected row in this theme.
            let fill = visuals(&t).selection.bg_fill;
            for orange in [true, false] {
                let text = row_color(&t, orange, Some(fill));
                let ratio = contrast(text, fill);
                assert!(
                    ratio >= 4.5,
                    "{name}, orange {orange}: {text:?} on {fill:?} is {ratio:.2}:1"
                );
            }
            // Unselected rows keep their colours.
            assert_eq!(row_color(&t, true, None), col(t.orange));
        }
    }
}
