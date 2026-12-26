//! Central panel: lays the strips out (tracks scrolling, returns and master pinned right),
//! background double-click and context menu. Spec: `ui-main` section 2.10 and `ui-strip`.
use super::ops::{self, STRIP_PITCH};
use super::strip::{self, MASTER_W, STRIP_W};
use super::style::{col, mono, theme};
use super::{Action, App, Cmd, bubble};
use crate::model::Kind;
use eframe::egui;
use egui::{Align2, Rect, Sense, pos2, vec2};

/// State owned by this module. Written every frame; read by the drop computation of
/// strip-ops 2.12 (`ops::mixer_slot`).
#[derive(Default)]
pub struct State {
    /// Screen x of the first track slot, scroll offset included.
    pub tracks_x0: f32,
    /// Screen x of the first Return.
    pub returns_x0: f32,
    /// Track and group indices drawn in the track area, left to right.
    pub visible: Vec<usize>,
}

impl State {
    /// The empty span between the last track and the first Return, as last drawn.
    pub fn free_x(&self) -> egui::Rangef {
        let tracks = self.tracks_x0 + self.visible.len() as f32 * STRIP_PITCH;
        egui::Rangef::new(tracks, self.returns_x0)
    }
}

/// Where the parts of the mixer go in `area`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// The scrolling track area.
    pub tracks: Rect,
    /// Left x of the first Return.
    pub returns_x0: f32,
    /// Left x of the Master.
    pub master_x0: f32,
}

/// Returns and Master are pinned to the right edge; Returns start at
/// `right_area_left + 6` (ui-strip 2.1), so the track area ends 6 pt before them.
pub fn layout(area: Rect, n_ret: usize, has_master: bool) -> Layout {
    let master_w = if has_master { MASTER_W } else { 0.0 };
    let master_x0 = area.max.x - master_w;
    let returns_x0 = master_x0 - STRIP_PITCH * n_ret as f32;
    let right = (returns_x0 - 6.0).max(area.min.x);
    Layout {
        tracks: Rect::from_min_max(area.min, pos2(right, area.max.y)),
        returns_x0,
        master_x0,
    }
}

/// x of the "Double-click to insert an Audio Track" hint: centred in the free part of the
/// scroll content (ui-main 2.10).
pub fn hint_x(left: f32, n_visible: usize, content_right: f32) -> f32 {
    (left + n_visible as f32 * STRIP_PITCH + content_right) / 2.0
}

/// Width of the scroll content: room for every visible strip plus 200, at least the viewport.
pub fn content_width(n_visible: usize, avail: f32) -> f32 {
    (n_visible as f32 * STRIP_PITCH + 200.0).max(avail)
}

