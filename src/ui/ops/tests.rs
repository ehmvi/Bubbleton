use super::*;
use crate::model::{BUILTIN_LIMITER, BUILTIN_UTILITY, DB_OFF, Input, Map, Session, Target};
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn st(kind: Kind, name: &str, id: u32, parent: u32) -> Strip {
    let mut s = Strip::new(kind, name, id as usize, 0);
    s.id = id;
    s.parent = parent;
    s
}

fn mk(strips: Vec<Strip>) -> App {
    App::blank(Session {
        strips,
        ..Session::default()
    })
}

/// Tracks A, B, C, two returns, master. Ids 1..=6.
fn abc() -> App {
    mk(vec![
        st(Kind::Track, "A", 1, 0),
        st(Kind::Track, "B", 2, 0),
        st(Kind::Track, "C", 3, 0),
        st(Kind::Return, "R1", 4, 0),
        st(Kind::Return, "R2", 5, 0),
        st(Kind::Master, "M", 6, 0),
    ])
}

/// G(1) { N(2) { x(3) }, y(4) }, T(5), R(6), M(7).
fn nested() -> App {
    mk(vec![
        st(Kind::Group, "G", 1, 0),
        st(Kind::Group, "N", 2, 1),
        st(Kind::Track, "x", 3, 2),
        st(Kind::Track, "y", 4, 1),
        st(Kind::Track, "T", 5, 0),
        st(Kind::Return, "R", 6, 0),
        st(Kind::Master, "M", 7, 0),
    ])
}

fn names(app: &App) -> Vec<&str> {
    app.chans.iter().map(|c| c.s.name.as_str()).collect()
}

fn ids(app: &App) -> Vec<u32> {
    app.chans.iter().map(|c| c.s.id).collect()
}

fn parents(app: &App) -> Vec<u32> {
    app.chans.iter().map(|c| c.s.parent).collect()
}

fn act(app: &mut App, a: Action) {
    exec(app, Cmd::Action(a, 0));
}

fn clean(app: &mut App) {
    app.need_rebuild = false;
    app.need_sync = false;
    app.dirty = false;
}

// ---- insert ----------------------------------------------------------------------------------

#[test]
fn insert_audio_default_session() {
    let mut app = App::blank(Session::default());
    act(&mut app, Action::InsertAudio);
    assert_eq!(
        names(&app),
        ["1 Audio", "3 Audio", "2 Audio", "Return", "Return", "Main"]
    );
    let s = &app.chans[1].s;
    assert_eq!(s.id, 6);
    assert_eq!(s.color, (2 * 5 + 2 * 3) % 14);
    assert_eq!(s.sends, vec![DB_OFF, DB_OFF]);
    assert_eq!(s.input, Input::Stereo(0));
    assert_eq!(s.parent, 0);
    assert_eq!(s.midi, None);
    assert_eq!((app.sel.clone(), app.cur, app.devsel), (vec![1], 1, None));
    assert!(app.need_rebuild && app.dirty);
    assert_eq!(app.chans.len(), 6);
}

#[test]
fn insert_midi_track() {
    let mut app = App::blank(Session::default());
    act(&mut app, Action::InsertMidi);
    let s = &app.chans[1].s;
    assert_eq!(s.name, "3 MIDI");
    assert_eq!(s.midi, Some(0));
    assert_eq!(s.input, Input::None);
    assert_eq!(s.kind, Kind::Track);
}

#[test]
fn insert_counts_tracks_not_groups_and_colour_uses_all() {
    let mut app = nested();
    app.cur = 4;
    act(&mut app, Action::InsertAudio);
    // 3 tracks (x, y, T) -> "4 Audio"; k = 5, 1 return -> colour (5 + 15) % 14 = 6.
    assert_eq!(app.chans[5].s.name, "4 Audio");
    assert_eq!(app.chans[5].s.color, 6);
    assert_eq!(app.chans[5].s.id, 8);
}

#[test]
fn insert_with_return_current_goes_to_end_of_tracks() {
    let mut app = abc();
    app.cur = 4;
    act(&mut app, Action::InsertAudio);
    assert_eq!(names(&app), ["A", "B", "C", "4 Audio", "R1", "R2", "M"]);
    assert_eq!(app.cur, 3);
    assert_eq!(app.chans[3].s.parent, 0);
}

#[test]
fn insert_inside_group_after_block() {
    let mut app = nested();
    app.cur = 1; // N: after its block (N, x), in G.
    act(&mut app, Action::InsertAudio);
    assert_eq!(names(&app)[..5], ["G", "N", "x", "4 Audio", "y"]);
    assert_eq!(app.chans[3].s.parent, 1);
    let mut app = nested();
    app.cur = 2; // x: right after x, inside N.
    act(&mut app, Action::InsertAudio);
    assert_eq!(app.chans[3].s.parent, 2);
    let mut app = nested();
    app.cur = 0; // G: after the whole group, top level.
    act(&mut app, Action::InsertAudio);
    assert_eq!(names(&app)[..6], ["G", "N", "x", "y", "4 Audio", "T"]);
    assert_eq!(app.chans[4].s.parent, 0);
}

#[test]
fn insert_return_appends_send_to_tracks_and_groups() {
    let mut app = nested();
    app.chans[4].s.sends = vec![-3.0];
    act(&mut app, Action::InsertReturn);
    assert_eq!(names(&app)[5..], ["R", "Return", "M"]);
    let r = &app.chans[6].s;
    assert_eq!(r.kind, Kind::Return);
    assert!(r.sends.is_empty());
    assert_eq!(r.id, 8);
    assert_eq!(r.color, (5 + 5 * 3) % 14);
    assert_eq!(app.chans[4].s.sends, vec![-3.0, DB_OFF]);
    assert_eq!(app.chans[0].s.sends, vec![DB_OFF, DB_OFF]);
    assert!(app.chans[5].s.sends.is_empty() && app.chans[7].s.sends.is_empty());
    assert_eq!((app.sel.clone(), app.cur), (vec![6], 6));
}

#[test]
fn insert_clears_device_selection() {
    let mut app = abc();
    app.chans[0]
        .s
        .plugins
        .push(PluginDesc::builtin(BUILTIN_UTILITY, "Utility"));
    app.devsel = Some(DevLoc {
        strip: 0,
        dev: 0,
        chain: None,
    });
    act(&mut app, Action::InsertReturn);
    assert_eq!(app.devsel, None);
}

// ---- delete ----------------------------------------------------------------------------------

#[test]
fn delete_track_selection_afterwards() {
    let mut app = abc();
    app.sel = vec![1];
    app.cur = 1;
    act(&mut app, Action::Delete);
    assert_eq!(names(&app), ["A", "C", "R1", "R2", "M"]);
    assert_eq!((app.sel.clone(), app.cur), (vec![1], 1));
    assert!(app.need_rebuild);
}

#[test]
fn delete_cur_after_deleted_shifts() {
    let mut app = abc();
    app.cur = 2;
    delete_strip(&mut app, 0);
    assert_eq!(app.cur, 1);
    assert_eq!(app.chans[1].s.name, "C");
}

#[test]
fn delete_group_takes_members() {
    let mut app = nested();
    act(&mut app, Action::Delete); // sel [0] = G
    assert_eq!(names(&app), ["T", "R", "M"]);
    assert_eq!((app.sel.clone(), app.cur), (vec![0], 0));
}

#[test]
fn delete_nested_group_only_its_block() {
    let mut app = nested();
    app.sel = vec![1];
    app.cur = 1;
    act(&mut app, Action::Delete);
    assert_eq!(names(&app), ["G", "y", "T", "R", "M"]);
}

#[test]
fn delete_return_removes_send_slot() {
    let mut app = abc();
    app.chans[0].s.sends = vec![-1.0, -2.0];
    app.chans[1].s.sends = vec![-3.0]; // short list: padded, then its slot goes
    app.sel = vec![3];
    app.cur = 3;
    act(&mut app, Action::Delete);
    assert_eq!(names(&app), ["A", "B", "C", "R2", "M"]);
    assert_eq!(app.chans[0].s.sends, vec![-2.0]);
    assert_eq!(app.chans[1].s.sends, vec![DB_OFF]);
    assert_eq!(app.chans[2].s.sends, vec![DB_OFF]);
}

#[test]
fn delete_master_refused() {
    let mut app = abc();
    app.sel = vec![5];
    app.cur = 5;
    clean(&mut app);
    act(&mut app, Action::Delete);
    assert_eq!(app.chans.len(), 6);
    assert_eq!((app.sel.clone(), app.cur), (vec![5], 5));
    assert!(!app.need_rebuild);
}

#[test]
fn delete_multi_selection_highest_first() {
    let mut app = abc();
    app.sel = vec![2, 0, 5];
    app.cur = 2;
    act(&mut app, Action::Delete);
    assert_eq!(names(&app), ["B", "R1", "R2", "M"]);
    assert_eq!((app.sel.clone(), app.cur), (vec![1], 1));
}

#[test]
fn delete_last_track_allowed() {
    let mut app = mk(vec![
        st(Kind::Track, "A", 1, 0),
        st(Kind::Return, "R", 2, 0),
        st(Kind::Master, "M", 3, 0),
    ]);
    act(&mut app, Action::Delete);
    assert_eq!(names(&app), ["R", "M"]);
    assert_eq!(app.cur, 0);
}

#[test]
fn context_delete_only_that_strip() {
    let mut app = abc();
    app.sel = vec![0, 1];
    exec(&mut app, Cmd::DeleteStrip(2));
    assert_eq!(names(&app), ["A", "B", "R1", "R2", "M"]);
    assert_eq!(app.sel, vec![0]);
}

#[test]
fn map_mode_delete_removes_armed_maps_only() {
    let mut app = abc();
    let m = |t| Map {
        msg: [0xB0, 7],
        target: t,
        min: 0.0,
        max: 1.0,
    };
    app.sess.maps = vec![
        m(Target::Send(1, 0)),
        m(Target::Send(1, 1)),
        m(Target::Vol(1)),
        m(Target::Send(1, 0)),
        m(Target::Send(2, 0)),
    ];
    exec(&mut app, Cmd::Action(Action::MapMode, 0));
    app.armed = Some(Target::Send(1, 0));
    act(&mut app, Action::Delete);
    assert_eq!(app.chans.len(), 6);
    let left: Vec<Target> = app.sess.maps.iter().map(|m| m.target).collect();
    assert_eq!(left, vec![Target::Send(1, 1), Target::Vol(1), Target::Send(2, 0)]);
    assert!(app.dirty);
    // Map Mode on but nothing armed: strips are deleted.
    app.armed = None;
    act(&mut app, Action::Delete);
    assert_eq!(app.chans.len(), 5);
}

// ---- duplicate -------------------------------------------------------------------------------

#[test]
fn duplicate_track() {
    let mut app = abc();
    app.chans[0].s.sends = vec![-5.0, -6.0];
    act(&mut app, Action::Duplicate);
    assert_eq!(names(&app), ["A", "A", "B", "C", "R1", "R2", "M"]);
    assert_eq!(app.chans[1].s.id, 7);
    assert_eq!(app.chans[1].s.sends, vec![-5.0, -6.0]);
    assert_eq!((app.sel.clone(), app.cur), (vec![1], 1));
    assert!(app.need_rebuild);
}

#[test]
fn duplicate_nested_group_ids_and_parents() {
    let mut app = nested();
    act(&mut app, Action::Duplicate);
    assert_eq!(names(&app), ["G", "N", "x", "y", "G", "N", "x", "y", "T", "R", "M"]);
    assert_eq!(ids(&app), [1, 2, 3, 4, 8, 9, 10, 11, 5, 6, 7]);
    assert_eq!(parents(&app), [0, 1, 2, 1, 0, 8, 9, 8, 0, 0, 0]);
    assert_eq!((app.sel.clone(), app.cur), (vec![4], 4));
}

#[test]
fn duplicate_member_stays_in_its_group() {
    let mut app = nested();
    app.sel = vec![2];
    act(&mut app, Action::Duplicate);
    assert_eq!(names(&app)[..5], ["G", "N", "x", "x", "y"]);
    assert_eq!(app.chans[3].s.parent, 2);
    assert_eq!(app.chans[3].s.id, 8);
}

#[test]
fn duplicate_several_roots_ignores_selected_descendants() {
    let mut app = nested();
    app.sel = vec![4, 1, 0, 2, 5];
    act(&mut app, Action::Duplicate);
    // Roots G and T; T done first (id 8), then G (ids 9..12).
    assert_eq!(
        names(&app),
        ["G", "N", "x", "y", "G", "N", "x", "y", "T", "T", "R", "M"]
    );
    assert_eq!(app.chans[9].s.id, 8);
    assert_eq!(ids(&app)[4..8], [9, 10, 11, 12]);
    assert_eq!((app.sel.clone(), app.cur), (vec![4], 4));
}

#[test]
fn duplicate_only_returns_does_nothing() {
    let mut app = abc();
    app.sel = vec![3, 4, 5];
    clean(&mut app);
    act(&mut app, Action::Duplicate);
    assert_eq!(app.chans.len(), 6);
    assert!(!app.need_rebuild);
    assert_eq!(app.sel, vec![3, 4, 5]);
}

#[test]
fn duplicate_recreates_plugins_and_reports_failures() {
    let mut app = abc();
    let mut rack = PluginDesc::rack();
    rack.chains.as_mut().unwrap()[0]
        .plugins
        .push(PluginDesc::builtin("builtin:nope", "Inner"));
    app.chans[0].s.plugins = vec![
        PluginDesc::builtin(BUILTIN_UTILITY, "Utility"),
        PluginDesc::builtin("builtin:nope", "Bad"),
        rack,
    ];
    act(&mut app, Action::Duplicate);
    let c = &app.chans[1];
    assert_eq!(c.live.len(), 3);
    assert!(matches!(c.live[0], Live::Dev(_)));
    assert!(matches!(c.live[1], Live::Missing(_)));
    assert!(matches!(&c.live[2], Live::Rack(ch) if ch.len() == 1 && ch[0].len() == 1 && ch[0][0].is_none()));
    assert_eq!(app.status, "Could not load: Bad, Inner");
}

// ---- move ------------------------------------------------------------------------------------

#[test]
fn move_right_and_ends() {
    let mut app = abc();
    exec(&mut app, Cmd::Action(Action::Move, 1));
    assert_eq!(names(&app)[..3], ["B", "A", "C"]);
    assert_eq!((app.sel.clone(), app.cur), (vec![1], 1));
    app.rename = Some((0, "x".into()));
    exec(&mut app, Cmd::Action(Action::Move, 1));
    assert_eq!(names(&app)[..3], ["B", "C", "A"]);
    assert_eq!(app.rename, None);
    clean(&mut app);
    exec(&mut app, Cmd::Action(Action::Move, 1));
    assert_eq!(names(&app)[..3], ["B", "C", "A"]);
    assert!(!app.need_rebuild);
    app.cur = 0;
    app.sel = vec![0, 2];
    exec(&mut app, Cmd::Action(Action::Move, -1));
    assert_eq!(app.sel, vec![0, 2]);
}

#[test]
fn move_group_block_and_member_limits() {
    let mut app = nested();
    app.cur = 4;
    exec(&mut app, Cmd::Action(Action::Move, -1));
    assert_eq!(names(&app), ["T", "G", "N", "x", "y", "R", "M"]);
    assert_eq!(app.cur, 0);
    // y is the last child of G: moving right does nothing; left swaps it with N's block.
    let mut app = nested();
    app.cur = 3;
    exec(&mut app, Cmd::Action(Action::Move, 1));
    assert_eq!(names(&app)[..5], ["G", "N", "x", "y", "T"]);
    exec(&mut app, Cmd::Action(Action::Move, -1));
    assert_eq!(names(&app)[..5], ["G", "y", "N", "x", "T"]);
    assert_eq!(parents(&app)[..5], [0, 1, 1, 2, 0]);
    assert_eq!(app.cur, 1);
}

