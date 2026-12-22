//! Plugin browser window. Spec: `ui-devices` section 2.8.
use super::style::{col, theme};
use super::{App, BrowserTarget, Cmd};
use crate::builtin;
use crate::model::{Entry, PluginDesc, RACK_NAME};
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
    /// Cached filtered rows and the inputs they were built from.
    cached_query: String,
    cached_chain: bool,
    cached_sig: (usize, usize, usize, usize),
    cached_racks: Vec<(String, PathBuf)>,
    cached_rows: Vec<Row>,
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
}

/// The rows the browser shows, in order: racks (not for a chain target, so racks do not
/// nest), the built-ins, then the catalogue in its stored order. A row is kept when its name
/// contains the query, ignoring case; an empty query keeps every row.
fn rows(chain_target: bool, plugins: &[Entry], racks: &[(String, PathBuf)], query: &str) -> Vec<Row> {
    let q = query.to_lowercase();
    let keep = |name: &str| q.is_empty() || name.to_lowercase().contains(&q);
    let mut v = Vec::new();
    if !chain_target {
        if keep(RACK_NAME) {
            v.push(Row {
                text: format!("{RACK_NAME}   (parallel chains)"),
                orange: true,
                item: Item::Rack,
            });
        }
        for (i, (stem, _)) in racks.iter().enumerate() {
            if keep(stem) {
                v.push(Row {
                    text: format!("{stem}   (saved rack)"),
                    orange: true,
                    item: Item::SavedRack(i),
                });
            }
        }
    }
    for (i, (_, name)) in builtin::LIST.iter().enumerate() {
        if keep(name) {
            v.push(Row {
                text: format!("{name}   (built-in)"),
                orange: true,
                item: Item::Builtin(i),
            });
        }
    }
    for (i, e) in plugins.iter().enumerate() {
        if keep(&e.name) {
            let fmt = if e.vst3 {
                "VST3"
            } else if crate::device::is_clap_path(&e.path) {
                "CLAP"
            } else {
                "VST2"
            };
            v.push(Row {
                text: format!("{}   {fmt}", e.name),
                orange: false,
                item: Item::Plugin(i),
            });
        }
    }
    v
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
            app.browser = None;
            app.browser_ui.was_open = false;
        }
    } else if let Some(d) = desc(item, &app.sess.plugins) {
        app.queue(Cmd::InsertDev(target, d));
    }
}

/// Shows the browser while open. A click queues an insert or a rack load.
pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let Some(target) = app.browser else {
        app.browser_ui.was_open = false;
        return;
    };
    let just_opened = !app.browser_ui.was_open;
    app.browser_ui.was_open = true;
    let t = theme();
    let ctx = ui.ctx().clone();
    let mut open = true;
    let mut chosen = None;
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
            {
                st.cached_rows = rows(chain_target, plugins, &racks, &st.search);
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
                    for row in &st.cached_rows[range] {
                        let color = col(if row.orange { t.orange } else { t.text });
                        let mut r = ui.selectable_label(false, egui::RichText::new(&row.text).color(color));
                        if let Item::Plugin(i) = row.item
                            && let Some(e) = plugins.get(i)
                        {
                            r = r.on_hover_text(&e.path);
                        }
                        if r.clicked() {
                            chosen = Some(row.item);
                        }
                    }
                },
            );
        });
    if rescan {
        app.start_scan();
    }
    if let Some(item) = chosen {
        choose(app, target, item);
    }
    if !open {
        app.browser = None;
        app.browser_ui.was_open = false;
    }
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
        let c = cat();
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
    fn choosing_filtered_rack_loads_its_path_and_closes() {
        let mut app = App::blank(Session::default());
        let target = BrowserTarget { strip: 2, chain: None };
        app.browser = Some(target);
        app.browser_ui.cached_racks = vec![
            ("A".into(), "A.bubbletonrack".into()),
            ("B".into(), "B.bubbletonrack".into()),
        ];
        let filtered = rows(false, &[], &app.browser_ui.cached_racks, "b");
        choose(&mut app, target, filtered[0].item);
        assert_eq!(app.cmds, [Cmd::LoadRack(2, "B.bubbletonrack".into())]);
        assert_eq!(app.browser, None);
    }

    #[test]
    fn filter() {
        let c = cat();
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
        step(&mut app, vec![press(at, false)]);
        assert_eq!(
            app.cmds,
            vec![Cmd::InsertDev(target, PluginDesc::builtin(BUILTIN_LIMITER, "Limiter"))]
        );
        // Closing: no browser target means no window and nothing queued.
        app.browser = None;
        app.cmds.clear();
        step(&mut app, vec![]);
        assert!(!app.browser_ui.was_open && app.cmds.is_empty());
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
}