/// Draws the mixer into the space left in `ui`. `Channel::disp` (meter decay) is updated by `frame`.
pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let t = theme();
    let area = ui.available_rect_before_wrap();
    ui.painter().rect_filled(area, 0.0, col(t.win_bg));
    let n_ret = app.n_returns();
    // A toggle can change the session while we draw. Keep this frame aligned.
    let band = strip::SendBand::new(n_ret, app.sess.expanded);
    let k = app.n_tracks();
    let has_master = app.chans.last().is_some_and(|c| c.s.kind == Kind::Master);
    let lay = layout(area, n_ret, has_master);
    let visible = ops::visible_tracks(app);
    app.mixer_ui.returns_x0 = lay.returns_x0;
    app.mixer_ui.visible = visible.clone();

    bubble::begin(app, ui);
    let mut queued: Vec<Cmd> = Vec::new();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(lay.tracks));
    egui::ScrollArea::horizontal()
        .id_salt("mixer_tracks")
        .auto_shrink([false, false])
        .min_scrolled_width(64.0)
        .min_scrolled_height(64.0)
        .show_viewport(&mut child, |ui, viewport| {
            let h = ui.available_height();
            let w = content_width(visible.len(), ui.available_width());
            let (content, bg) = ui.allocate_exact_size(vec2(w, h), Sense::click_and_drag());
            let left = content.min.x;
            app.mixer_ui.tracks_x0 = left;
            ui.painter().text(
                pos2(hint_x(left, visible.len(), content.max.x), content.min.y + 30.0),
                Align2::CENTER_CENTER,
                "Double-click to insert an Audio Track",
                mono(11.0),
                col(t.dim),
            );
            if bg.double_clicked_by(egui::PointerButton::Primary) {
                queued.push(Cmd::Action(Action::InsertAudio, 0));
            }
            egui::Popup::context_menu(&bg).show(|ui| {
                if ui.button("Insert Audio Track").clicked() {
                    queued.push(Cmd::Action(Action::InsertAudio, 0));
                }
                if ui.button("Insert MIDI Track").clicked() {
                    queued.push(Cmd::Action(Action::InsertMidi, 0));
                }
                if ui.button("Insert Return Track").clicked() {
                    queued.push(Cmd::Action(Action::InsertReturn, 0));
                }
            });
            for (slot, &i) in visible.iter().enumerate() {
                let slot_x = slot as f32 * STRIP_PITCH;
                let renaming = matches!(app.rename, Some((r, _)) if r == i);
                if !renaming && (slot_x + STRIP_W < viewport.min.x || slot_x > viewport.max.x) {
                    continue;
                }
                let x = left + slot_x;
                let r = Rect::from_min_max(pos2(x, content.min.y), pos2(x + STRIP_W, content.max.y));
                strip::show_in_band(app, ui, i, r, band);
            }
        });
    for r in 0..n_ret {
        let x = lay.returns_x0 + r as f32 * STRIP_PITCH;
        let rect = Rect::from_min_max(pos2(x, area.min.y), pos2(x + STRIP_W, area.max.y));
        strip::show_in_band(app, ui, k + r, rect, band);
    }
    if has_master {
        let rect = Rect::from_min_max(pos2(lay.master_x0, area.min.y), area.max);
        strip::show_in_band(app, ui, app.chans.len() - 1, rect, band);
    }
    bubble::paint(app, ui, area);
    for c in queued {
        app.queue(c);
    }
    ui.advance_cursor_after_rect(area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Session, Strip};

    #[test]
    fn layout_default_window() {
        let area = Rect::from_min_max(pos2(0.0, 28.0), pos2(1100.0, 620.0));
        let l = layout(area, 4, true);
        assert_eq!(l.master_x0, 1008.0);
        assert_eq!(l.returns_x0, 708.0);
        assert_eq!(l.tracks.max.x, 702.0);
        // Screen 11: five tracks, hint centred at 538.5.
        assert_eq!(content_width(5, 702.0), 702.0);
        assert_eq!(hint_x(0.0, 5, 702.0), 538.5);
        // Screen 22c: seven tracks overflow (725 > 627), hint at 625.
        let l5 = layout(area, 5, true);
        assert_eq!(l5.returns_x0, 633.0);
        assert_eq!(content_width(7, l5.tracks.width()), 725.0);
        assert_eq!(hint_x(0.0, 7, 725.0), 625.0);
        // A window too narrow for the returns: the track area collapses to nothing.
        let narrow = Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 500.0));
        assert_eq!(layout(narrow, 4, true).tracks.width(), 0.0);
    }

    fn grouped_app(folded: bool) -> App {
        let mut sess = Session::default();
        let mut g = Strip::new(Kind::Group, "Group", 9, 2);
        g.folded = folded;
        sess.strips.insert(0, g);
        for (k, s) in sess.strips.iter_mut().enumerate() {
            s.id = k as u32 + 1;
        }
        sess.strips[1].parent = 1;
        App::blank(sess)
    }

    #[test]
    fn folded_group_hides_members() {
        let app = grouped_app(true);
        assert_eq!(ops::visible_tracks(&app), vec![0, 2]);
        let app = grouped_app(false);
        assert_eq!(ops::visible_tracks(&app), vec![0, 1, 2]);
    }

    fn run_frames(app: &mut App, n: usize) -> usize {
        let ctx = egui::Context::default();
        let mut shapes = 0;
        for _ in 0..n {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1100.0, 760.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let rect = Rect::from_min_max(pos2(0.0, 28.0), pos2(1100.0, 620.0));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                show(app, &mut child);
                strip::map_overlay(app, &mut child);
            });
            shapes = out.shapes.len();
            out.textures_delta.clear();
            app.map_ctrls.clear();
        }
        shapes
    }

    #[test]
    fn toggle_switches_all_strips_and_preserves_mapping_targets() {
        use crate::model::Target;
        let ctx = egui::Context::default();
        let mut app = App::blank(Session::default());
        let frame = |app: &mut App, events| {
            app.map_ctrls.clear();
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 620.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                show(app, ui);
                strip::map_overlay(app, ui);
            });
            out.textures_delta.clear();
        };
        let pos = pos2(64.5, 559.0);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut app, vec![egui::Event::PointerMoved(pos)]);
        frame(&mut app, vec![button(true)]);
        frame(&mut app, vec![button(false)]);
        assert!(app.sess.expanded && app.dirty);
        assert!(!app.need_sync);
        app.map_mode = true;
        frame(&mut app, vec![]);
        let mapped = |target| app.map_ctrls.iter().find(|(_, t)| *t == target).unwrap().0;
        for chan in &app.chans {
            let id = chan.s.id;
            assert_eq!(mapped(Target::Pan(id)).size(), vec2(22.0, 22.0));
            assert_eq!(mapped(Target::Vol(id)).top(), 207.0);
            for i in 0..chan.s.sends.len() {
                assert_eq!(mapped(Target::Send(id, i as u16)).size(), vec2(24.0, 24.0));
            }
        }
    }

    /// Every new clip rectangle costs the interface a draw call and two buffer uploads per frame.
    #[test]
    fn a_strip_shares_one_draw_call() {
        let draw_calls = |tracks: usize| {
            let mut sess = Session::default();
            for i in 2..tracks {
                sess.strips.insert(i, Strip::new(Kind::Track, "Microphone", i, 2));
            }
            for (k, s) in sess.strips.iter_mut().enumerate() {
                s.id = k as u32 + 1;
            }
            let mut app = App::blank(sess);
            let ctx = egui::Context::default();
            super::super::style::apply(&ctx);
            let size = vec2(300.0 + tracks as f32 * STRIP_PITCH, 760.0);
            let mut calls = 0;
            for _ in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), size)),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| show(&mut app, ui));
                out.textures_delta.clear();
                calls = ctx.tessellate(out.shapes, 1.0).len();
            }
            calls
        };
        let (few, many) = (draw_calls(4), draw_calls(24));
        println!("{few} draw calls with 4 tracks, {many} with 24");
        // A strip is one, and its bubble with the value over it takes a few more.
        assert!((many - few).div_ceil(20) <= 4, "{few} with 4 tracks, {many} with 24");
    }

    #[test]
    fn headless_frames_draw() {
        let mut app = App::blank(Session::default());
        let shapes = run_frames(&mut app, 3);
        assert!(shapes > 100, "only {shapes} shapes");
        assert_eq!(app.mixer_ui.returns_x0, 1100.0 - 92.0 - 150.0);
        assert_eq!(app.mixer_ui.visible, vec![0, 1]);
        assert_eq!(app.mixer_ui.tracks_x0, 0.0);
        // Map Mode with a mapping and an armed control.
        app.map_mode = true;
        app.armed = Some(crate::model::Target::Vol(1));
        app.sess.maps.push(crate::model::Map {
            msg: [0xB0, 7],
            target: crate::model::Target::Vol(1),
            min: 0.0,
            max: 1.0,
        });
        let mut g = grouped_app(true);
        run_frames(&mut g, 2);
        assert!(run_frames(&mut app, 2) > shapes);
        // Nothing changed the mixer.
        assert!(!app.dirty);
    }
}