#[test]
fn move_master_does_nothing() {
    let mut app = abc();
    app.cur = 5;
    clean(&mut app);
    exec(&mut app, Cmd::Action(Action::Move, -1));
    assert_eq!(names(&app)[5], "M");
    assert!(!app.need_rebuild);
}

#[test]
fn move_return_reorders_sends() {
    let mut app = abc();
    app.chans[0].s.sends = vec![-1.0, -2.0];
    app.chans[1].s.sends = vec![-3.0]; // short list: padded, and its level follows R1
    app.cur = 3;
    exec(&mut app, Cmd::Action(Action::Move, 1));
    assert_eq!(names(&app)[3..], ["R2", "R1", "M"]);
    assert_eq!(app.chans[0].s.sends, vec![-2.0, -1.0]);
    assert_eq!(app.chans[1].s.sends, vec![DB_OFF, -3.0]);
    assert_eq!(app.cur, 4);
}

#[test]
fn move_keeps_channels_whole() {
    let mut app = abc();
    let meter = app.chans[0].meter.clone();
    exec(&mut app, Cmd::Action(Action::Move, 1));
    assert!(Arc::ptr_eq(&app.chans[1].meter, &meter));
}

#[test]
fn drag_drop_rules() {
    let mut app = abc();
    exec(&mut app, Cmd::DragDrop(0, 2.7));
    assert_eq!(names(&app)[..3], ["B", "C", "A"]);
    // Dropping a member onto a non-sibling sends it to the first or last place.
    let mut app = nested();
    drag_drop(&mut app, 3, 0);
    assert_eq!(names(&app)[..4], ["G", "y", "N", "x"]);
    let mut app = nested();
    drag_drop(&mut app, 1, 4);
    assert_eq!(names(&app)[..5], ["G", "y", "N", "x", "T"]);
    // Return dropped on the master slot goes last.
    let mut app = abc();
    drag_drop(&mut app, 3, 5);
    assert_eq!(names(&app)[3..], ["R2", "R1", "M"]);
}

#[test]
fn mixer_slot_skips_folded_members() {
    let mut app = nested();
    app.chans[1].s.folded = true; // hides x
    assert_eq!(visible_tracks(&app), vec![0, 1, 3, 4]);
    assert_eq!(mixer_slot(&app, 4, 10.0 + 2.0 * 75.0 + 3.0, 10.0, 500.0), 3);
    assert_eq!(mixer_slot(&app, 4, -100.0, 10.0, 500.0), 0);
    assert_eq!(mixer_slot(&app, 4, 9999.0, 10.0, 500.0), 4);
    assert_eq!(mixer_slot(&app, 5, 9999.0, 10.0, 500.0), 5);
    app.chans[0].s.folded = true;
    assert_eq!(visible_tracks(&app), vec![0, 4]);
}

// ---- group / ungroup -------------------------------------------------------------------------

#[test]
fn group_selected_strips() {
    let mut app = abc();
    app.chans[0].s.color = 9;
    app.sel = vec![2, 0, 4];
    act(&mut app, Action::Group);
    assert_eq!(names(&app), ["Group", "A", "C", "B", "R1", "R2", "M"]);
    let g = &app.chans[0].s;
    assert_eq!(
        (g.kind, g.id, g.color, g.parent, g.folded),
        (Kind::Group, 7, 9, 0, false)
    );
    assert_eq!(g.sends, vec![DB_OFF, DB_OFF]);
    assert_eq!(g.input, Input::None);
    assert_eq!(parents(&app), [0, 7, 7, 0, 0, 0, 0]);
    assert_eq!((app.sel.clone(), app.cur, app.devsel), (vec![0], 0, None));
}

#[test]
fn group_inside_group_nests() {
    let mut app = nested();
    app.sel = vec![3, 1];
    act(&mut app, Action::Group);
    assert_eq!(names(&app), ["G", "Group", "N", "x", "y", "T", "R", "M"]);
    assert_eq!(parents(&app), [0, 1, 8, 2, 8, 0, 0, 0]);
    assert_eq!(app.chans[1].s.color, app.chans[2].s.color);
    assert_eq!(app.cur, 1);
}

#[test]
fn group_with_selected_ancestor_and_nothing() {
    let mut app = nested();
    app.sel = vec![0, 2];
    act(&mut app, Action::Group);
    assert_eq!(names(&app)[..6], ["Group", "G", "N", "x", "y", "T"]);
    assert_eq!(parents(&app)[..5], [0, 8, 1, 2, 1]);
    let mut app = abc();
    app.sel = vec![3, 5];
    clean(&mut app);
    act(&mut app, Action::Group);
    assert_eq!(app.chans.len(), 6);
    assert!(!app.need_rebuild);
}

#[test]
fn ungroup_lifts_direct_children() {
    let mut app = nested();
    app.chans[0]
        .s
        .plugins
        .push(PluginDesc::builtin(BUILTIN_UTILITY, "Utility"));
    act(&mut app, Action::Ungroup); // cur 0
    assert_eq!(names(&app), ["N", "x", "y", "T", "R", "M"]);
    assert_eq!(parents(&app), [0, 2, 0, 0, 0, 0]);
    assert_eq!((app.sel.clone(), app.cur), (vec![0], 0));
    // A track: nothing.
    clean(&mut app);
    exec(&mut app, Cmd::UngroupStrip(3));
    assert_eq!(app.chans.len(), 6);
    assert!(!app.need_rebuild);
}

#[test]
fn ungroup_nested_keeps_grandparent() {
    let mut app = nested();
    exec(&mut app, Cmd::UngroupStrip(1));
    assert_eq!(names(&app), ["G", "x", "y", "T", "R", "M"]);
    assert_eq!(parents(&app), [0, 1, 1, 0, 0, 0]);
    assert_eq!(app.cur, 1);
}

// ---- selection and flags ---------------------------------------------------------------------

#[test]
fn select_rules() {
    let mut app = abc();
    app.chans[1]
        .s
        .plugins
        .push(PluginDesc::builtin(BUILTIN_UTILITY, "Utility"));
    app.devsel = Some(DevLoc {
        strip: 1,
        dev: 0,
        chain: None,
    });
    app.cur = 3;
    select(&mut app, 1, true, false);
    assert_eq!((app.sel.clone(), app.cur, app.devsel), (vec![1, 2, 3], 3, None));
    select(&mut app, 4, true, true); // Shift wins over Ctrl
    assert_eq!(app.sel, vec![3, 4]);
    select(&mut app, 0, false, true);
    assert_eq!((app.sel.clone(), app.cur), (vec![3, 4, 0], 0));
    select(&mut app, 3, false, true);
    assert_eq!((app.sel.clone(), app.cur), (vec![4, 0], 3));
    exec(&mut app, Cmd::Select(2));
    assert_eq!((app.sel.clone(), app.cur), (vec![2], 2));
    exec(&mut app, Cmd::Select(99));
    assert_eq!(app.sel, vec![2]);
}

#[test]
fn select_all_tracks_and_groups_only() {
    let mut app = nested();
    app.cur = 5;
    act(&mut app, Action::SelectAll);
    assert_eq!(app.sel, vec![0, 1, 2, 3, 4]);
    assert_eq!(app.cur, 5);
    let mut app = mk(vec![st(Kind::Return, "R", 1, 0), st(Kind::Master, "M", 2, 0)]);
    act(&mut app, Action::SelectAll);
    assert!(app.sel.is_empty());
}

#[test]
fn solo_and_active_decided_by_cur() {
    let mut app = abc();
    app.chans[2].s.solo = true;
    app.sel = vec![0, 1, 3, 5];
    app.cur = 2; // not selected (after a Shift click): still decides
    act(&mut app, Action::SoloSelected);
    let solo: Vec<bool> = app.chans.iter().map(|c| c.s.solo).collect();
    assert_eq!(solo, [false, false, true, false, false, false]);
    app.cur = 0;
    act(&mut app, Action::SoloSelected);
    let solo: Vec<bool> = app.chans.iter().map(|c| c.s.solo).collect();
    assert_eq!(solo, [true, true, true, true, false, false]);
    assert!(app.need_sync && !app.need_rebuild);
    act(&mut app, Action::ActiveSelected);
    let on: Vec<bool> = app.chans.iter().map(|c| c.s.active).collect();
    assert_eq!(on, [false, false, true, false, true, true]);
    assert_eq!((app.sel.clone(), app.cur), (vec![0, 1, 3, 5], 0));
}

#[test]
fn f_keys_toggle_track_area_only() {
    let mut app = abc();
    exec(&mut app, Cmd::Action(Action::ToggleActive, 1));
    assert!(!app.chans[1].s.active);
    assert!(app.need_sync);
    clean(&mut app);
    exec(&mut app, Cmd::Action(Action::ToggleActive, 3));
    exec(&mut app, Cmd::Action(Action::ToggleActive, -1));
    exec(&mut app, Cmd::Action(Action::ToggleActive, 7));
    assert!(app.chans.iter().skip(2).all(|c| c.s.active));
    assert!(!app.need_sync);
}

#[test]
fn fold_selected_groups_and_triangle() {
    let mut app = nested();
    app.sel = vec![0, 2, 1];
    act(&mut app, Action::Fold);
    assert!(app.chans[0].s.folded && app.chans[1].s.folded && !app.chans[2].s.folded);
    assert!(app.dirty && !app.need_rebuild);
    exec(&mut app, Cmd::ToggleFold(0));
    assert!(!app.chans[0].s.folded);
}

#[test]
fn rename_and_commit() {
    let mut app = abc();
    app.cur = 5;
    act(&mut app, Action::Rename);
    assert_eq!(app.rename, Some((5, "M".to_string())));
    app.rename = Some((5, "  Out  ".into()));
    exec(&mut app, Cmd::CommitRename(5));
    assert_eq!(app.chans[5].s.name, "Out");
    assert_eq!(app.rename, None);
    app.rename = Some((0, "   ".into()));
    exec(&mut app, Cmd::CommitRename(0));
    assert_eq!(app.chans[0].s.name, "A");
    assert_eq!(app.rename, None);
}

#[test]
fn colour_command() {
    let mut app = abc();
    exec(&mut app, Cmd::SetColour(1, 11));
    assert_eq!(app.chans[1].s.color, 11);
    exec(&mut app, Cmd::SetColour(50, 11));
}

#[test]
fn map_mode_escape_preferences() {
    let mut app = abc();
    app.armed = Some(Target::Vol(1));
    act(&mut app, Action::MapMode);
    assert!(app.map_mode && app.midi.map_mode.load(Ordering::Relaxed));
    assert_eq!(app.armed, None);
    app.armed = Some(Target::Vol(1));
    act(&mut app, Action::Preferences);
    assert!(app.show_prefs);
    exec(&mut app, Cmd::OpenBrowser(BrowserTarget { strip: 0, chain: None }));
    assert!(app.browser.is_some());
    app.chans[0]
        .s
        .plugins
        .push(PluginDesc::builtin(BUILTIN_UTILITY, "Utility"));
    app.devsel = Some(DevLoc {
        strip: 0,
        dev: 0,
        chain: None,
    });
    app.sel = vec![0, 1];
    act(&mut app, Action::Escape);
    assert!(!app.map_mode && !app.midi.map_mode.load(Ordering::Relaxed));
    assert_eq!((app.armed, app.show_prefs, app.browser), (None, false, None));
    assert_eq!(app.sel, vec![0, 1]);
    assert!(app.devsel.is_some());
    act(&mut app, Action::MapMode);
    act(&mut app, Action::MapMode);
    assert!(!app.map_mode);
}

#[test]
fn cur_clamped_before_actions() {
    let mut app = abc();
    app.cur = 40;
    act(&mut app, Action::Rename);
    assert_eq!(app.rename, Some((5, "M".to_string())));
}

#[test]
fn ids_are_max_plus_one_never_reused() {
    let mut app = abc();
    app.sel = vec![2];
    app.cur = 2;
    act(&mut app, Action::InsertAudio); // id 7
    act(&mut app, Action::Delete); // deletes it
    act(&mut app, Action::InsertAudio);
    // 7 stays retired until the engine has installed the list without it.
    assert_eq!(app.chans[3].s.id, 8);
    app.chans[0].s.id = 40;
    act(&mut app, Action::InsertAudio);
    assert_eq!(app.chans[4].s.id, 41);
}

// ---- devices ---------------------------------------------------------------------------------

/// Strip 0 holds Utility, Limiter, each loaded.
fn with_devices() -> App {
    let mut app = abc();
    let descs = vec![
        PluginDesc::builtin(BUILTIN_UTILITY, "Utility"),
        PluginDesc::builtin(BUILTIN_LIMITER, "Limiter"),
    ];
    let mut errs = Vec::new();
    app.chans[0].live = device::load_chain(&descs, 48000.0, 128, &mut errs);
    assert!(errs.is_empty());
    app.chans[0].s.plugins = descs;
    app
}

fn top(strip: usize, dev: usize) -> DevLoc {
    DevLoc {
        strip,
        dev,
        chain: None,
    }
}

fn dev_of(app: &App, i: usize) -> DeviceRef {
    match &app.chans[0].live[i] {
        Live::Dev(d) => d.clone(),
        _ => panic!("not a device"),
    }
}

fn dev_names(app: &App) -> Vec<&str> {
    app.chans[0].s.plugins.iter().map(|p| p.name.as_str()).collect()
}

fn inside(dev: usize, chain: usize, index: usize) -> DevLoc {
    DevLoc {
        strip: 0,
        dev,
        chain: Some((chain, index)),
    }
}

#[test]
fn fold_sidechain_and_save_rack_commands() {
    let mut app = with_devices();
    exec(&mut app, Cmd::OpenSaveRack(0, 0));
    assert!(app.dialog_ui.save_rack.is_none());
    exec(&mut app, Cmd::GroupIntoRack(top(0, 0)));
    exec(&mut app, Cmd::OpenSaveRack(0, 0));
    let dialog = app.dialog_ui.save_rack.as_ref().unwrap();
    assert_eq!(
        (dialog.strip, dialog.dev, dialog.name.as_str()),
        (0, 0, model::RACK_NAME)
    );
    for loc in [top(0, 0), inside(0, 0, 0), top(0, 1)] {
        clean(&mut app);
        exec(&mut app, Cmd::ToggleDevFold(loc));
        assert!(desc_at(&app, loc).unwrap().folded);
        assert!(app.dirty && !app.need_sync && !app.need_rebuild);
        exec(&mut app, Cmd::ToggleDevFold(loc));
        assert!(!desc_at(&app, loc).unwrap().folded);
        exec(&mut app, Cmd::SetSidechain(loc, Some(2)));
        assert_eq!(desc_at(&app, loc).unwrap().sidechain, Some(2));
        assert!(app.dirty && app.need_rebuild);
    }
    clean(&mut app);
    exec(&mut app, Cmd::ToggleDevFold(inside(0, 1, 0)));
    exec(&mut app, Cmd::SetSidechain(top(100, 1), None));
    assert!(!app.dirty);
}

#[test]
fn drag_across_lists_preserves_instances_and_top_level_maps() {
    let mut app = with_devices();
    let utility = dev_of(&app, 0);
    let limiter = dev_of(&app, 1);
    exec(
        &mut app,
        Cmd::InsertDev(BrowserTarget { strip: 0, chain: None }, PluginDesc::rack()),
    );
    exec(&mut app, Cmd::AddChain(0, 2));
    app.sess.maps = (0..3).map(|i| map_to(Target::DevOn(1, i), i as u8)).collect();
    app.armed = Some(Target::DevOn(1, 1));
    let drag = |app: &mut App, from, to, end| {
        clean(app);
        exec(app, Cmd::MoveDevTo { from, to });
        assert!(app.need_rebuild && app.dirty);
        assert_eq!(app.devsel, Some(end));
        assert!(Arc::ptr_eq(&utility, &live_dev(app, end).unwrap()));
    };
    drag(&mut app, top(0, 0), inside(2, 0, 0), inside(1, 0, 0));
    assert_eq!(maps_of(&app), [(1, Target::DevOn(1, 0)), (2, Target::DevOn(1, 1))]);
    drag(&mut app, inside(1, 0, 0), inside(1, 1, 0), inside(1, 1, 0));
    drag(&mut app, inside(1, 1, 0), top(0, 2), top(0, 1));
    assert_eq!(dev_names(&app), ["Limiter", "Utility"]);
    assert_eq!(maps_of(&app), [(1, Target::DevOn(1, 0))]);
    assert!(Arc::ptr_eq(&limiter, &dev_of(&app, 0)));
    drag(&mut app, top(0, 1), top(0, 0), top(0, 0));
    assert_eq!(maps_of(&app), [(1, Target::DevOn(1, 1))]);
    assert_eq!(app.armed, Some(Target::DevOn(1, 1)));
    drag(&mut app, top(0, 0), top(0, 2), top(0, 1));
    assert_eq!(maps_of(&app), [(1, Target::DevOn(1, 0))]);
}

#[test]
fn drag_between_racks_and_out_before_the_source() {
    let mut app = with_devices();
    let utility = dev_of(&app, 0);
    exec(&mut app, Cmd::GroupIntoRack(top(0, 0)));
    exec(&mut app, Cmd::GroupIntoRack(top(0, 1)));
    app.sess.maps = vec![map_to(Target::DevOn(1, 1), 7)];
    clean(&mut app);
    for (from, to) in [
        (top(0, 0), inside(1, 0, 0)),
        (inside(0, 0, 0), top(1, 0)),
        (inside(0, 0, 0), inside(1, 0, 2)),
        (inside(0, 0, 0), inside(10, 0, 0)),
        (inside(0, 0, 1), top(0, 0)),
    ] {
        exec(&mut app, Cmd::MoveDevTo { from, to });
        assert!(!app.dirty);
    }
    let drag = |from, to| Cmd::MoveDevTo { from, to };
    exec(&mut app, drag(inside(0, 0, 0), inside(1, 0, 0)));
    assert_eq!(app.devsel, Some(inside(0, 0, 0)));
    assert_eq!(maps_of(&app), [(7, Target::DevOn(1, 0))]);
    exec(&mut app, drag(inside(0, 0, 0), inside(0, 0, 2)));
    assert_eq!(app.devsel, Some(inside(0, 0, 1)));
    assert!(Arc::ptr_eq(&utility, &live_dev(&app, inside(0, 0, 1)).unwrap()));
    exec(&mut app, drag(inside(0, 0, 1), top(0, 0)));
    assert_eq!(maps_of(&app), [(7, Target::DevOn(1, 1))]);
    exec(&mut app, drag(inside(1, 0, 0), top(0, 0)));
    assert_eq!(app.devsel, Some(top(0, 0)));
    assert_eq!(dev_names(&app), ["Limiter", "Utility"]);
    assert!(app.sess.maps.is_empty());
    assert!(Arc::ptr_eq(&utility, &dev_of(&app, 1)));
}

#[test]
fn inserted_gate_defaults_to_track_input_only_on_audio_tracks() {
    let mut app = abc();
    app.chans[1].s.midi = Some(0);
    for (strip, source, expected) in [
        (0, None, Some(0)),
        (1, None, None),
        (2, Some(1), Some(1)),
        (3, None, None),
        (5, None, None),
    ] {
        let mut gate = PluginDesc::builtin(model::BUILTIN_GATE, "Gate");
        gate.sidechain = source;
        exec(&mut app, Cmd::InsertDev(BrowserTarget { strip, chain: None }, gate));
        assert_eq!(app.chans[strip].s.plugins[0].sidechain, expected);
    }
}

#[test]
fn device_select_toggle() {
    let mut app = with_devices();
    exec(&mut app, Cmd::SelectDev(top(0, 1)));
    assert_eq!(app.devsel, Some(top(0, 1)));
    exec(&mut app, Cmd::SelectDev(top(0, 7)));
    assert_eq!(app.devsel, Some(top(0, 1)));
    exec(&mut app, Cmd::ToggleDev(top(0, 0)));
    assert!(!app.chans[0].s.plugins[0].enabled);
    assert!(!dev_of(&app, 0).is_on());
    assert!(app.need_sync);
    exec(&mut app, Cmd::ToggleDev(top(0, 0)));
    assert!(dev_of(&app, 0).is_on());
    exec(&mut app, Cmd::Select(1));
    assert_eq!(app.devsel, None);
}

#[test]
fn device_delete_via_key_and_command() {
    let mut app = with_devices();
    let lim = dev_of(&app, 1);
    app.devsel = Some(top(0, 0));
    act(&mut app, Action::Delete);
    assert_eq!(app.chans.len(), 6);
    assert_eq!(dev_names(&app), ["Limiter"]);
    assert!(Arc::ptr_eq(&dev_of(&app, 0), &lim));
    assert_eq!(app.devsel, None);
    assert!(app.need_rebuild);
    // Selection follows a device that moved down.
    let mut app = with_devices();
    app.devsel = Some(top(0, 1));
    exec(&mut app, Cmd::DeleteDev(top(0, 0)));
    assert_eq!(app.devsel, Some(top(0, 0)));
    exec(&mut app, Cmd::DeleteDev(top(0, 5)));
    exec(&mut app, Cmd::DeleteDev(top(9, 0)));
    assert_eq!(app.chans[0].s.plugins.len(), 1);
}

#[test]
fn device_move_clamped_and_selection_follows() {
    let mut app = with_devices();
    let util = dev_of(&app, 0);
    app.devsel = Some(top(0, 0));
    exec(&mut app, Cmd::Action(Action::Move, 1));
    assert_eq!(dev_names(&app), ["Limiter", "Utility"]);
    assert!(Arc::ptr_eq(&dev_of(&app, 1), &util));
    assert_eq!(app.devsel, Some(top(0, 1)));
    assert_eq!(names(&app)[..2], ["A", "B"]);
    clean(&mut app);
    exec(&mut app, Cmd::MoveDev(top(0, 1), 5));
    assert!(!app.need_rebuild);
    exec(&mut app, Cmd::MoveDev(top(0, 1), -9));
    assert_eq!(dev_names(&app), ["Utility", "Limiter"]);
    assert_eq!(app.devsel, Some(top(0, 0)));
}

#[test]
fn device_duplicate_inserts_after() {
    let mut app = with_devices();
    if let Live::Dev(d) = &app.chans[0].live[0] {
        d.imp.params()[0].set(-6.0);
    }
    app.devsel = Some(top(0, 0));
    act(&mut app, Action::Duplicate);
    assert_eq!(dev_names(&app), ["Utility", "Utility", "Limiter"]);
    assert_eq!(app.chans[0].live.len(), 3);
    assert!(!Arc::ptr_eq(&dev_of(&app, 0), &dev_of(&app, 1)));
    // The copy got the synced state.
    assert_eq!(dev_of(&app, 1).imp.params()[0].get(), -6.0);
    assert_eq!(app.chans[0].s.plugins[0].state, app.chans[0].s.plugins[1].state);
    // The copy becomes the selection (select-edits 2.2).
    assert_eq!(app.devsel, Some(top(0, 1)));
    assert_eq!(app.chans.len(), 6);
}

#[test]
fn group_into_rack_in_place() {
    let mut app = with_devices();
    let lim = dev_of(&app, 1);
    app.devsel = Some(top(0, 1));
    act(&mut app, Action::Group);
    assert_eq!(app.chans.len(), 6);
    let r = &app.chans[0].s.plugins[1];
    assert!(r.is_rack());
    assert_eq!(r.name, model::RACK_NAME);
    let ch = &r.chains.as_ref().unwrap()[0];
    assert_eq!(ch.name, "Chain 1");
    assert_eq!(ch.plugins[0].name, "Limiter");
    match &app.chans[0].live[1] {
        Live::Rack(lc) => assert!(Arc::ptr_eq(lc[0][0].as_ref().unwrap(), &lim)),
        _ => panic!("not a rack"),
    }
    // The new rack becomes the selection (select-edits 2.2).
    assert_eq!(app.devsel, Some(top(0, 1)));
    // A rack, or a device inside a chain, is not grouped again, each with its message; Ctrl+G
    // with a chain device selected does not group strips.
    exec(&mut app, Cmd::GroupIntoRack(top(0, 1)));
    assert_eq!(app.status, NO_NESTED_RACK);
    app.status.clear();
    exec(&mut app, Cmd::GroupIntoRack(inside(1, 0, 0)));
    assert_eq!(app.status, ALREADY_IN_RACK);
    assert_eq!(
        app.chans[0].s.plugins[1].chains.as_ref().unwrap()[0].plugins[0].name,
        "Limiter"
    );
    app.status.clear();
    app.devsel = Some(inside(1, 0, 0));
    act(&mut app, Action::Group);
    assert_eq!(app.status, ALREADY_IN_RACK);
    assert_eq!(app.chans[0].s.kind, Kind::Track);
    app.devsel = None;
    act(&mut app, Action::Group);
    assert_eq!(app.chans[0].s.kind, Kind::Group);
}

#[test]
fn chains_add_delete_and_inside_rack_ops() {
    let mut app = with_devices();
    exec(&mut app, Cmd::GroupIntoRack(top(0, 0)));
    exec(&mut app, Cmd::AddChain(0, 0));
    exec(&mut app, Cmd::AddChain(0, 0));
    let names_of = |app: &App| -> Vec<String> {
        app.chans[0].s.plugins[0]
            .chains
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.name.clone())
            .collect()
    };
    assert_eq!(names_of(&app), ["Chain 1", "Chain 2", "Chain 3"]);
    let c2 = &app.chans[0].s.plugins[0].chains.as_ref().unwrap()[1];
    assert!(c2.active && c2.vol == 0.0 && c2.pan == 0.0 && c2.plugins.is_empty());
    exec(&mut app, Cmd::AddChain(0, 1)); // Limiter is not a rack
    assert!(app.chans[0].s.plugins[1].chains.is_none());

    // Inside chain 0: Utility. Duplicate, move, delete there.
    let inside = |j| DevLoc {
        strip: 0,
        dev: 0,
        chain: Some((0, j)),
    };
    exec(&mut app, Cmd::DuplicateDev(inside(0)));
    let rack_live_len = |app: &App, c: usize| match &app.chans[0].live[0] {
        Live::Rack(lc) => lc[c].len(),
        _ => 99,
    };
    assert_eq!(rack_live_len(&app, 0), 2);
    app.devsel = Some(inside(1));
    exec(&mut app, Cmd::Action(Action::Move, -1));
    assert_eq!(app.devsel, Some(inside(0)));
    act(&mut app, Action::Delete);
    assert_eq!(rack_live_len(&app, 0), 1);
    assert_eq!(app.chans[0].s.plugins[0].chains.as_ref().unwrap()[0].plugins.len(), 1);
    assert_eq!(app.devsel, None);

    // Delete chain 1 with the selection in chain 2: it moves to chain 1.
    app.chans[0].s.plugins[0].chains.as_mut().unwrap()[2]
        .plugins
        .push(PluginDesc::builtin(BUILTIN_UTILITY, "U"));
    if let Live::Rack(lc) = &mut app.chans[0].live[0] {
        lc[2].push(None);
    }
    app.devsel = Some(DevLoc {
        strip: 0,
        dev: 0,
        chain: Some((2, 0)),
    });
    exec(&mut app, Cmd::DeleteChain(0, 0, 1));
    assert_eq!(names_of(&app), ["Chain 1", "Chain 3"]);
    assert_eq!(
        app.devsel,
        Some(DevLoc {
            strip: 0,
            dev: 0,
            chain: Some((1, 0))
        })
    );
    exec(&mut app, Cmd::DeleteChain(0, 0, 1));
    assert_eq!(app.devsel, None);
    exec(&mut app, Cmd::DeleteChain(0, 0, 9));
    assert_eq!(names_of(&app), ["Chain 1"]);
    assert!(matches!(&app.chans[0].live[0], Live::Rack(lc) if lc.len() == 1));
}

#[test]
fn insert_rack_selects_it_and_closes_browser() {
    let mut app = with_devices();
    app.browser = Some(BrowserTarget { strip: 0, chain: None });
    exec(
        &mut app,
        Cmd::InsertDev(BrowserTarget { strip: 0, chain: None }, PluginDesc::rack()),
    );
    assert_eq!(dev_names(&app), ["Utility", "Limiter", model::RACK_NAME]);
    assert!(matches!(&app.chans[0].live[2], Live::Rack(lc) if lc.len() == 1 && lc[0].is_empty()));
    assert_eq!(app.devsel, Some(top(0, 2)));
    assert_eq!(app.browser, None);
    assert!(app.need_rebuild);
    // A rack into a chain is refused; a bad target does nothing.
    exec(
        &mut app,
        Cmd::InsertDev(
            BrowserTarget {
                strip: 0,
                chain: Some((2, 0)),
            },
            PluginDesc::rack(),
        ),
    );
    exec(
        &mut app,
        Cmd::InsertDev(
            BrowserTarget {
                strip: 0,
                chain: Some((0, 0)),
            },
            PluginDesc::rack(),
        ),
    );
    exec(
        &mut app,
        Cmd::InsertDev(BrowserTarget { strip: 30, chain: None }, PluginDesc::rack()),
    );
    assert_eq!(app.chans[0].s.plugins.len(), 3);
    assert!(app.chans[0].s.plugins[2].chains.as_ref().unwrap()[0].plugins.is_empty());
}

#[test]
fn device_ops_without_loaded_devices_edit_descriptions() {
    let mut app = abc();
    app.chans[1].s.plugins = vec![
        PluginDesc::builtin(BUILTIN_UTILITY, "U1"),
        PluginDesc::builtin(BUILTIN_UTILITY, "U2"),
    ];
    exec(&mut app, Cmd::MoveDev(top(1, 0), 1));
    exec(&mut app, Cmd::GroupIntoRack(top(1, 0)));
    exec(&mut app, Cmd::ToggleDev(top(1, 1)));
    exec(&mut app, Cmd::DeleteDev(top(1, 1)));
    assert!(app.chans[1].live.is_empty());
    assert_eq!(app.chans[1].s.plugins.len(), 1);
    assert_eq!(
        app.chans[1].s.plugins[0].chains.as_ref().unwrap()[0].plugins[0].name,
        "U2"
    );
}

#[test]
fn delete_strip_with_device_selected_elsewhere_is_device_delete() {
    // Del with a device selected never deletes strips (strip-ops 2.1).
    let mut app = with_devices();
    app.devsel = Some(top(0, 1));
    app.sel = vec![1];
    act(&mut app, Action::Delete);
    assert_eq!(app.chans.len(), 6);
    assert_eq!(dev_names(&app), ["Utility"]);
}

// ---- MIDI maps follow indexed targets --------------------------------------------------------

fn map_to(t: Target, d1: u8) -> Map {
    Map {
        msg: [0xB0, d1],
        target: t,
        min: 0.0,
        max: 1.0,
    }
}

/// (d1, target) of every map, in order.
fn maps_of(app: &App) -> Vec<(u8, Target)> {
    app.sess.maps.iter().map(|m| (m.msg[1], m.target)).collect()
}

#[test]
fn maps_follow_device_delete() {
    let mut app = with_devices();
    app.sess.maps = vec![
        map_to(Target::DevOn(1, 0), 10),
        map_to(Target::DevOn(1, 1), 11),
        map_to(Target::DevOn(2, 1), 12),
        map_to(Target::Vol(1), 13),
    ];
    app.armed = Some(Target::DevOn(1, 1));
    clean(&mut app);
    exec(&mut app, Cmd::DeleteDev(top(0, 0)));
    assert_eq!(
        maps_of(&app),
        [
            (11, Target::DevOn(1, 0)),
            (12, Target::DevOn(2, 1)),
            (13, Target::Vol(1))
        ]
    );
    assert_eq!(app.armed, Some(Target::DevOn(1, 0)));
    assert!(app.dirty);
    // Deleting the armed device disarms.
    exec(&mut app, Cmd::DeleteDev(top(0, 0)));
    assert_eq!(maps_of(&app), [(12, Target::DevOn(2, 1)), (13, Target::Vol(1))]);
    assert_eq!(app.armed, None);
}

#[test]
fn maps_swap_when_devices_swap() {
    let mut app = with_devices();
    app.sess.maps = vec![map_to(Target::DevOn(1, 0), 10), map_to(Target::DevOn(1, 1), 11)];
    exec(&mut app, Cmd::MoveDev(top(0, 0), 1));
    assert_eq!(dev_names(&app), ["Limiter", "Utility"]);
    assert_eq!(maps_of(&app), [(10, Target::DevOn(1, 1)), (11, Target::DevOn(1, 0))]);
    // A move that does nothing (clamped at the end) leaves them alone.
    exec(&mut app, Cmd::MoveDev(top(0, 1), 1));
    assert_eq!(maps_of(&app), [(10, Target::DevOn(1, 1)), (11, Target::DevOn(1, 0))]);
}

#[test]
fn maps_follow_device_duplicate() {
    let mut app = with_devices();
    app.sess.maps = vec![map_to(Target::DevOn(1, 0), 10), map_to(Target::DevOn(1, 1), 11)];
    exec(&mut app, Cmd::DuplicateDev(top(0, 0)));
    assert_eq!(dev_names(&app), ["Utility", "Utility", "Limiter"]);
    // The copy has no map; the device after it keeps its own.
    assert_eq!(maps_of(&app), [(10, Target::DevOn(1, 0)), (11, Target::DevOn(1, 2))]);
}

#[test]
fn maps_of_a_device_grouped_into_a_rack_are_dropped() {
    let mut app = with_devices();
    app.sess.maps = vec![map_to(Target::DevOn(1, 0), 10), map_to(Target::DevOn(1, 1), 11)];
    exec(&mut app, Cmd::GroupIntoRack(top(0, 1)));
    // Chain devices cannot be DevOn targets; the rack in its place starts unmapped.
    assert_eq!(maps_of(&app), [(10, Target::DevOn(1, 0))]);
    // Edits inside the rack's chain do not touch top-level maps.
    app.sess.maps.push(map_to(Target::DevOn(1, 1), 12));
    exec(
        &mut app,
        Cmd::DeleteDev(DevLoc {
            strip: 0,
            dev: 1,
            chain: Some((0, 0)),
        }),
    );
    assert_eq!(maps_of(&app), [(10, Target::DevOn(1, 0)), (12, Target::DevOn(1, 1))]);
}

#[test]
fn maps_follow_return_delete() {
    let mut app = abc();
    for c in &mut app.chans[..3] {
        c.s.sends = vec![-1.0, -2.0];
    }
    app.sess.maps = vec![
        map_to(Target::Send(1, 0), 10),
        map_to(Target::Send(2, 1), 11),
        map_to(Target::Active(4), 12),
    ];
    app.armed = Some(Target::Send(3, 0));
    exec(&mut app, Cmd::DeleteStrip(3));
    assert_eq!(names(&app), ["A", "B", "C", "R2", "M"]);
    assert_eq!(app.chans[0].s.sends, vec![-2.0]);
    // Maps of R1's send are gone; R2's send is now slot 0. The R1 strip map goes with the
    // strip at the next engine rebuild (it names a strip id).
    assert_eq!(maps_of(&app), [(11, Target::Send(2, 0)), (12, Target::Active(4))]);
    assert_eq!(app.armed, None);
}

#[test]
fn maps_swap_when_returns_swap() {
    let mut app = abc();
    for c in &mut app.chans[..3] {
        c.s.sends = vec![-1.0, -2.0];
    }
    app.sess.maps = vec![map_to(Target::Send(1, 0), 10), map_to(Target::Send(1, 1), 11)];
    app.cur = 3;
    exec(&mut app, Cmd::Action(Action::Move, 1));
    assert_eq!(names(&app)[3..], ["R2", "R1", "M"]);
    assert_eq!(app.chans[0].s.sends, vec![-2.0, -1.0]);
    assert_eq!(maps_of(&app), [(10, Target::Send(1, 1)), (11, Target::Send(1, 0))]);
    // Back again by drag and drop onto the first return slot.
    exec(&mut app, Cmd::DragDrop(4, 3.0));
    assert_eq!(names(&app)[3..], ["R1", "R2", "M"]);
    assert_eq!(maps_of(&app), [(10, Target::Send(1, 0)), (11, Target::Send(1, 1))]);
}

#[test]
fn maps_unchanged_by_return_insert_and_track_moves() {
    let mut app = abc();
    for c in &mut app.chans[..3] {
        c.s.sends = vec![-1.0, -2.0];
    }
    let maps = vec![map_to(Target::Send(1, 1), 10), map_to(Target::DevOn(2, 0), 11)];
    app.sess.maps = maps.clone();
    app.cur = 0;
    act(&mut app, Action::InsertReturn);
    exec(&mut app, Cmd::Action(Action::Move, 1));
    assert_eq!(app.sess.maps, maps);
}

#[test]
fn index_helpers() {
    assert_eq!((0..4).map(|j| moved_index(j, 0, 2)).collect::<Vec<_>>(), [2, 0, 1, 3]);
    assert_eq!((0..4).map(|j| moved_index(j, 3, 1)).collect::<Vec<_>>(), [0, 2, 3, 1]);
    assert_eq!(
        (0..3).map(|j| removed_index(j, 1)).collect::<Vec<_>>(),
        [Some(0), None, Some(1)]
    );
}

// ---- references kept across structural edits (review 2) -------------------------------------

/// Strip A holds [U, rack 1, rack 2, rack 3]; each rack has one chain with one Utility.
fn racks() -> App {
    let mut app = abc();
    let mut list = vec![PluginDesc::builtin(BUILTIN_UTILITY, "U")];
    for n in 1..=3 {
        let mut r = PluginDesc::rack();
        r.chains.as_mut().unwrap()[0]
            .plugins
            .push(PluginDesc::builtin(BUILTIN_UTILITY, &format!("in{n}")));
        list.push(r);
    }
    app.chans[0].s.plugins = list;
    app
}

#[test]
fn browser_closes_when_its_strip_index_may_change() {
    let mut app = abc();
    exec(&mut app, Cmd::OpenBrowser(BrowserTarget { strip: 2, chain: None }));
    // A selection change keeps it open.
    exec(&mut app, Cmd::Select(0));
    assert!(app.browser.is_some());
    exec(&mut app, Cmd::DeleteStrip(1));
    assert!(app.browser.is_none(), "index 2 now names a Return");
    exec(&mut app, Cmd::OpenBrowser(BrowserTarget { strip: 1, chain: None }));
    act(&mut app, Action::InsertAudio);
    assert!(app.browser.is_none());
}

#[test]
fn browser_on_a_rack_chain_closes_after_top_level_edits() {
    let mut app = racks();
    let open = |app: &mut App| {
        exec(
            app,
            Cmd::OpenBrowser(BrowserTarget {
                strip: 0,
                chain: Some((2, 0)),
            }),
        )
    };
    open(&mut app);
    // Edits inside a chain and on other strips keep it open.
    exec(
        &mut app,
        Cmd::MoveDev(
            DevLoc {
                strip: 0,
                dev: 1,
                chain: Some((0, 0)),
            },
            1,
        ),
    );
    exec(&mut app, Cmd::AddChain(0, 2));
    exec(&mut app, Cmd::DeleteChain(0, 2, 1));
    exec(
        &mut app,
        Cmd::DeleteDev(DevLoc {
            strip: 1,
            dev: 0,
            chain: None,
        }),
    );
    assert!(app.browser.is_some());
    exec(
        &mut app,
        Cmd::DeleteDev(DevLoc {
            strip: 0,
            dev: 0,
            chain: None,
        }),
    );
    assert!(app.browser.is_none(), "rack 2 moved to index 1");
    open(&mut app);
    exec(
        &mut app,
        Cmd::MoveDev(
            DevLoc {
                strip: 0,
                dev: 0,
                chain: None,
            },
            1,
        ),
    );
    assert!(app.browser.is_none());
    open(&mut app);
    exec(&mut app, Cmd::DeleteChain(0, 2, 0));
    assert!(app.browser.is_none(), "its chain is gone");
}

#[test]
fn selection_inside_a_rack_follows_top_level_edits() {
    let sel = |dev| DevLoc {
        strip: 0,
        dev,
        chain: Some((0, 0)),
    };
    let name = |app: &App| desc_at(app, app.devsel.unwrap()).unwrap().name.clone();
    let mut app = racks();
    app.devsel = Some(sel(2));
    exec(
        &mut app,
        Cmd::DeleteDev(DevLoc {
            strip: 0,
            dev: 0,
            chain: None,
        }),
    );
    assert_eq!(app.devsel, Some(sel(1)));
    assert_eq!(name(&app), "in2");
    exec(
        &mut app,
        Cmd::MoveDev(
            DevLoc {
                strip: 0,
                dev: 0,
                chain: None,
            },
            1,
        ),
    );
    assert_eq!(app.devsel, Some(sel(0)));
    assert_eq!(name(&app), "in2");
    // A copy of a rack goes after it and becomes the selection (select-edits 2.2).
    exec(&mut app, Cmd::DuplicateDev(top(0, 0)));
    assert_eq!(app.devsel, Some(top(0, 1)));
    assert_eq!(
        app.chans[0].s.plugins[1].chains.as_ref().unwrap()[0].plugins[0].name,
        "in2"
    );
    app.devsel = Some(sel(0));
    // Deleting the rack itself drops the selection.
    exec(
        &mut app,
        Cmd::DeleteDev(DevLoc {
            strip: 0,
            dev: 0,
            chain: None,
        }),
    );
    assert_eq!(app.devsel, None);
}

#[test]
fn armed_control_of_a_deleted_strip_is_dropped() {
    let mut app = abc();
    app.map_mode = true;
    app.armed = Some(Target::Vol(3));
    let r = eframe::egui::Rect::NOTHING;
    app.map_ctrls = vec![(r, Target::Vol(3)), (r, Target::Vol(1))];
    exec(&mut app, Cmd::DeleteStrip(2));
    assert_eq!(app.armed, None);
    assert_eq!(app.map_ctrls.len(), 1);
    // Another strip's arm survives.
    app.armed = Some(Target::Vol(1));
    exec(&mut app, Cmd::DeleteStrip(1));
    assert_eq!(app.armed, Some(Target::Vol(1)));
}

#[test]
fn repair_reports_renumbered_ids() {
    let mut s = vec![
        st(Kind::Track, "A", 1, 0),
        st(Kind::Track, "B", 1, 0),
        st(Kind::Master, "M", 3, 0),
    ];
    assert!(crate::model::repair(&mut s));
    assert_eq!(s.iter().map(|s| s.id).collect::<Vec<_>>(), vec![1, 2, 3]);
    assert!(!crate::model::repair(&mut s));
}

/// A Return whose `parent` names a group. `model::repair` clears such a link when a file is
/// loaded, so it is set here afterwards: the ops stay safe with one in memory.
fn return_in_a_group() -> App {
    let mut app = mk(vec![
        st(Kind::Track, "T", 1, 0),
        st(Kind::Group, "G", 2, 0),
        st(Kind::Track, "x", 3, 2),
        st(Kind::Return, "R", 4, 0),
        st(Kind::Return, "R2", 5, 0),
        st(Kind::Master, "M", 6, 0),
    ]);
    app.chans[3].s.parent = 2;
    app
}

#[test]
fn deleting_a_group_never_takes_a_return_with_it_silently() {
    let mut app = return_in_a_group();
    app.chans[0].s.sends = vec![-1.0, -2.0];
    exec(&mut app, Cmd::DeleteStrip(1));
    assert_eq!(names(&app), ["T", "R", "R2", "M"]);
    let r2 = app.chans.iter().position(|c| c.s.name == "R2").unwrap() - app.n_tracks();
    assert_eq!(app.chans[0].s.sends.get(r2), Some(&-2.0));
}

#[test]
fn group_ops_leave_a_return_with_a_stale_parent_in_place() {
    let mut app = return_in_a_group();
    // Ungroup lifts only the group's tracks and groups.
    exec(&mut app, Cmd::UngroupStrip(1));
    assert_eq!(names(&app), ["T", "x", "R", "R2", "M"]);
    assert_eq!(app.chans[2].s.parent, 2);

    let mut app = return_in_a_group();
    exec(&mut app, Cmd::DragDrop(1, 0.0));
    assert_eq!(names(&app), ["G", "x", "T", "R", "R2", "M"]);
    // The Returns are siblings of each other whatever their `parent` says.
    exec(&mut app, Cmd::DragDrop(3, 4.0));
    assert_eq!(names(&app), ["G", "x", "T", "R2", "R", "M"]);
}

#[test]
fn return_move_after_duplicating_a_group_that_holds_a_return_does_not_panic() {
    let mut app = mk(vec![
        st(Kind::Group, "G", 1, 0),
        st(Kind::Track, "x", 2, 1),
        st(Kind::Return, "R1", 3, 0),
        st(Kind::Return, "R2", 4, 0),
        st(Kind::Return, "R3", 5, 0),
        st(Kind::Return, "R4", 6, 0),
        st(Kind::Master, "M", 7, 0),
    ]);
    // As in `return_in_a_group`: the stale link is set past `model::repair`.
    app.chans[2].s.parent = 1;
    assert!(crate::model::valid_layout(
        &app.chans.iter().map(|c| c.s.clone()).collect::<Vec<_>>()
    ));
    act(&mut app, Action::Duplicate);
    // The block of G is G and x: R1 is not copied into the track section.
    assert_eq!(names(&app), ["G", "x", "G", "x", "R1", "R2", "R3", "R4", "M"]);
    assert_eq!(app.cur, 2);
    act(&mut app, Action::InsertAudio);
    app.cur = names(&app).iter().position(|&n| n == "R2").unwrap();
    exec(&mut app, Cmd::Action(Action::Move, 1));
    assert_eq!(names(&app)[5..], ["R1", "R3", "R2", "R4", "M"]);
}

#[test]
fn new_return_gets_nothing_from_a_long_sends_list() {
    let mut app = abc();
    app.chans[0].s.sends = vec![-1.0, -2.0, -6.0];
    act(&mut app, Action::InsertReturn);
    assert_eq!(names(&app)[3..], ["R1", "R2", "Return", "M"]);
    assert_eq!(app.chans[0].s.sends[2], DB_OFF, "{:?}", app.chans[0].s.sends);
    assert_eq!(app.chans[0].s.sends.len(), 3);
}

#[test]
fn long_sends_lists_reorder_with_returns() {
    let mut app = abc();
    app.chans[0].s.sends = vec![-1.0, -2.0, -6.0];
    app.cur = 3;
    exec(&mut app, Cmd::Action(Action::Move, 1));
    assert_eq!(names(&app)[3..], ["R2", "R1", "M"]);
    assert_eq!(app.chans[0].s.sends, [-2.0, -1.0]);
}

#[test]
fn deleting_a_return_trims_a_long_sends_list() {
    let mut app = abc();
    app.chans[0].s.sends = vec![-1.0, -2.0, -6.0];
    exec(&mut app, Cmd::DeleteStrip(3));
    assert_eq!(names(&app)[3..], ["R2", "M"]);
    assert_eq!(app.chans[0].s.sends, [-2.0]);
}

/// Ids at the top of the range, as a file may carry them (`model::repair` keeps them).
fn top_ids() -> App {
    mk(vec![
        st(Kind::Group, "G", u32::MAX - 1, 0),
        st(Kind::Track, "x", u32::MAX, u32::MAX - 1),
        st(Kind::Track, "y", 2, u32::MAX - 1),
        st(Kind::Return, "R", 1, 0),
        st(Kind::Master, "M", 4, 0),
    ])
}

fn unique_nonzero_ids(app: &App) -> bool {
    let mut v = ids(app);
    v.sort_unstable();
    v.dedup();
    v.len() == app.chans.len() && !v.contains(&0)
}

#[test]
fn new_strips_get_unused_ids_when_the_top_id_is_taken() {
    let mut app = top_ids();
    app.cur = 3;
    act(&mut app, Action::InsertAudio);
    assert_eq!(app.chans[3].s.id, 3);
    act(&mut app, Action::InsertReturn);
    assert_eq!(app.chans[5].s.id, 5);
    app.sel = vec![3];
    act(&mut app, Action::Group);
    assert_eq!(app.chans[3].s.id, 6);
    assert!(unique_nonzero_ids(&app), "{:?}", ids(&app));
}

#[test]
fn duplicate_takes_several_unused_ids_near_the_top() {
    let mut app = top_ids();
    act(&mut app, Action::Duplicate);
    assert_eq!(names(&app), ["G", "x", "y", "G", "x", "y", "R", "M"]);
    assert_eq!(ids(&app)[3..6], [3, 5, 6]);
    // The copies keep their tree: x and y sit in the copied group.
    assert_eq!(parents(&app)[3..6], [0, 3, 3]);
    assert!(unique_nonzero_ids(&app), "{:?}", ids(&app));
}

#[test]
fn maps_and_sidechains_of_a_deleted_strip_do_not_bind_to_a_new_strip_with_its_id() {
    let mut app = abc();
    app.sel = vec![2];
    app.cur = 2;
    act(&mut app, Action::InsertAudio);
    app.sess.maps = vec![map_to(Target::Vol(7), 1)];
    let mut u = PluginDesc::builtin(BUILTIN_UTILITY, "U");
    u.sidechain = Some(7);
    app.chans[0].s.plugins.push(u);
    act(&mut app, Action::Delete);
    act(&mut app, Action::InsertAudio);
    // Id 7 stays reserved until the engine has installed the list without it, so neither the
    // map, the sidechain source nor the engine state of the deleted strip reaches this one.
    assert_ne!(app.chans[3].s.id, 7);
    app.flush_engine();
    assert!(
        app.sess.maps.is_empty(),
        "the deleted strip's map now drives the new one"
    );
    assert_eq!(app.chans[0].s.plugins[0].sidechain, None);
}

#[test]
fn a_freed_strip_id_is_handed_out_again_only_after_the_engine_rebuild() {
    let mut app = abc();
    act(&mut app, Action::InsertAudio);
    assert_eq!(app.chans[app.cur].s.id, 7);
    act(&mut app, Action::Delete);
    act(&mut app, Action::InsertAudio);
    assert_eq!(app.chans[app.cur].s.id, 8);
    act(&mut app, Action::Delete);
    app.flush_engine();
    act(&mut app, Action::InsertAudio);
    assert_eq!(app.chans[app.cur].s.id, 7);

    // The id of an ungrouped group is retired the same way.
    let mut app = abc();
    app.sel = vec![0, 1];
    act(&mut app, Action::Group);
    assert_eq!(app.chans[0].s.id, 7);
    app.sess.maps = vec![map_to(Target::Vol(7), 1)];
    exec(&mut app, Cmd::UngroupStrip(0));
    act(&mut app, Action::InsertAudio);
    assert_ne!(app.chans[app.cur].s.id, 7);
    app.flush_engine();
    assert!(app.sess.maps.is_empty());
}

#[test]
fn armed_control_of_an_ungrouped_group_is_dropped() {
    let mut app = abc();
    app.sel = vec![0, 1];
    act(&mut app, Action::Group);
    assert_eq!(app.chans[0].s.id, 7);
    app.map_mode = true;
    app.armed = Some(Target::Vol(7));
    exec(&mut app, Cmd::UngroupStrip(0));
    assert_eq!(app.armed, None, "id 7 goes to a later new strip");
}

#[test]
fn inline_rename_keeps_naming_its_strip() {
    let mut app = abc();
    app.rename = Some((2, "Renamed".to_string()));
    app.cur = 0;
    app.sel = vec![0];
    act(&mut app, Action::InsertAudio);
    assert!(app.rename.as_ref().is_none_or(|r| app.chans[r.0].s.name == "C"));
    exec(&mut app, Cmd::CommitRename(2));
    assert_eq!(app.chans[2].s.name, "B");
}

#[test]
fn inline_rename_ends_when_any_strip_op_shifts_its_strip() {
    let ops: [fn(&mut App); 4] = [
        |app| act(app, Action::Duplicate),
        |app| act(app, Action::Group),
        |app| exec(app, Cmd::UngroupStrip(0)),
        |app| exec(app, Cmd::DragDrop(4, 0.0)),
    ];
    for (n, op) in ops.iter().enumerate() {
        let mut app = nested();
        app.rename = Some((4, "Renamed".to_string()));
        app.sel = vec![0];
        op(&mut app);
        assert!(
            app.rename.as_ref().is_none_or(|r| app.chans[r.0].s.name == "T"),
            "op {n}"
        );
        exec(&mut app, Cmd::CommitRename(4));
        assert!(!names(&app).contains(&"Renamed"), "op {n}: {:?}", names(&app));
    }
    // A rename that no shift touches goes on.
    let mut app = abc();
    app.rename = Some((0, "Renamed".to_string()));
    app.cur = 2;
    act(&mut app, Action::InsertAudio);
    exec(&mut app, Cmd::CommitRename(0));
    assert_eq!(app.chans[0].s.name, "Renamed");
}

#[test]
fn selection_inside_the_rack_right_after_a_deleted_device_follows_it() {
    let mut app = racks();
    app.devsel = Some(inside(1, 0, 0));
    exec(&mut app, Cmd::DeleteDev(top(0, 0)));
    assert_eq!(app.devsel, Some(inside(0, 0, 0)));
    assert_eq!(desc_at(&app, inside(0, 0, 0)).unwrap().name, "in1");
    // A selection inside the deleted rack itself goes with it.
    exec(&mut app, Cmd::DeleteDev(top(0, 0)));
    assert_eq!(app.devsel, None);
}

#[test]
fn save_rack_dialog_never_names_another_rack() {
    let mut app = racks();
    exec(&mut app, Cmd::OpenSaveRack(0, 1));
    exec(&mut app, Cmd::DeleteDev(top(0, 0)));
    if let Some(d) = app.dialog_ui.save_rack.as_ref() {
        let inner = desc_at(
            &app,
            DevLoc {
                strip: d.strip,
                dev: d.dev,
                chain: Some((0, 0)),
            },
        )
        .map(|p| p.name.as_str());
        assert_eq!(inner, Some("in1"), "Save would rename and write another rack");
    }
}

/// The rack the Save Rack dialog names, by the name of its first inner device.
fn save_rack_target(app: &App) -> Option<(usize, &str)> {
    let d = app.dialog_ui.save_rack.as_ref()?;
    let inner = desc_at(
        app,
        DevLoc {
            strip: d.strip,
            dev: d.dev,
            chain: Some((0, 0)),
        },
    )?;
    Some((d.strip, inner.name.as_str()))
}

#[test]
fn save_rack_dialog_follows_its_rack_and_closes_with_it() {
    let mut app = racks();
    exec(&mut app, Cmd::OpenSaveRack(0, 2));
    exec(&mut app, Cmd::MoveDev(top(0, 2), -2));
    assert_eq!(save_rack_target(&app), Some((0, "in2")));
    exec(&mut app, Cmd::DuplicateDev(top(0, 1)));
    exec(
        &mut app,
        Cmd::MoveDevTo {
            from: top(0, 3),
            to: top(0, 0),
        },
    );
    assert_eq!(save_rack_target(&app), Some((0, "in2")));
    // Strip operations move it with its strip.
    app.cur = 0;
    app.devsel = None;
    exec(&mut app, Cmd::Action(Action::Move, 2));
    assert_eq!(names(&app)[..3], ["B", "C", "A"]);
    assert_eq!(save_rack_target(&app), Some((2, "in2")));
    app.sel = vec![0];
    act(&mut app, Action::Group);
    assert_eq!(save_rack_target(&app), Some((3, "in2")));
    exec(&mut app, Cmd::UngroupStrip(0));
    exec(&mut app, Cmd::DeleteStrip(0));
    assert_eq!(save_rack_target(&app), Some((1, "in2")));
    // Moving its only device out of the rack removes the rack: the dialog closes.
    let at = app.dialog_ui.save_rack.as_ref().unwrap().dev;
    exec(
        &mut app,
        Cmd::MoveDevTo {
            from: DevLoc {
                strip: 1,
                dev: at,
                chain: Some((0, 0)),
            },
            to: top(1, 0),
        },
    );
    assert!(app.dialog_ui.save_rack.is_none());
    // So does deleting the rack, or its strip.
    exec(&mut app, Cmd::OpenSaveRack(1, 1));
    exec(&mut app, Cmd::DeleteDev(top(1, 1)));
    assert!(app.dialog_ui.save_rack.is_none());
    exec(&mut app, Cmd::OpenSaveRack(1, 3));
    assert!(app.dialog_ui.save_rack.is_some());
    exec(&mut app, Cmd::DeleteStrip(1));
    assert!(app.dialog_ui.save_rack.is_none());
}

#[test]
fn racks_keep_their_shown_chain_when_devices_move() {
    let mut app = racks();
    let id = app.chans[0].s.id;
    app.dev_ui.chain_sel.insert((id, 2), 1);
    exec(&mut app, Cmd::DeleteDev(top(0, 0)));
    assert_eq!(app.dev_ui.chain_sel.get(&(id, 1)), Some(&1));
    exec(&mut app, Cmd::MoveDev(top(0, 1), 1));
    assert_eq!(app.dev_ui.chain_sel.get(&(id, 2)), Some(&1));
    exec(&mut app, Cmd::DeleteDev(top(0, 2)));
    assert!(app.dev_ui.chain_sel.is_empty());
}

#[test]
fn undo_keeps_the_chain_each_rack_shows() {
    let mut a = racks();
    let id = a.chans[0].s.id;
    exec(&mut a, Cmd::AddChain(0, 1));
    exec(&mut a, Cmd::AddChain(0, 3));
    a.checkpoint();
    // Rack 1 (index 1) shows chain 2, rack 3 (index 3) shows chain 2 too.
    a.dev_ui.chain_sel.insert((id, 1), 1);
    a.dev_ui.chain_sel.insert((id, 3), 1);
    // An unrelated fader move, undone and redone.
    a.chans[2].s.vol = -3.0;
    a.touch();
    a.checkpoint();
    act(&mut a, Action::Undo);
    assert_eq!(a.dev_ui.chain_sel.get(&(id, 1)), Some(&1));
    assert_eq!(a.dev_ui.chain_sel.get(&(id, 3)), Some(&1));
    act(&mut a, Action::Redo);
    assert_eq!(a.dev_ui.chain_sel.get(&(id, 1)), Some(&1));
    // Undoing a delete in front of the racks moves them: they keep their chain.
    exec(&mut a, Cmd::DeleteDev(top(0, 0)));
    a.checkpoint();
    assert_eq!(a.dev_ui.chain_sel.get(&(id, 0)), Some(&1));
    act(&mut a, Action::Undo);
    assert_eq!(a.dev_ui.chain_sel.get(&(id, 1)), Some(&1));
    assert_eq!(a.dev_ui.chain_sel.get(&(id, 3)), Some(&1));
    assert_eq!(a.dev_ui.chain_sel.get(&(id, 0)), None);
    act(&mut a, Action::Redo);
    assert_eq!(a.dev_ui.chain_sel.get(&(id, 0)), Some(&1));
}

#[test]
fn undo_shows_the_chain_of_the_selected_device() {
    let mut a = racks();
    exec(&mut a, Cmd::AddChain(0, 1));
    exec(
        &mut a,
        Cmd::InsertDev(
            BrowserTarget {
                strip: 0,
                chain: Some((1, 1)),
            },
            util("deep"),
        ),
    );
    a.checkpoint();
    let id = a.chans[0].s.id;
    a.dev_ui.chain_sel.insert((id, 1), 1);
    exec(&mut a, Cmd::SelectDev(inside(1, 1, 0)));
    a.checkpoint();
    // The user goes back to chain 1, then undoes a fader move.
    a.dev_ui.chain_sel.insert((id, 1), 0);
    a.chans[2].s.vol = -3.0;
    a.touch();
    a.checkpoint();
    act(&mut a, Action::Undo);
    assert_eq!(a.devsel, Some(inside(1, 1, 0)));
    assert_eq!(
        a.dev_ui.chain_sel.get(&(id, 1)),
        Some(&1),
        "the selected device is in sight"
    );
}

#[test]
fn a_rack_from_the_browser_is_the_whole_selection() {
    let mut a = plugins(&["A", "B", "C"]);
    exec(&mut a, Cmd::SelectDev(top(0, 0)));
    exec(&mut a, Cmd::ToggleSelection(top(0, 2)));
    exec(
        &mut a,
        Cmd::InsertDev(BrowserTarget { strip: 0, chain: None }, PluginDesc::rack()),
    );
    assert_eq!(a.devsel, Some(top(0, 3)));
    assert!(!a.selected(top(0, 2)), "C is no longer selected");
    act(&mut a, Action::Delete);
    assert_eq!(dev_names(&a), ["A", "B", "C"]);
}

fn session_json(app: &mut App) -> serde_json::Value {
    app.flush_engine();
    app.checkpoint();
    let mut session = app.sess.clone();
    session.strips = app.chans.iter().map(|ch| ch.s.clone()).collect();
    serde_json::to_value(session).unwrap()
}

fn round_trip(app: &mut App, edit: impl FnOnce(&mut App)) {
    let before = session_json(app);
    edit(app);
    let after = session_json(app);
    assert_ne!(before, after);
    act(app, Action::Undo);
    assert_eq!(app.status, "Undone (Ctrl+Y to redo)");
    assert_eq!(session_json(app), before);
    act(app, Action::Redo);
    assert_eq!(app.status, "Redone");
    assert_eq!(session_json(app), after);
}

#[test]
fn history_round_trips_strip_and_routing_edits() {
    for action in [
        Action::InsertAudio,
        Action::InsertMidi,
        Action::InsertReturn,
        Action::Duplicate,
        Action::Group,
        Action::SoloSelected,
        Action::ActiveSelected,
        Action::Delete,
    ] {
        round_trip(&mut abc(), |app| act(app, action));
    }
    round_trip(&mut nested(), |app| act(app, Action::Ungroup));
    for cmd in [
        Cmd::SetColour(0, 7),
        Cmd::DragDrop(0, 2.),
        Cmd::Action(Action::Move, 1),
        Cmd::Action(Action::ToggleActive, 1),
        Cmd::DeleteStrip(0),
        Cmd::DeleteStrip(3),
    ] {
        let mut app = abc();
        app.sess.maps = vec![map_to(Target::Send(1, 0), 1), map_to(Target::Send(2, 1), 2)];
        app.chans[0].s.sends = vec![-9., -21.];
        round_trip(&mut app, |app| exec(app, cmd));
    }
    round_trip(&mut abc(), |app| {
        app.rename = Some((0, "Renamed".into()));
        exec(app, Cmd::CommitRename(0));
    });
    round_trip(&mut abc(), |app| {
        app.chans[0].s.input = Input::Mono(1);
        app.chans[0].s.vol = -11.;
        app.sess.maps.push(map_to(Target::Vol(1), 5));
        app.touch();
    });
}

#[test]
fn history_round_trips_devices_racks_and_live_parameters() {
    let mut app = with_devices();
    let utility = dev_of(&app, 0);
    let meter = app.chans[0].meter.clone();
    round_trip(&mut app, |_| utility.imp.params()[0].set(-7.));
    assert_eq!(utility.imp.params()[0].get(), -7.);
    round_trip(&mut app, |a| exec(a, Cmd::GroupIntoRack(top(0, 0))));
    round_trip(&mut app, |a| exec(a, Cmd::AddChain(0, 0)));
    round_trip(&mut app, |a| {
        exec(
            a,
            Cmd::MoveDevTo {
                from: inside(0, 0, 0),
                to: inside(0, 1, 0),
            },
        )
    });
    assert!(Arc::ptr_eq(&utility, &live_dev(&app, inside(0, 1, 0)).unwrap()));
    assert!(Arc::ptr_eq(&meter, &app.chans[0].meter));
    round_trip(&mut app, |a| exec(a, Cmd::DeleteChain(0, 0, 1)));
    for cmd in [
        Cmd::ToggleDev(top(0, 0)),
        Cmd::DuplicateDev(top(0, 0)),
        Cmd::MoveDev(top(0, 0), 1),
        Cmd::SetSidechain(top(0, 0), Some(2)),
        Cmd::DeleteDev(top(0, 0)),
        Cmd::InsertDev(
            BrowserTarget { strip: 0, chain: None },
            PluginDesc::builtin(BUILTIN_UTILITY, "New"),
        ),
    ] {
        let mut a = with_devices();
        dev_of(&a, 0).imp.params()[0].set(-12.);
        round_trip(&mut a, |a| exec(a, cmd));
    }
}

#[test]
fn undo_flushes_pending_edits_and_clears_stale_targets() {
    let mut app = abc();
    act(&mut app, Action::Undo);
    assert_eq!(app.status, "Nothing to undo");
    exec(
        &mut app,
        Cmd::InsertDev(BrowserTarget { strip: 0, chain: None }, PluginDesc::rack()),
    );
    exec(&mut app, Cmd::OpenSaveRack(0, 0));
    app.browser = Some(BrowserTarget {
        strip: 0,
        chain: Some((0, 0)),
    });
    app.rename = Some((0, "old".into()));
    app.armed = Some(Target::DevOn(1, 0));
    app.dev_ui.chain_sel.insert((1, 0), 0);
    app.sel = vec![usize::MAX];
    act(&mut app, Action::Undo);
    assert!(app.browser.is_none() && app.dialog_ui.save_rack.is_none() && app.rename.is_none());
    assert!(app.devsel.is_none() && app.armed.is_none() && app.dev_ui.chain_sel.is_empty());
    assert_eq!(app.sel, [0]);
    act(&mut app, Action::InsertAudio);
    act(&mut app, Action::Redo);
    assert_eq!(app.status, "Nothing to redo");
}

/// Ticks until a plugin load has finished, as the window would, for at most about 2 s.
fn wait_for_load(app: &mut App) {
    for _ in 0..400 {
        app.tick();
        if !app.loading {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the load did not finish");
}

#[test]
fn external_plugin_settings_follow_the_live_instance_until_removal() {
    use std::sync::atomic::{AtomicBool, AtomicU8};
    struct External(AtomicU8, AtomicBool);
    impl device::Processor for External {
        fn prepare(&self, _: f64, _: usize) {}
        fn process(&self, _: &mut [f32], _: &mut [f32]) {}
        fn state(&self) -> Vec<u8> {
            vec![self.0.load(Ordering::Relaxed)]
        }
        fn set_state(&self, _: &[u8]) {
            panic!("reset a live plugin")
        }
        fn close_editor(&self) {
            self.1.store(false, Ordering::Relaxed);
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    let mut app = abc();
    app.begin_edits();
    let dev = Arc::new(device::Device {
        path: "/missing.so".into(),
        cid: String::new(),
        name: "Test".into(),
        enabled: AtomicBool::new(true),
        kind: DevKind::Vst2,
        busy_ns: Default::default(),
        invalid: Default::default(),
        imp: Box::new(External(AtomicU8::new(1), AtomicBool::new(true))),
    });
    let plugin = dev.imp.as_any().downcast_ref::<External>().unwrap();
    app.chans[0].s.plugins.push(PluginDesc::builtin(&dev.path, "Test"));
    app.chans[0].live.push(Live::Dev(dev.clone()));
    app.touch_structure();
    app.checkpoint();
    app.chans[0].s.pan = 0.25;
    app.checkpoint();
    plugin.0.store(42, Ordering::Relaxed);
    act(&mut app, Action::Undo);
    assert!(Arc::ptr_eq(&dev, &dev_of(&app, 0)));
    assert!(plugin.1.load(Ordering::Relaxed));
    act(&mut app, Action::Undo);
    assert!(!plugin.1.load(Ordering::Relaxed));
    act(&mut app, Action::Redo);
    assert_eq!(app.chans[0].s.plugins[0].state, "2a");
    // The plugin was not live: Redo loads it on the loader thread.
    assert!(app.loading);
    wait_for_load(&mut app);

    app.chans[0].live[0] = Live::Dev(dev.clone());
    app.checkpoint();
    exec(&mut app, Cmd::DeleteDev(top(0, 0)));
    plugin.0.store(99, Ordering::Relaxed);
    act(&mut app, Action::Undo);
    assert_eq!(app.chans[0].s.plugins[0].state, "63");
}

#[test]
fn shift_keeps_anchor_and_command_toggles_only_in_one_list() {
    let mut a = racks();
    let t = |i| top(0, i);
    exec(&mut a, Cmd::SelectDev(t(1)));
    exec(&mut a, Cmd::ExtendDev(t(3)));
    assert_eq!(a.selection(), Some(Block { first: t(1), count: 3 }));
    exec(&mut a, Cmd::ExtendDev(t(0)));
    assert_eq!(a.selection(), Some(Block { first: t(0), count: 2 }));
    exec(&mut a, Cmd::ToggleSelection(t(3)));
    assert!(a.selected(t(3)) && !a.selected(t(2)));
    assert_eq!(a.devsel, Some(t(0)));
    assert_eq!(a.block_at(t(3)).unwrap().count, 1);
    assert_eq!(a.block_at(t(1)).unwrap().devices(&a).unwrap().len(), 2);
    act(&mut a, Action::Escape);
    assert!(a.selected(t(3)));
    exec(&mut a, Cmd::ToggleSelection(t(3)));
    assert!(!a.selected(t(3)));
    exec(&mut a, Cmd::ToggleSelection(t(0)));
    assert_eq!(a.selection().unwrap().count, 1);
    exec(&mut a, Cmd::ExtendDev(inside(2, 0, 0)));
    assert_eq!(a.devsel, Some(inside(2, 0, 0)));
    assert!(!a.selected(t(2)));
    exec(&mut a, Cmd::ToggleSelection(inside(1, 0, 0)));
    assert_eq!(a.devsel, Some(inside(1, 0, 0)));
    exec(&mut a, Cmd::Select(2));
    assert!(a.selection().is_none());
}

fn plugins(names: &[&str]) -> App {
    let mut a = abc();
    let ch = &mut a.chans[0];
    ch.s.plugins = names
        .iter()
        .map(|name| PluginDesc::builtin(BUILTIN_UTILITY, name))
        .collect();
    ch.live = device::load_chain(&ch.s.plugins, 48000., 128, &mut Vec::new());
    a
}

fn range(app: &mut App, from: DevLoc, to: DevLoc) {
    exec(app, Cmd::SelectDev(from));
    exec(app, Cmd::ExtendDev(to));
}

#[test]
fn copy_cut_and_paste_device_blocks() {
    let mut a = plugins(&["A", "B", "C", "D"]);
    dev_of(&a, 1).imp.params()[0].set(-3.);
    range(&mut a, top(0, 2), top(0, 1));
    exec(&mut a, Cmd::ToggleSelection(top(0, 0)));
    exec(&mut a, Cmd::CopyDev(top(0, 2)));
    assert_eq!(a.status, "Copied 2 devices");
    dev_of(&a, 1).imp.params()[0].set(-8.);
    round_trip(&mut a, |a| {
        act(a, Action::Paste);
        assert_eq!(
            a.selection(),
            Some(Block {
                first: top(0, 3),
                count: 2
            })
        );
        assert_eq!(a.devsel, Some(top(0, 4)));
        assert_eq!(dev_of(a, 3).imp.params()[0].get(), -3.);
        assert_ne!(a.chans[0].s.plugins[1].uid, a.chans[0].s.plugins[3].uid);
        assert!(!Arc::ptr_eq(&dev_of(a, 1), &dev_of(a, 3)));
    });
    assert_eq!(dev_names(&a), ["A", "B", "C", "B", "C", "D"]);
    range(&mut a, top(0, 3), top(0, 4));
    exec(&mut a, Cmd::ToggleSelection(top(0, 0)));
    round_trip(&mut a, |a| exec(a, Cmd::Cut));
    assert_eq!(dev_names(&a), ["A", "B", "C", "D"]);
    exec(&mut a, Cmd::Select(1));
    exec(&mut a, Cmd::Cut);
    act(&mut a, Action::Paste);
    assert_eq!(a.chans[1].s.plugins.len(), 2);
    exec(&mut a, Cmd::CopyDev(top(0, 3)));
    assert_eq!(a.status, "Copied D");
    exec(&mut a, Cmd::PasteDev(top(0, 0)));
    assert_eq!(dev_names(&a), ["A", "D", "B", "C", "D"]);
}

#[test]
fn rack_clipboard_never_nests_racks() {
    let mut a = with_devices();
    exec(&mut a, Cmd::GroupIntoRack(top(0, 0)));
    exec(&mut a, Cmd::CopyDev(top(0, 0)));
    let child = inside(0, 0, 0);
    exec(&mut a, Cmd::PasteDev(child));
    assert_eq!(a.devsel, Some(top(0, 1)));
    assert_ne!(
        desc_at(&a, child).unwrap().uid,
        desc_at(&a, inside(1, 0, 0)).unwrap().uid
    );
    exec(&mut a, Cmd::CopyDev(child));
    exec(&mut a, Cmd::PasteDev(inside(1, 0, 0)));
    assert_eq!(a.devsel, Some(inside(1, 0, 1)));
    assert_eq!(desc_at(&a, inside(1, 0, 1)).unwrap().name, "Utility");
}

#[test]
fn paste_group_remaps_parents_pads_sends_and_leaves_maps_alone() {
    let mut a = nested();
    a.sess.maps.push(map_to(Target::Vol(3), 1));
    a.sel = vec![0, 1, 2];
    act(&mut a, Action::Copy);
    assert_eq!(a.status, "Copied 4 tracks");
    act(&mut a, Action::InsertReturn);
    round_trip(&mut a, |a| act(a, Action::Paste));
    assert_eq!(&names(&a)[5..9], ["G", "N", "x", "y"]);
    assert_eq!(&ids(&a)[5..9], [9, 10, 11, 12]);
    assert_eq!(&parents(&a)[5..9], [0, 9, 10, 9]);
    assert_eq!(a.chans[7].s.sends, [DB_OFF, DB_OFF]);
    assert_eq!(a.sess.maps.len(), 1);
    assert_eq!(a.sel, [5]);
    exec(&mut a, Cmd::Select(4));
    act(&mut a, Action::Copy);
    assert_eq!(a.status, "Copied T");
    exec(&mut a, Cmd::Select(11));
    act(&mut a, Action::Copy);
    assert_eq!(a.status, "Return tracks and Main can't be copied");
    exec(&mut a, Cmd::Select(2));
    act(&mut a, Action::Paste);
    assert_eq!((a.cur, a.chans[3].s.parent, a.chans[3].s.name.as_str()), (3, 2, "T"));
}

#[test]
fn clipboard_never_retargets_a_recycled_sidechain_id() {
    let mut a = with_devices();
    a.chans[0].s.plugins[0].sidechain = Some(2);
    a.chans[0].s.plugins[1].sidechain = Some(0);
    act(&mut a, Action::Copy);
    act(&mut a, Action::Paste);
    assert_eq!(a.chans[1].s.plugins[0].sidechain, Some(2));
    let mut replacement = a.chans[2].s.clone();
    replacement.name = "Unrelated".into();
    a.chans[2] = Channel::new(replacement);
    act(&mut a, Action::Paste);
    assert_eq!(a.chans[2].s.plugins[0].sidechain, None);
    assert_eq!(a.chans[2].s.plugins[1].sidechain, Some(0));
}

#[test]
fn delete_combines_range_and_toggles_once_in_descending_order() {
    let mut a = plugins(&["A", "B", "C", "D", "E", "F"]);
    range(&mut a, top(0, 1), top(0, 3));
    for i in [2, 0, 5] {
        exec(&mut a, Cmd::ToggleSelection(top(0, i)));
    }
    round_trip(&mut a, |a| act(a, Action::Delete));
    assert_eq!(dev_names(&a), ["E"]);
    assert_eq!(a.devsel, None);
}

#[test]
fn repeated_strip_paste_gets_fresh_ids_devices_and_group_membership() {
    let mut a = with_devices();
    // An empty clipboard and stale locations do nothing.
    act(&mut a, Action::Paste);
    exec(&mut a, Cmd::CopyDev(top(0, 9)));
    exec(&mut a, Cmd::PasteDev(top(7, 0)));
    a.devsel = Some(top(0, 9));
    act(&mut a, Action::Copy);
    assert_eq!(a.chans.len(), 6);
    a.devsel = None;
    a.chans[0].s.win = 77;
    act(&mut a, Action::Copy);
    assert_eq!(a.status, "Copied A");
    act(&mut a, Action::Paste);
    act(&mut a, Action::Paste);
    assert_eq!(names(&a)[..5], ["A", "A", "A", "B", "C"]);
    assert_eq!(ids(&a)[..3], [1, 7, 8]);
    assert_eq!(a.chans[..3].iter().map(|ch| ch.s.win).collect::<Vec<_>>(), [77, 0, 0]);
    let uids: std::collections::HashSet<u64> = a.chans[..3]
        .iter()
        .flat_map(|ch| ch.s.plugins.iter().map(|p| p.uid))
        .collect();
    assert_eq!(uids.len(), 6);
    let first = match &a.chans[1].live[0] {
        Live::Dev(d) => d.clone(),
        _ => panic!("pasted device not loaded"),
    };
    assert!(!Arc::ptr_eq(&first, &dev_of(&a, 0)));

    // A group pasted after a member of another group lands inside that group, its own
    // member follows the new group id.
    let mut n = nested();
    n.sel = vec![1];
    n.cur = 1;
    act(&mut n, Action::Copy);
    assert_eq!(n.status, "Copied 2 tracks");
    exec(&mut n, Cmd::Select(3));
    round_trip(&mut n, |n| act(n, Action::Paste));
    assert_eq!(names(&n)[..6], ["G", "N", "x", "y", "N", "x"]);
    assert_eq!(parents(&n)[4..6], [1, 8]);
    assert_eq!((n.cur, n.sel.as_slice()), (4, &[4][..]));
}

fn util(name: &str) -> PluginDesc {
    PluginDesc::builtin(BUILTIN_UTILITY, name)
}

fn selected_names(app: &App) -> Vec<&str> {
    let list = &app.chans[0].s.plugins;
    (0..list.len())
        .filter(|&i| app.selected(top(0, i)))
        .map(|i| list[i].name.as_str())
        .collect()
}

#[test]
fn a_range_names_the_same_devices_after_an_edit_beside_it() {
    // Focus at the lower end: the "x" on a device inside the range.
    let mut a = plugins(&["A", "B", "C", "D", "E"]);
    range(&mut a, top(0, 2), top(0, 0));
    exec(&mut a, Cmd::DeleteDev(top(0, 1)));
    assert_eq!(selected_names(&a), ["A", "C"]);
    act(&mut a, Action::Delete);
    assert_eq!(dev_names(&a), ["D", "E"]);
    // Focus at the upper end: the edit moves the focus, and the range follows it.
    let mut a = plugins(&["A", "B", "C", "D", "E"]);
    range(&mut a, top(0, 0), top(0, 2));
    exec(&mut a, Cmd::DeleteDev(top(0, 1)));
    assert_eq!(selected_names(&a), ["A", "C"]);
    // A browser drop at a gap inside the range is not selected, and the range keeps its end.
    let mut a = plugins(&["A", "B", "C", "D"]);
    range(&mut a, top(0, 2), top(0, 0));
    exec(&mut a, Cmd::DropPlugins(top(0, 1), vec![util("New")]));
    assert_eq!(dev_names(&a), ["A", "New", "B", "C", "D"]);
    assert!(a.selected(top(0, 3)), "C is still selected");
    assert!(!a.selected(top(0, 4)), "D was never selected");
    // A deleted far end leaves the focus alone.
    let mut a = plugins(&["A", "B", "C"]);
    range(&mut a, top(0, 0), top(0, 2));
    exec(&mut a, Cmd::DeleteDev(top(0, 0)));
    assert_eq!(selected_names(&a), ["C"]);
}

#[test]
fn range_moves_one_place_and_stays_selected() {
    let mut a = plugins(&["A", "B", "C", "D", "E"]);
    let b = dev_of(&a, 1);
    range(&mut a, top(0, 1), top(0, 2));
    exec(&mut a, Cmd::ToggleSelection(top(0, 4)));
    round_trip(&mut a, |a| {
        act_p(a, Action::Move, 1);
        assert_eq!(
            a.selection(),
            Some(Block {
                first: top(0, 2),
                count: 2
            })
        );
        assert!(!a.selected(top(0, 4)), "Move clears the Ctrl set");
    });
    assert_eq!(dev_names(&a), ["A", "D", "B", "C", "E"]);
    range(&mut a, top(0, 2), top(0, 3));
    assert!(Arc::ptr_eq(&b, &dev_of(&a, 2)));
    exec(&mut a, Cmd::MoveDev(top(0, 3), -1));
    exec(&mut a, Cmd::MoveDev(top(0, 2), -1));
    assert_eq!(dev_names(&a), ["B", "C", "A", "D", "E"]);
    assert_eq!(
        a.selection(),
        Some(Block {
            first: top(0, 0),
            count: 2
        })
    );
    // At an end nothing happens; a device outside the range moves alone.
    act_p(&mut a, Action::Move, -1);
    assert_eq!(dev_names(&a), ["B", "C", "A", "D", "E"]);
    exec(&mut a, Cmd::MoveDev(top(0, 4), -1));
    assert_eq!(dev_names(&a), ["B", "C", "A", "E", "D"]);
    assert_eq!(
        a.selection(),
        Some(Block {
            first: top(0, 0),
            count: 2
        })
    );
}

fn act_p(app: &mut App, a: Action, p: i32) {
    exec(app, Cmd::Action(a, p));
}

#[test]
fn range_duplicate_selects_the_copies() {
    let mut a = plugins(&["A", "B", "C", "D"]);
    dev_of(&a, 2).imp.params()[0].set(-5.);
    range(&mut a, top(0, 1), top(0, 2));
    round_trip(&mut a, |a| {
        act(a, Action::Duplicate);
        assert_eq!(a.devsel, Some(top(0, 4)));
        assert_eq!(
            a.selection(),
            Some(Block {
                first: top(0, 3),
                count: 2
            })
        );
    });
    assert_eq!(dev_names(&a), ["A", "B", "C", "B", "C", "D"]);
    assert_eq!(dev_of(&a, 4).imp.params()[0].get(), -5.);
    assert!(!Arc::ptr_eq(&dev_of(&a, 2), &dev_of(&a, 4)));
    let uids: std::collections::HashSet<_> = a.chans[0].s.plugins.iter().map(|p| p.uid).collect();
    assert_eq!(uids.len(), 6);
}

#[test]
fn range_groups_into_one_rack_and_refuses_racks() {
    let mut a = plugins(&["A", "B", "C", "D"]);
    let c = dev_of(&a, 2);
    a.sess.maps = vec![map_to(Target::DevOn(1, 1), 1), map_to(Target::DevOn(1, 3), 2)];
    range(&mut a, top(0, 1), top(0, 2));
    round_trip(&mut a, |a| {
        act(a, Action::Group);
        assert_eq!(
            a.selection(),
            Some(Block {
                first: top(0, 1),
                count: 1
            })
        );
    });
    assert_eq!(dev_names(&a), ["A", "Audio Effect Rack", "D"]);
    let chain = &a.chans[0].s.plugins[1].chains.as_ref().unwrap()[0];
    assert_eq!((chain.name.as_str(), chain.vol, chain.active), ("Chain 1", 0.0, true));
    assert_eq!(
        chain.plugins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["B", "C"]
    );
    match &a.chans[0].live[1] {
        Live::Rack(lc) => assert!(Arc::ptr_eq(lc[0][1].as_ref().unwrap(), &c)),
        _ => panic!("not a rack"),
    }
    assert_eq!(
        a.selection(),
        Some(Block {
            first: top(0, 1),
            count: 1
        })
    );
    // The map of a grouped device goes, the one of D follows it.
    assert_eq!(a.sess.maps.len(), 1);
    assert_eq!(a.sess.maps[0].target, Target::DevOn(1, 2));
    // A range that holds a rack is refused, from the keyboard and from the context menu.
    range(&mut a, top(0, 0), top(0, 1));
    let before = dev_names(&a).join(",");
    act(&mut a, Action::Group);
    assert_eq!(a.status, NO_NESTED_RACK);
    exec(&mut a, Cmd::GroupIntoRack(top(0, 0)));
    assert_eq!(dev_names(&a).join(","), before);
    // The context menu on a device outside the range groups that device alone.
    exec(&mut a, Cmd::GroupIntoRack(top(0, 2)));
    assert_eq!(dev_names(&a), ["A", "Audio Effect Rack", "Audio Effect Rack"]);
}

#[test]
fn context_delete_takes_the_range_and_x_one_device() {
    let mut a = plugins(&["A", "B", "C", "D", "E"]);
    range(&mut a, top(0, 1), top(0, 2));
    exec(&mut a, Cmd::ToggleSelection(top(0, 4)));
    round_trip(&mut a, |a| exec(a, Cmd::DeleteBlock(top(0, 2))));
    assert_eq!(dev_names(&a), ["A", "D", "E"], "the Ctrl set is only for Del");
    assert_eq!(a.devsel, None);
    range(&mut a, top(0, 1), top(0, 2));
    exec(&mut a, Cmd::DeleteBlock(top(0, 0)));
    assert_eq!(dev_names(&a), ["D", "E"]);
    exec(&mut a, Cmd::DeleteDev(top(0, 1)));
    assert_eq!(dev_names(&a), ["D"]);
}

#[test]
fn ctrl_set_follows_its_devices_through_index_shifts() {
    let mut a = plugins(&["A", "B", "C"]);
    exec(&mut a, Cmd::SelectDev(top(0, 0)));
    exec(&mut a, Cmd::ToggleSelection(top(0, 2)));
    exec(
        &mut a,
        Cmd::InsertDev(
            BrowserTarget { strip: 0, chain: None },
            PluginDesc::builtin(BUILTIN_UTILITY, "New"),
        ),
    );
    exec(&mut a, Cmd::DeleteDev(top(0, 1)));
    assert_eq!(dev_names(&a), ["A", "C", "New"]);
    assert!(a.selected(top(0, 1)) && !a.selected(top(0, 2)));
    act(&mut a, Action::Delete);
    assert_eq!(dev_names(&a), ["New"]);
}

#[test]
fn dragging_a_range_moves_it_in_order_into_and_out_of_racks() {
    let mut a = plugins(&["A", "B", "C", "D", "E"]);
    range(&mut a, top(0, 1), top(0, 2));
    // Gaps inside the range or at its ends change nothing.
    for gap in 1..=3 {
        exec(
            &mut a,
            Cmd::MoveDevTo {
                from: top(0, 1),
                to: top(0, gap),
            },
        );
    }
    assert_eq!(dev_names(&a), ["A", "B", "C", "D", "E"]);
    round_trip(&mut a, |a| {
        exec(
            a,
            Cmd::MoveDevTo {
                from: top(0, 2),
                to: top(0, 5),
            },
        );
        assert_eq!(
            a.selection(),
            Some(Block {
                first: top(0, 3),
                count: 2
            })
        );
    });
    assert_eq!(dev_names(&a), ["A", "D", "E", "B", "C"]);
    range(&mut a, top(0, 3), top(0, 4));
    exec(
        &mut a,
        Cmd::MoveDevTo {
            from: top(0, 3),
            to: top(0, 0),
        },
    );
    assert_eq!(dev_names(&a), ["B", "C", "A", "D", "E"]);
    assert_eq!(
        a.selection(),
        Some(Block {
            first: top(0, 0),
            count: 2
        })
    );

    // Into the chain of a rack, after its device.
    exec(&mut a, Cmd::GroupIntoRack(top(0, 4)));
    range(&mut a, top(0, 0), top(0, 1));
    let b = dev_of(&a, 0);
    round_trip(&mut a, |a| {
        exec(
            a,
            Cmd::MoveDevTo {
                from: top(0, 0),
                to: inside(4, 0, 1),
            },
        );
        assert_eq!(
            a.selection(),
            Some(Block {
                first: inside(2, 0, 1),
                count: 2
            })
        );
    });
    assert_eq!(dev_names(&a), ["A", "D", "Audio Effect Rack"]);
    let chain = |a: &App| -> Vec<String> {
        a.chans[0].s.plugins[2].chains.as_ref().unwrap()[0]
            .plugins
            .iter()
            .map(|p| p.name.clone())
            .collect()
    };
    assert_eq!(chain(&a), ["E", "B", "C"]);
    assert!(Arc::ptr_eq(&b, &live_dev(&a, inside(2, 0, 1)).unwrap()));
    range(&mut a, inside(2, 0, 1), inside(2, 0, 2));

    // Out to the top level again; when the last device leaves, the rack goes.
    exec(
        &mut a,
        Cmd::MoveDevTo {
            from: inside(2, 0, 2),
            to: top(0, 0),
        },
    );
    assert_eq!(dev_names(&a), ["B", "C", "A", "D", "Audio Effect Rack"]);
    assert_eq!(chain_at(&a, 4), ["E"]);
    range(&mut a, top(0, 0), top(0, 1));
    exec(&mut a, Cmd::ToggleSelection(top(0, 3)));
    exec(&mut a, Cmd::SelectDev(inside(4, 0, 0)));
    exec(
        &mut a,
        Cmd::MoveDevTo {
            from: inside(4, 0, 0),
            to: top(0, 0),
        },
    );
    assert_eq!(dev_names(&a), ["E", "B", "C", "A", "D"]);
    assert_eq!(
        a.selection(),
        Some(Block {
            first: top(0, 0),
            count: 1
        })
    );

    // A range with a rack never enters a chain; nothing moves.
    exec(&mut a, Cmd::GroupIntoRack(top(0, 4)));
    range(&mut a, top(0, 3), top(0, 4));
    exec(
        &mut a,
        Cmd::MoveDevTo {
            from: top(0, 3),
            to: inside(4, 0, 0),
        },
    );
    assert_eq!(dev_names(&a), ["E", "B", "C", "A", "Audio Effect Rack"]);
}

fn chain_at(a: &App, rack: usize) -> Vec<String> {
    a.chans[0].s.plugins[rack].chains.as_ref().unwrap()[0]
        .plugins
        .iter()
        .map(|p| p.name.clone())
        .collect()
}

#[test]
fn range_edits_with_stale_or_empty_locations_do_nothing() {
    let mut a = abc();
    let far = DevLoc {
        strip: 99,
        dev: 3,
        chain: Some((2, 7)),
    };
    for cmd in [
        Cmd::DeleteBlock(top(0, 0)),
        Cmd::MoveDev(top(0, 0), 1),
        Cmd::DuplicateDev(top(0, 0)),
        Cmd::GroupIntoRack(top(0, 0)),
        Cmd::MoveDevTo {
            from: top(0, 0),
            to: top(0, 1),
        },
        Cmd::DeleteBlock(far),
        Cmd::MoveDev(far, -1),
        Cmd::DuplicateDev(far),
        Cmd::GroupIntoRack(far),
        Cmd::MoveDevTo { from: far, to: far },
        Cmd::ExtendDev(far),
        Cmd::ToggleSelection(far),
        Cmd::CopyDev(far),
        Cmd::PasteDev(far),
        Cmd::Cut,
    ] {
        exec(&mut a, cmd);
    }
    // A focus left on a device that no longer exists resolves to no range.
    for action in [
        Action::Move,
        Action::Duplicate,
        Action::Group,
        Action::Delete,
        Action::Copy,
    ] {
        a.devsel = Some(top(0, 4));
        act(&mut a, action);
    }
    assert_eq!(a.chans.len(), 6);
    assert!(a.chans.iter().all(|ch| ch.s.plugins.is_empty()));
    assert!(a.status.is_empty());
}

/// A hosted plugin stand-in whose whole state is one byte.
struct OneByte(std::sync::atomic::AtomicU8);

impl device::Processor for OneByte {
    fn prepare(&self, _: f64, _: usize) {}
    fn process(&self, _: &mut [f32], _: &mut [f32]) {}
    fn state(&self) -> Vec<u8> {
        vec![self.0.load(Ordering::Relaxed)]
    }
    fn set_state(&self, _: &[u8]) {}
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// A stand-in for a plugin at `path` that is live now but cannot be loaded again.
fn fake_plugin(path: &str, byte: u8) -> DeviceRef {
    Arc::new(device::Device {
        path: path.into(),
        cid: String::new(),
        name: path.into(),
        enabled: std::sync::atomic::AtomicBool::new(true),
        kind: DevKind::Clap,
        busy_ns: Default::default(),
        invalid: Default::default(),
        imp: Box::new(OneByte(std::sync::atomic::AtomicU8::new(byte))),
    })
}

// Looks for a real plugin file, which goes through the plugin thread: on macOS that is the
// main thread, which a test never runs.
#[cfg(target_os = "linux")]
#[test]
fn undo_loads_plugins_on_the_loader_thread() {
    let mut a = abc();
    let mut rack = PluginDesc::rack();
    rack.chains.as_mut().unwrap()[0]
        .plugins
        .push(PluginDesc::builtin("/missing/b.clap", "b"));
    a.chans[0].s.plugins = vec![PluginDesc::builtin("/missing/a.clap", "a"), rack, util("U")];
    let utility = device::load(&util("U"), 48000., 128).unwrap();
    a.chans[0].live = vec![
        Live::Dev(fake_plugin("/missing/a.clap", 1)),
        Live::Rack(vec![vec![Some(fake_plugin("/missing/b.clap", 2))]]),
        Live::Dev(utility),
    ];
    a.touch_structure();
    a.checkpoint();
    exec(&mut a, Cmd::DeleteStrip(0));
    a.flush_engine();
    a.checkpoint();
    act(&mut a, Action::Undo);
    // Nothing was loaded inside the Undo call: the loader thread does it behind the overlay.
    assert!(a.loading);
    assert_eq!(dev_names(&a), ["a", "Audio Effect Rack", "U"]);
    assert!(matches!(&a.chans[0].live[..], [Live::Unloaded, Live::Rack(r), Live::Unloaded] if r[0][0].is_none()));
    wait_for_load(&mut a);
    assert!(matches!(&a.chans[0].live[..], [Live::Missing(_), Live::Rack(r), Live::Dev(_)] if r[0][0].is_none()));
    assert_eq!(a.status, "Undone, could not load: a, b");
    assert!(a.missing_plugins.contains("/missing/b.clap"));
    // The load's own checkpoint records nothing: Redo is still there.
    act(&mut a, Action::Redo);
    assert_eq!(a.chans[0].s.name, "B");
}

#[test]
fn undo_of_built_ins_alone_loads_at_once() {
    let mut a = plugins(&["A", "B", "C", "D"]);
    a.checkpoint();
    exec(&mut a, Cmd::DeleteStrip(0));
    a.flush_engine();
    a.checkpoint();
    act(&mut a, Action::Undo);
    assert!(!a.loading);
    assert!(a.chans[0].live.iter().all(|l| matches!(l, Live::Dev(_))));
}

/// A plugin whose state call waits until `open` is set.
#[cfg(target_os = "linux")]
struct Gated {
    byte: u8,
    open: Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(target_os = "linux")]
impl device::Processor for Gated {
    fn prepare(&self, _: f64, _: usize) {}
    fn process(&self, _: &mut [f32], _: &mut [f32]) {}
    fn state(&self) -> Vec<u8> {
        while !self.open.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        vec![self.byte]
    }
    fn set_state(&self, _: &[u8]) {}
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Deleting a plugin reads its state for Undo, and a plugin that never answers must not hold
/// the window: neither the checkpoint after the delete nor the Undo waits for it for long.
#[cfg(target_os = "linux")]
#[test]
fn a_removed_plugin_state_is_read_off_the_ui_thread() {
    use std::time::{Duration, Instant};
    let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gated = |byte| {
        Arc::new(device::Device {
            path: "/missing/fx.clap".into(),
            cid: String::new(),
            name: "Fx".into(),
            enabled: std::sync::atomic::AtomicBool::new(true),
            kind: DevKind::Clap,
            busy_ns: Default::default(),
            invalid: Default::default(),
            imp: Box::new(Gated {
                byte,
                open: open.clone(),
            }),
        })
    };
    for answers in [true, false] {
        let mut a = abc();
        let mut desc = PluginDesc::builtin("/missing/fx.clap", "Fx");
        desc.state = "01".into();
        a.chans[0].s.plugins = vec![desc];
        a.chans[0].live = vec![Live::Dev(gated(9))];
        a.touch_structure();
        a.checkpoint();
        exec(&mut a, Cmd::DeleteDev(top(0, 0)));
        let t = Instant::now();
        a.checkpoint();
        assert!(
            t.elapsed() < Duration::from_millis(200),
            "the checkpoint waited for the plugin"
        );
        if answers {
            // A slow plugin: it answers after the checkpoint, before the Undo needs it.
            open.store(true, Ordering::Relaxed);
        }
        let t = Instant::now();
        act(&mut a, Action::Undo);
        assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
        let expected = if answers { "09" } else { "01" };
        assert_eq!(a.chans[0].s.plugins[0].state, expected, "answers: {answers}");
        open.store(false, Ordering::Relaxed);
        wait_for_load(&mut a);
    }
    open.store(true, Ordering::Relaxed);
}

// Looks for a real plugin file, which goes through the plugin thread: on macOS that is the
// main thread, which a test never runs.
#[cfg(target_os = "linux")]
#[test]
fn clipboard_and_undo_carry_vst2_vst3_and_clap_state_alike() {
    for (kind, path) in [
        (DevKind::Vst2, "/missing/fx.so"),
        (DevKind::Vst3, "/missing/fx.vst3"),
        (DevKind::Clap, "/missing/fx.clap"),
    ] {
        let mut app = abc();
        app.begin_edits();
        let dev = Arc::new(device::Device {
            path: path.into(),
            cid: String::new(),
            name: "Fx".into(),
            enabled: std::sync::atomic::AtomicBool::new(true),
            kind,
            busy_ns: Default::default(),
            invalid: Default::default(),
            imp: Box::new(OneByte(std::sync::atomic::AtomicU8::new(7))),
        });
        let byte = |d: &DeviceRef, v: u8| {
            d.imp
                .as_any()
                .downcast_ref::<OneByte>()
                .unwrap()
                .0
                .store(v, Ordering::Relaxed)
        };
        app.chans[0].s.plugins.push(PluginDesc::builtin(path, "Fx"));
        app.chans[0].live.push(Live::Dev(dev.clone()));
        app.touch_structure();
        app.checkpoint();
        exec(&mut app, Cmd::CopyDev(top(0, 0)));
        assert_eq!(app.status, "Copied Fx");
        byte(&dev, 8);
        exec(&mut app, Cmd::Select(1));
        act(&mut app, Action::Paste);
        assert_eq!(app.chans[1].s.plugins[0].state, "07", "{kind:?}: the state at Copy");
        // The pasted plugin is looked for on the loader thread (and is not found).
        assert!(app.loading);
        wait_for_load(&mut app);
        byte(&dev, 9);
        app.checkpoint();
        exec(&mut app, Cmd::DeleteDev(top(0, 0)));
        app.checkpoint();
        act(&mut app, Action::Undo);
        assert_eq!(app.chans[0].s.plugins[0].state, "09", "{kind:?}: the state at Delete");
    }
}

#[test]
fn undo_leaves_a_missing_plugin_missing() {
    let mut a = abc();
    a.chans[0].s.plugins = vec![PluginDesc::builtin("/missing/a.clap", "a")];
    a.chans[0].live = vec![Live::Missing("not found".into())];
    a.missing_plugins.insert("/missing/a.clap".into());
    a.touch_structure();
    a.checkpoint();
    let vol = a.chans[0].s.vol;
    a.chans[0].s.vol = vol - 3.;
    a.touch();
    a.checkpoint();
    act(&mut a, Action::Undo);
    assert_eq!(a.chans[0].s.vol, vol);
    // Undoing a fader move must not look for the plugin again, behind the overlay.
    assert!(!a.loading);
    assert!(a.missing_plugins.contains("/missing/a.clap"));
    assert_eq!(a.status, "Undone (Ctrl+Y to redo)");
}

#[test]
fn a_drop_with_several_failures_counts_them_and_names_the_first() {
    let bad = |name: &str| PluginDesc::builtin(&format!("builtin:{name}"), name);
    let mut a = plugins(&["A"]);
    let drop = vec![bad("w"), util("New"), bad("x"), bad("y"), bad("z")];
    exec(&mut a, Cmd::DropPlugins(top(0, 1), drop));
    assert_eq!(dev_names(&a), ["A", "New"]);
    assert_eq!(a.status, "Could not load 4 plugins: w, x, y and 1 more");
    let mut a = plugins(&["A"]);
    exec(&mut a, Cmd::DropPlugins(top(0, 1), vec![bad("w"), bad("x")]));
    assert_eq!(a.status, "Could not load 2 plugins: w, x");
    // One failure keeps the loader's own message.
    let mut a = plugins(&["A"]);
    exec(&mut a, Cmd::DropPlugins(top(0, 1), vec![bad("w"), util("New")]));
    let one = a.status.clone();
    assert!(!one.is_empty() && !one.contains("plugins"), "{one}");
}

// ---- no plugin load on the UI thread ----------------------------------------------------------

mod background_loads {
    use super::*;
    use crate::device::slow;
    use std::time::{Duration, Instant};

    /// Well under `slow::LIMIT`: a load on the calling thread would wait the whole limit.
    const AT_ONCE: Duration = Duration::from_millis(1000);

    /// Runs `f` and checks it came back at once, with the loader overlay up.
    pub(super) fn at_once(app: &mut App, f: impl FnOnce(&mut App)) {
        let t = Instant::now();
        f(app);
        app.flush_engine();
        assert!(
            t.elapsed() < AT_ONCE,
            "the call waited {:?} for the plugin",
            t.elapsed()
        );
        assert!(app.loading, "no overlay");
    }

    /// Ticks until the loader thread has begun the load of `key` (it waits for the hold).
    pub(super) fn started(app: &mut App, key: &str) {
        for _ in 0..200 {
            app.tick();
            if slow::started(key) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the load of {key} did not start");
    }

    pub(super) fn slow_desc(key: &str) -> PluginDesc {
        PluginDesc::builtin(&slow::path(key), key)
    }

    /// A plugin switched on (device, rack chain, strip) is loaded on the loader thread.
    #[test]
    fn switching_a_plugin_on_loads_it_off_the_ui_thread() {
        let key = "switch-on";
        let hold = slow::hold(key);
        let mut a = abc();
        let mut desc = slow_desc(key);
        desc.enabled = false;
        a.chans[0].s.plugins = vec![desc];
        a.chans[0].live = vec![Live::Unloaded];
        at_once(&mut a, |a| exec(a, Cmd::ToggleDev(top(0, 0))));
        assert!(matches!(a.chans[0].live[0], Live::Unloaded));
        started(&mut a, key);
        assert!(a.loading);
        drop(hold);
        wait_for_load(&mut a);
        assert!(matches!(&a.chans[0].live[0], Live::Dev(d) if d.name == key));

        // A strip switched on, with the plugin inside a rack chain.
        let key = "strip-on";
        let hold = slow::hold(key);
        let mut a = abc();
        let mut rack = PluginDesc::rack();
        rack.chains.as_mut().unwrap()[0].plugins.push(slow_desc(key));
        a.chans[1].s.plugins = vec![rack];
        a.chans[1].s.active = false;
        a.chans[1].live = vec![Live::Rack(vec![vec![None]])];
        at_once(&mut a, |a| {
            a.chans[1].s.active = true;
            a.touch_structure();
        });
        started(&mut a, key);
        drop(hold);
        wait_for_load(&mut a);
        assert!(matches!(&a.chans[1].live[0], Live::Rack(r) if r[0][0].is_some()));
    }

    /// Undo of the deletion of a plugin that had failed to load: it comes back missing at
    /// once, and is not looked for again (on any thread).
    #[test]
    fn undo_of_a_plugin_that_failed_before_does_not_load_it_again() {
        let key = "failed-before";
        let _hold = slow::hold(key);
        let mut a = abc();
        a.chans[0].s.plugins = vec![slow_desc(key), util("U")];
        a.chans[0].live = vec![
            Live::Missing("Not a plugin".into()),
            Live::Dev(device::load(&util("U"), 48000., 128).unwrap()),
        ];
        a.missing_plugins.insert(slow::path(key));
        a.touch_structure();
        a.checkpoint();
        exec(&mut a, Cmd::DeleteDev(top(0, 0)));
        a.flush_engine();
        a.checkpoint();
        let t = Instant::now();
        act(&mut a, Action::Undo);
        a.tick();
        assert!(
            t.elapsed() < AT_ONCE,
            "the Undo waited {:?} for the plugin",
            t.elapsed()
        );
        assert_eq!(dev_names(&a), [key, "U"]);
        assert!(matches!(a.chans[0].live[0], Live::Missing(_)));
        assert!(!a.loading);
        assert!(!slow::started(key));
        assert_eq!(a.status, "Undone (Ctrl+Y to redo)");
    }

    /// Undo of the deletion of a slow plugin that loads: the Undo returns at once, the overlay
    /// stays up while the loader thread loads it.
    #[test]
    fn undo_of_a_slow_plugin_loads_it_behind_the_overlay() {
        let key = "undo-slow";
        let hold = slow::hold(key);
        let mut a = abc();
        a.chans[0].s.plugins = vec![slow_desc(key)];
        a.chans[0].live = vec![Live::Dev(fake_plugin(&slow::path(key), 3))];
        a.touch_structure();
        a.checkpoint();
        exec(&mut a, Cmd::DeleteDev(top(0, 0)));
        a.flush_engine();
        a.checkpoint();
        at_once(&mut a, |a| act(a, Action::Undo));
        started(&mut a, key);
        assert!(matches!(a.chans[0].live[0], Live::Unloaded));
        drop(hold);
        wait_for_load(&mut a);
        assert!(matches!(&a.chans[0].live[0], Live::Dev(d) if d.name == key));
        assert_eq!(a.status, "Undone (Ctrl+Y to redo)");
    }

    /// A plugin chosen in the browser (or dropped) is inserted once the loader thread has
    /// loaded it; one that fails is left out with its message.
    #[test]
    fn inserting_a_plugin_loads_it_off_the_ui_thread() {
        let key = "insert";
        let hold = slow::hold(key);
        let mut a = plugins(&["A"]);
        let target = BrowserTarget { strip: 0, chain: None };
        at_once(&mut a, |a| exec(a, Cmd::InsertDev(target, slow_desc(key))));
        started(&mut a, key);
        assert_eq!(dev_names(&a), ["A"], "inserted before it was loaded");
        drop(hold);
        wait_for_load(&mut a);
        assert_eq!(dev_names(&a), ["A", key]);
        assert!(matches!(&a.chans[0].live[1], Live::Dev(d) if d.name == key));
        // The insertion is one undo step.
        act(&mut a, Action::Undo);
        assert_eq!(dev_names(&a), ["A"]);

        let key = "insert-fail";
        let hold = slow::hold(key);
        let mut a = plugins(&["A"]);
        let drop_at = Cmd::DropPlugins(top(0, 0), vec![util("New"), slow_desc(key)]);
        at_once(&mut a, |a| exec(a, drop_at));
        started(&mut a, key);
        drop(hold);
        wait_for_load(&mut a);
        assert_eq!(dev_names(&a), ["New", "A"]);
        assert_eq!(a.status, "Not a plugin");
    }

    #[test]
    fn pasting_a_plugin_loads_it_off_the_ui_thread() {
        let key = "paste";
        let hold = slow::hold(key);
        let mut a = abc();
        a.chans[0].s.plugins = vec![slow_desc(key)];
        a.chans[0].live = vec![Live::Dev(fake_plugin(&slow::path(key), 1))];
        exec(&mut a, Cmd::CopyDev(top(0, 0)));
        exec(&mut a, Cmd::Select(1));
        at_once(&mut a, |a| act(a, Action::Paste));
        assert_eq!(a.chans[1].s.plugins.len(), 1);
        assert!(matches!(a.chans[1].live[0], Live::Unloaded));
        started(&mut a, key);
        drop(hold);
        wait_for_load(&mut a);
        assert!(matches!(&a.chans[1].live[0], Live::Dev(d) if d.name == key));
    }

    #[test]
    fn duplicating_a_plugin_loads_it_off_the_ui_thread() {
        // A device block.
        let key = "duplicate-device";
        let hold = slow::hold(key);
        let mut a = abc();
        a.chans[0].s.plugins = vec![slow_desc(key)];
        a.chans[0].live = vec![Live::Dev(fake_plugin(&slow::path(key), 1))];
        at_once(&mut a, |a| exec(a, Cmd::DuplicateDev(top(0, 0))));
        assert_eq!(dev_names(&a), [key, key]);
        started(&mut a, key);
        drop(hold);
        wait_for_load(&mut a);
        assert!(matches!(&a.chans[0].live[1], Live::Dev(d) if d.name == key));

        // A strip.
        let key = "duplicate-strip";
        let hold = slow::hold(key);
        let mut a = abc();
        a.chans[0].s.plugins = vec![slow_desc(key)];
        a.chans[0].live = vec![Live::Dev(fake_plugin(&slow::path(key), 1))];
        exec(&mut a, Cmd::Select(0));
        at_once(&mut a, |a| act(a, Action::Duplicate));
        assert_eq!(a.chans[1].s.name, "A");
        started(&mut a, key);
        drop(hold);
        wait_for_load(&mut a);
        assert!(matches!(&a.chans[1].live[0], Live::Dev(d) if d.name == key));
    }

    /// A saved rack (from a file or the browser): its built-ins at once, its plugins on the
    /// loader thread, and the status names what is missing once that is known.
    #[test]
    fn a_rack_with_a_plugin_loads_it_off_the_ui_thread() {
        let key = "rack";
        let fail = "rack-fail";
        let (h1, h2) = (slow::hold(key), slow::hold(fail));
        let dir = std::env::temp_dir().join(format!("bubbleton-slow-rack-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Slow.bubbletonrack");
        let mut rack = PluginDesc::rack();
        rack.name = "Slow".into();
        rack.chains.as_mut().unwrap()[0].plugins = vec![util("U"), slow_desc(key), slow_desc(fail)];
        std::fs::write(&path, serde_json::to_vec(&rack).unwrap()).unwrap();
        let mut a = abc();
        at_once(&mut a, |a| exec(a, Cmd::LoadRack(0, path.clone())));
        assert!(matches!(&a.chans[0].live[0], Live::Rack(r) if r[0][0].is_some() && r[0][1].is_none()));
        started(&mut a, key);
        drop((h1, h2));
        wait_for_load(&mut a);
        assert!(matches!(&a.chans[0].live[0], Live::Rack(r) if r[0][1].is_some() && r[0][2].is_none()));
        assert_eq!(
            a.status,
            "Loaded rack 'Slow'. Not installed on this PC: rack-fail: Not a plugin"
        );
        assert!(a.missing_plugins.contains(&slow::path(fail)));
        let _ = std::fs::remove_dir_all(&dir);

        // The same rack chosen in the browser.
        let key = "browser-rack";
        let hold = slow::hold(key);
        rack.chains.as_mut().unwrap()[0].plugins = vec![slow_desc(key)];
        let mut a = abc();
        let target = BrowserTarget { strip: 0, chain: None };
        at_once(&mut a, |a| exec(a, Cmd::InsertDev(target, rack)));
        started(&mut a, key);
        drop(hold);
        wait_for_load(&mut a);
        assert!(matches!(&a.chans[0].live[0], Live::Rack(r) if r[0][0].is_some()));
    }
}
