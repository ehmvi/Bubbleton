//! Everything that changes the strip list, the selection or a device chain.
//! Specs: `strip-ops` (strips, selection, ids), `ui-devices` section
//! 2.10 (devices), `ui-main` sections 2.3 and 2.11 (actions, insert).
//!
//! Strips are moved as whole [`Channel`]s, so live devices and meters follow their strip.
//! Every structural change ends with `App::touch_structure`, every parameter change with
//! `App::touch`. Out-of-range indices do nothing.
use super::{Action, App, BrowserTarget, Channel, Cmd, DevLoc, dialogs};
use crate::device::{self, DevKind, DeviceRef, Live};
use crate::model::{self, ChainDesc, Kind, PluginDesc, Strip, Target};

mod clipboard;
pub(super) use clipboard::Clipboard;
mod selection;
pub(super) use selection::{Block, Selection};

/// Width of one strip slot in the mixer, used by drag-and-drop (strip-ops 2.12).
pub const STRIP_PITCH: f32 = 75.0;

/// Runs and empties `app.cmds`, in order.
pub fn run(app: &mut App) {
    let cmds = std::mem::take(&mut app.cmds);
    for c in cmds {
        exec(app, c);
    }
}

/// Runs one command.
///
/// `Cmd::Select(i)` is a plain click; clicks with Shift or Ctrl go through [`select`].
/// `Cmd::DragDrop(i, x)` takes `x` as the target strip index `t` of strip-ops 2.12 (rounded
/// down), already computed from the pointer by [`mixer_slot`].
pub fn exec(app: &mut App, cmd: Cmd) {
    app.begin_edits();
    let ids_before = strip_ids(app);
    match cmd {
        Cmd::Action(a, p) => action(app, a, p),
        Cmd::Select(i) => select(app, i, false, false),
        Cmd::CommitRename(i) => commit_rename(app, i),
        Cmd::DeleteStrip(i) => delete_strip(app, i),
        Cmd::SetColour(i, c) => {
            if let Some(ch) = app.chans.get_mut(i) {
                ch.s.color = c;
                app.dirty = true;
            }
        }
        Cmd::ToggleFold(i) => {
            if let Some(ch) = app.chans.get_mut(i) {
                ch.s.folded = !ch.s.folded;
                app.dirty = true;
            }
        }
        Cmd::UngroupStrip(i) => ungroup(app, i),
        // `as` saturates: a negative or NaN x becomes 0.
        Cmd::DragDrop(i, x) => drag_drop(app, i, x.floor() as usize),
        Cmd::OpenBrowser(t) => app.browser = Some(t),
        Cmd::SelectDev(loc) => app.select_device(loc, false, false),
        Cmd::ExtendDev(loc) => app.select_device(loc, true, false),
        Cmd::ToggleSelection(loc) => app.select_device(loc, false, true),
        Cmd::Cut => clipboard::copy(app, true),
        Cmd::CopyDev(loc) | Cmd::PasteDev(loc) => {
            if dev_exists(app, loc) {
                if !app.selection().is_some_and(|b| b.contains(loc)) {
                    app.select_device(loc, false, false);
                }
                if matches!(cmd, Cmd::CopyDev(_)) {
                    clipboard::copy(app, false);
                } else {
                    clipboard::paste(app);
                }
            }
        }
        Cmd::ToggleDev(loc) => toggle_dev(app, loc),
        Cmd::ToggleDevFold(loc) => {
            if let Some(desc) = desc_at_mut(app, loc) {
                desc.folded = !desc.folded;
                app.dirty = true;
            }
        }
        Cmd::SetSidechain(loc, source) => {
            if let Some(desc) = desc_at_mut(app, loc) {
                desc.sidechain = source;
                app.touch_structure();
            }
        }
        Cmd::OpenSaveRack(strip, dev) => {
            if let Some(rack) = app.chans.get(strip).and_then(|ch| ch.s.plugins.get(dev))
                && rack.is_rack()
            {
                dialogs::open_save_rack(app, strip, dev, rack.name.clone());
            }
        }
        Cmd::LoadRack(strip, path) => app.load_rack(strip, &path),
        Cmd::MoveDevTo { from, to } => move_block_to(app, from, to),
        Cmd::DeleteDev(loc) => delete_dev(app, loc),
        Cmd::DeleteBlock(loc) => match app.selection() {
            Some(b) if b.contains(loc) => delete_block(app, b, false),
            _ => delete_dev(app, loc),
        },
        Cmd::MoveDev(loc, d) => move_block(app, loc, d),
        Cmd::DuplicateDev(loc) => duplicate_block(app, loc),
        Cmd::GroupIntoRack(loc) => group_block(app, loc),
        Cmd::AddChain(s, r) => add_chain(app, s, r),
        Cmd::DeleteChain(s, r, c) => delete_chain(app, s, r, c),
        Cmd::InsertDev(t, desc) => insert_devices(app, t, None, [desc]),
        Cmd::DropPlugins(to, plugins) => {
            let (chain, at) = split(to);
            insert_devices(app, BrowserTarget { strip: to.strip, chain }, Some(at), plugins);
        }
        Cmd::LoadPreset(name) => app.load_preset(&name),
    }
    repair_strip_refs(app, ids_before);
}

fn repair_strip_refs(app: &mut App, ids_before: Vec<u32>) {
    // The browser names its strip by index: any change of the strip list may make that index
    // name another strip (a Return, the Master), so the browser closes (not in the original).
    if app.browser.is_some() && strip_ids(app) != ids_before {
        super::browser::close(app);
    }
    // The inline rename names its strip by index too: when that index now names another strip
    // (after an insert, duplicate, group, ungroup, delete or move), the rename ends, so its
    // text is never committed to another strip.
    if app
        .rename
        .as_ref()
        .is_some_and(|r| ids_before.get(r.0) != app.chans.get(r.0).map(|c| &c.s.id))
    {
        app.rename = None;
    }
    // The Save Rack dialog names its strip by index as well: it follows its strip by id
    // through every strip operation, and closes when the strip is gone.
    if let Some(d) = &mut app.dialog_ui.save_rack {
        match ids_before
            .get(d.strip)
            .and_then(|id| app.chans.iter().position(|c| c.s.id == *id))
        {
            Some(i) => d.strip = i,
            None => app.dialog_ui.save_rack = None,
        }
    }
    fix_refs(app);
}

fn strip_ids(app: &App) -> Vec<u32> {
    app.chans.iter().map(|c| c.s.id).collect()
}

/// After an edit of the device list `(strip, chain)`: a browser aimed at a rack chain of that
/// strip closes when the edit was in the top-level list (the rack's index may now name another
/// device), or when `chain_removed` names a chain at or before its own in the same rack.
fn close_browser_after_dev_edit(
    app: &mut App,
    strip: usize,
    chain: Option<(usize, usize)>,
    chain_removed: Option<usize>,
) {
    let Some(t) = app.browser else { return };
    let Some((rack, c)) = t.chain else { return };
    if t.strip != strip {
        return;
    }
    let hit = match (chain, chain_removed) {
        (None, None) => true,
        (Some((r, _)), Some(gone)) => r == rack && gone <= c,
        _ => false,
    };
    if hit {
        super::browser::close(app);
    }
}

/// After an edit of the top-level device list of `strip`: a device selected inside a rack of
/// that strip follows its rack (`f(old rack index)`, `None` when the rack is gone).
fn shift_rack_devsel(app: &mut App, strip: usize, f: impl Fn(usize) -> Option<usize>) {
    if let Some(d) = app.devsel
        && d.strip == strip
        && d.chain.is_some()
    {
        app.devsel = f(d.dev).map(|dev| DevLoc { dev, ..d });
    }
}

// ---- actions (ui-main 2.3, routing strip-ops 2.1) -----------------------------------------

fn action(app: &mut App, a: Action, p: i32) {
    app.cur = app.cur.min(app.chans.len().saturating_sub(1));
    match a {
        Action::Undo => app.undo_redo(false),
        Action::Redo => app.undo_redo(true),
        Action::InsertAudio => insert_strip(app, Kind::Track, false),
        Action::InsertMidi => insert_strip(app, Kind::Track, true),
        Action::InsertReturn => insert_strip(app, Kind::Return, false),
        Action::Rename => {
            if let Some(ch) = app.chans.get(app.cur) {
                app.rename = Some((app.cur, ch.s.name.clone()));
            }
        }
        Action::Delete => {
            if app.map_mode
                && let Some(t) = app.armed
            {
                // strip-ops 2.11: Del in Map Mode removes the armed control's mappings only.
                app.sess.maps.retain(|m| m.target != t);
                app.dirty = true;
            } else if let Some(b) = app.selection() {
                delete_block(app, b, true);
            } else if app.devsel.is_none() {
                delete_selected(app);
            }
        }
        Action::Copy => clipboard::copy(app, false),
        Action::Paste => clipboard::paste(app),
        Action::Duplicate => match app.devsel {
            Some(loc) => duplicate_block(app, loc),
            None => clipboard::duplicate_selected(app),
        },
        Action::Group => match app.devsel {
            Some(loc) => group_block(app, loc),
            None => group_selected(app),
        },
        Action::Ungroup => ungroup(app, app.cur),
        Action::SelectAll => app.sel = (0..app.n_tracks()).collect(),
        Action::MapMode => {
            set_map_mode(app, !app.map_mode);
        }
        Action::SavePreset => {
            if app.sess.preset.is_empty() {
                dialogs::open_save(app);
            } else {
                let name = app.sess.preset.clone();
                app.save_preset(&name);
            }
        }
        Action::SavePresetAs => dialogs::open_save(app),
        // ui-main 2.3: the action opens Preferences (it does not toggle). The MIDI port list is
        // refreshed by the Preferences window when it opens.
        Action::Preferences => app.show_prefs = true,
        Action::Fold => {
            for &i in &app.sel {
                if let Some(ch) = app.chans.get_mut(i)
                    && ch.s.kind == Kind::Group
                {
                    ch.s.folded = !ch.s.folded;
                }
            }
            app.dirty = true;
        }
        Action::SoloSelected => set_selected(app, |s| &mut s.solo),
        Action::ActiveSelected => set_selected(app, |s| &mut s.active),
        Action::Escape => {
            // ui-main 2.3 / ui-devices 2.7: leaves Map Mode, closes Preferences and the
            // browser; selection, current strip and device selection are kept.
            set_map_mode(app, false);
            app.show_prefs = false;
            super::browser::close(app);
        }
        Action::ToggleActive => {
            if p >= 0 && (p as usize) < app.n_tracks() {
                let s = &mut app.chans[p as usize].s;
                s.active = !s.active;
                app.touch();
            }
        }
        Action::Move => match app.devsel {
            Some(loc) => move_block(app, loc, p),
            None => move_strip(app, p),
        },
    }
}

fn set_map_mode(app: &mut App, on: bool) {
    app.map_mode = on;
    app.midi.map_mode.store(on, std::sync::atomic::Ordering::Relaxed);
    app.armed = None;
}

/// Solo / (De)activate Selected: the new value is decided by `cur` (strip-ops 2.9).
fn set_selected(app: &mut App, field: fn(&mut Strip) -> &mut bool) {
    let Some(ch) = app.chans.get_mut(app.cur) else { return };
    let v = !*field(&mut ch.s);
    for &i in &app.sel {
        if let Some(ch) = app.chans.get_mut(i)
            && ch.s.kind != Kind::Master
        {
            *field(&mut ch.s) = v;
        }
    }
    app.touch();
}

// ---- tree helpers (strip-ops terms) ---------------------------------------------------------

/// The id of the group strip `s` sits in, 0 for none. Only tracks and groups can be inside a
/// group: a `parent` on a Return or the Master (a file may carry one) is ignored, so no group
/// operation takes them along or reaches past the track section.
fn parent_of(s: &Strip) -> u32 {
    if matches!(s.kind, Kind::Track | Kind::Group) {
        s.parent
    } else {
        0
    }
}

/// True if following `parent` links from `j` reaches `g` (the ancestor test of strip-ops).
fn descends(ch: &[Channel], j: usize, g: usize) -> bool {
    let mut at = j;
    for _ in 0..ch.len() {
        let p = parent_of(&ch[at].s);
        let Some(a) = ch.iter().position(|c| c.s.id == p && c.s.kind == Kind::Group) else {
            return false;
        };
        if a == g {
            return true;
        }
        at = a;
    }
    false
}

/// End of `block(i)`: the first index after `i` that does not descend from `i`.
fn block_end(ch: &[Channel], i: usize) -> usize {
    let mut e = i + 1;
    while e < ch.len() && descends(ch, e, i) {
        e += 1;
    }
    e
}

/// Blocks of the siblings of `c` (same family, same parent), in list order.
fn siblings(ch: &[Channel], c: usize) -> Vec<(usize, usize)> {
    let Some(me) = ch.get(c) else { return Vec::new() };
    if me.s.kind == Kind::Master {
        return Vec::new();
    }
    let fam = me.s.kind == Kind::Return;
    (0..ch.len())
        .filter(|&s| {
            let k = ch[s].s.kind;
            k != Kind::Master && (k == Kind::Return) == fam && parent_of(&ch[s].s) == parent_of(&me.s)
        })
        .map(|s| (s, block_end(ch, s)))
        .collect()
}

/// `selected_roots(sel)` (strip-ops 2.7): selected tracks and groups with no selected
/// ancestor, ascending, without duplicates.
pub fn selected_roots(app: &App) -> Vec<usize> {
    let k = app.n_tracks();
    let mut r: Vec<usize> = app
        .sel
        .iter()
        .copied()
        .filter(|&s| {
            s < k
                && !app
                    .sel
                    .iter()
                    .any(|&t| t != s && t < app.chans.len() && descends(&app.chans, s, t))
        })
        .collect();
    r.sort_unstable();
    r.dedup();
    r
}

/// Rebuilds `chans` in the order of old indices `order`. Refused (false) unless `order` is a
/// permutation of all indices.
fn permute(app: &mut App, order: &[usize]) -> bool {
    let n = app.chans.len();
    let mut seen = vec![false; n];
    if order.len() != n || order.iter().any(|&i| i >= n || std::mem::replace(&mut seen[i], true)) {
        return false;
    }
    let mut old: Vec<Option<Channel>> = std::mem::take(&mut app.chans).into_iter().map(Some).collect();
    app.chans = order.iter().filter_map(|&i| old[i].take()).collect();
    true
}

/// Sample rate and block size for new device instances: the running audio, else the
/// configured values.
fn rate(app: &App) -> (f64, usize) {
    if let Some(b) = &app.audio {
        let i = b.info();
        return (i.sr, i.block);
    }
    let a = &app.sess.audio;
    // A choice: 0 ("server rate") with no server running falls back to 48 kHz / 128.
    (
        if a.sr == 0 { 48000.0 } else { a.sr as f64 },
        if a.block == 0 { 128 } else { a.block },
    )
}

fn live_aligned(ch: &Channel) -> bool {
    ch.live.len() == ch.s.plugins.len()
}

fn close_live(l: &Live) {
    device::close_editors(std::slice::from_ref(l));
}

// ---- selection (strip-ops 2.8) ---------------------------------------------------------------

/// A press on strip `i` with the given modifiers (strip-ops 2.8). Shift is checked first.
pub fn select(app: &mut App, i: usize, shift: bool, ctrl: bool) {
    if i >= app.chans.len() {
        return;
    }
    if shift {
        let cur = app.cur.min(app.chans.len() - 1);
        app.sel = (cur.min(i)..=cur.max(i)).collect();
    } else if ctrl {
        match app.sel.iter().position(|&s| s == i) {
            Some(p) => {
                app.sel.remove(p);
            }
            None => app.sel.push(i),
        }
        app.cur = i;
    } else {
        app.sel = vec![i];
        app.cur = i;
    }
    app.devsel = None;
    app.dev_ui.selection = Selection::default();
}

fn commit_rename(app: &mut App, i: usize) {
    // A commit for another strip than the one being renamed is stale.
    if app.rename.as_ref().is_none_or(|r| r.0 != i) {
        return;
    }
    let Some((_, buf)) = app.rename.take() else { return };
    let t = buf.trim();
    if let Some(ch) = app.chans.get_mut(i)
        && !t.is_empty()
    {
        ch.s.name = t.to_string();
        app.dirty = true;
    }
}

// ---- insert (ui-main 2.11) -------------------------------------------------------------------

fn insert_strip(app: &mut App, kind: Kind, midi: bool) {
    let Some(&id) = fresh_ids(app, 1).first() else { return };
    let len = app.chans.len();
    let k = app.n_tracks();
    let n_ret = app.n_returns();
    let cur = app.cur.min(len.saturating_sub(1));
    let colour = (n_ret * 5 + k * 3) % model::PALETTE.len();
    let mut s;
    let pos;
    if kind == Kind::Return {
        s = Strip::new(Kind::Return, "Return", colour, 0);
        pos = len.saturating_sub(1);
        fit_sends(app);
        for ch in &mut app.chans[..k] {
            ch.s.sends.push(model::DB_OFF);
        }
    } else {
        let tracks = app.chans.iter().filter(|c| c.s.kind == Kind::Track).count();
        let name = format!("{} {}", tracks + 1, if midi { "MIDI" } else { "Audio" });
        s = Strip::new(Kind::Track, &name, colour, n_ret);
        if midi {
            s.input = model::Input::None;
            s.midi = Some(0);
        } else {
            let pairs = app.audio.as_ref().map_or(1, |b| (b.info().in_ch / 2).max(1));
            s.input = model::Input::Stereo((tracks % pairs) as u16);
        }
        if cur < k {
            pos = block_end(&app.chans, cur);
            s.parent = app.chans[cur].s.parent;
        } else {
            pos = k;
        }
    }
    s.id = id;
    app.new_strip_device(&mut s);
    app.chans.insert(pos, Channel::new(s));
    app.sel = vec![pos];
    app.cur = pos;
    app.devsel = None;
    app.touch_structure();
}

/// Insert the microphone before the existing strips, preserving index-based dialogs.
pub(super) fn insert_mic(app: &mut App, mut mic: Strip) {
    let Some(&id) = fresh_ids(app, 1).first() else { return };
    let before = strip_ids(app);
    mic.id = id;
    app.chans.insert(0, Channel::new(mic));
    app.sel = vec![0];
    app.cur = 0;
    app.devsel = None;
    app.touch_structure();
    repair_strip_refs(app, before);
}

/// Gives every track and group exactly one send level per Return, before an edit of the
/// Return list. A list from a file may be longer (`model::repair` pads only short ones): its
/// extra levels belong to no Return, so a new Return must not pick one up and a reorder must
/// not skip the list.
fn fit_sends(app: &mut App) {
    let (k, n) = (app.n_tracks(), app.n_returns());
    for ch in &mut app.chans[..k] {
        ch.s.sends.resize(n, model::DB_OFF);
    }
}

/// `n` ids for new strips ([`model::fresh_ids`]), none in use and none retired (removed since
/// the last engine rebuild, so that no new strip inherits a removed one's maps, sidechain
/// sources or engine state).
fn fresh_ids(app: &App, n: usize) -> Vec<u32> {
    let taken = app
        .chans
        .iter()
        .map(|c| c.s.id)
        .chain(app.core.retired.iter().copied())
        .collect();
    model::fresh_ids(&taken, n)
}

// ---- delete (strip-ops 2.2) ------------------------------------------------------------------

fn delete_selected(app: &mut App) {
    let mut list = app.sel.clone();
    list.sort_unstable();
    // `sel` never holds an index twice; dedup keeps a stray duplicate from deleting a neighbour.
    list.dedup();
    for &i in list.iter().rev() {
        delete_strip(app, i);
    }
}

/// `delete_strip(app, i)`: removes strip `i` (a Group with its whole block). The Master is
/// never deleted. A Return also takes its send slot away from every track and group.
pub fn delete_strip(app: &mut App, i: usize) {
    let len = app.chans.len();
    if i >= len {
        return;
    }
    let k = app.n_tracks();
    let e = match app.chans[i].s.kind {
        Kind::Master => return,
        Kind::Return => {
            let j = i - k;
            fit_sends(app);
            for ch in &mut app.chans[..k] {
                if j < ch.s.sends.len() {
                    ch.s.sends.remove(j);
                }
            }
            remap_sends(app, |s| removed_index(s, j));
            i + 1
        }
        Kind::Track => i + 1,
        Kind::Group => block_end(&app.chans, i),
    };
    let gone: Vec<u32> = app.chans[i..e].iter().map(|c| c.s.id).collect();
    for ch in app.chans.drain(i..e) {
        device::close_editors(&ch.live);
    }
    forget_strips(app, &gone);
    let n = e - i;
    let mut cur = app.cur;
    if cur >= e {
        cur -= n;
    } else if cur >= i {
        cur = i;
    }
    app.cur = cur.min(app.chans.len().saturating_sub(1));
    app.sel = vec![app.cur];
    app.devsel = None;
    app.touch_structure();
}

/// After strips with ids `gone` were removed: a control armed on one of them is disarmed and
/// its map controls are dropped (the id comes back to a new strip after the next engine
/// rebuild, and an armed control must not bind there), and the ids are retired until then
/// (see [`fresh_ids`]). Every strip removal in this module goes through here.
fn forget_strips(app: &mut App, gone: &[u32]) {
    if app.armed.is_some_and(|t| gone.contains(&t.strip())) {
        app.armed = None;
    }
    app.map_ctrls.retain(|(_, t)| !gone.contains(&t.strip()));
    app.core.retired.extend_from_slice(gone);
}

// ---- move (strip-ops 2.4, 2.12) --------------------------------------------------------------

fn move_strip(app: &mut App, delta: i32) {
    let cur = app.cur;
    let s = siblings(&app.chans, cur);
    let Some(p) = s.iter().position(|b| b.0 == cur) else {
        return;
    };
    let target = (p as i64 + delta as i64).max(0) as usize;
    reorder(app, cur, target);
}

/// `reorder(app, c, target)`: moves the block of `c` to position `target` among its siblings.
fn reorder(app: &mut App, c: usize, target: usize) {
    let mut s = siblings(&app.chans, c);
    let Some(p) = s.iter().position(|b| b.0 == c) else {
        return;
    };
    let target = target.min(s.len() - 1);
    if target == p {
        return;
    }
    let (lo, hi) = (s[0].0, s[s.len() - 1].1);
    let b = s.remove(p);
    s.insert(target, b);
    let len = app.chans.len();
    let order: Vec<usize> = (0..lo)
        .chain(s.iter().flat_map(|&(a, e)| a..e))
        .chain(hi..len)
        .collect();
    let is_return = app.chans[c].s.kind == Kind::Return;
    let k = app.n_tracks();
    let n_ret = app.n_returns();
    if !permute(app, &order) {
        return;
    }
    // The Returns are `order[k..k + n_ret]`: slot `j` now holds the Return of old slot
    // `from[j] - k`.
    if is_return && let Some(from) = order.get(k..k + n_ret) {
        fit_sends(app);
        for ch in &mut app.chans[..k] {
            let old = std::mem::take(&mut ch.s.sends);
            ch.s.sends = from
                .iter()
                .map(|&o| {
                    o.checked_sub(k)
                        .and_then(|o| old.get(o))
                        .copied()
                        .unwrap_or(model::DB_OFF)
                })
                .collect();
        }
        // Send slot `o` before the move is slot `new_slot[o]` after it.
        let mut new_slot = vec![0; n_ret];
        for (j, &o) in from.iter().enumerate() {
            if let Some(slot) = o.checked_sub(k).and_then(|x| new_slot.get_mut(x)) {
                *slot = j;
            }
        }
        remap_sends(app, |s| Some(new_slot.get(s).copied().unwrap_or(s)));
    }
    let new = order.iter().position(|&i| i == c).unwrap_or(0);
    app.cur = new;
    app.sel = vec![new];
    app.devsel = None;
    app.rename = None;
    app.touch_structure();
}

/// Drop of strip `i` whose pointer was over strip `t` (strip-ops 2.12 steps 2-3).
pub fn drag_drop(app: &mut App, i: usize, t: usize) {
    let s = siblings(&app.chans, i);
    if s.is_empty() {
        return;
    }
    let target = match s.iter().position(|&(a, e)| a <= t && t < e) {
        Some(p) => p,
        None if t < i => 0,
        None => s.len() - 1,
    };
    reorder(app, i, target);
}

/// Strip index `t` under pointer x for a drag of strip `i` (strip-ops 2.12 step 1).
/// `tracks_x0`: screen x of the first track slot (scroll offset included); `returns_x0`:
/// screen x of the first Return slot. Slots are [`STRIP_PITCH`] wide.
pub fn mixer_slot(app: &App, i: usize, x: f32, tracks_x0: f32, returns_x0: f32) -> usize {
    let Some(me) = app.chans.get(i) else { return i };
    let k = app.n_tracks();
    let slot = |x0: f32, n: usize| ((x - x0) / STRIP_PITCH).floor().clamp(0.0, n.saturating_sub(1) as f32) as usize;
    if me.s.kind == Kind::Return {
        // A choice: the clamp stops at the last Return (dropping on the Master gives the same
        // result through the fall-back rule anyway).
        return k + slot(returns_x0, app.n_returns());
    }
    let visible = visible_tracks(app);
    visible.get(slot(tracks_x0, visible.len())).copied().unwrap_or(i)
}

/// Track and group indices not hidden by a folded ancestor (strip-ops 2.13).
pub fn visible_tracks(app: &App) -> Vec<usize> {
    let ch = &app.chans;
    (0..app.n_tracks())
        .filter(|&j| !(0..j).any(|g| ch[g].s.kind == Kind::Group && ch[g].s.folded && descends(ch, j, g)))
        .collect()
}

// ---- group / ungroup (strip-ops 2.5, 2.6) ----------------------------------------------------

fn group_selected(app: &mut App) {
    let roots = selected_roots(app);
    let Some(&first) = roots.first() else { return };
    let Some(&id) = fresh_ids(app, 1).first() else { return };
    let len = app.chans.len();
    let mut moved = vec![false; len];
    for &r in &roots {
        for m in &mut moved[r..block_end(&app.chans, r)] {
            *m = true;
        }
    }
    let mut g = Strip::new(Kind::Group, "Group", app.chans[first].s.color, app.n_returns());
    g.id = id;
    g.parent = app.chans[first].s.parent;
    for &r in &roots {
        app.chans[r].s.parent = g.id;
    }
    let mut old: Vec<Option<Channel>> = std::mem::take(&mut app.chans).into_iter().map(Some).collect();
    let mut group = Some(Channel::new(g));
    let mut out = Vec::with_capacity(len + 1);
    for i in 0..len {
        if i == first {
            out.extend(group.take());
            out.extend((0..len).filter(|&j| moved[j]).filter_map(|j| old[j].take()));
        } else if !moved[i] {
            out.extend(old[i].take());
        }
    }
    app.chans = out;
    app.cur = first;
    app.sel = vec![first];
    app.devsel = None;
    app.touch_structure();
}

/// `ungroup(app, i)`: removes Group `i` (with its devices) and lifts its direct children one
/// level up. Does nothing if `i` is not a Group.
pub fn ungroup(app: &mut App, i: usize) {
    let Some(ch) = app.chans.get(i) else { return };
    if ch.s.kind != Kind::Group {
        return;
    }
    let (g, gp) = (ch.s.id, ch.s.parent);
    for c in &mut app.chans {
        if parent_of(&c.s) == g {
            c.s.parent = gp;
        }
    }
    let gone = app.chans.remove(i);
    device::close_editors(&gone.live);
    forget_strips(app, &[g]);
    app.sel = vec![i];
    app.cur = i;
    // The spec keeps `devsel`; it is only moved with its strip so that it stays valid.
    if let Some(d) = &mut app.devsel {
        if d.strip == i {
            app.devsel = None;
        } else if d.strip > i {
            d.strip -= 1;
        }
    }
    app.touch_structure();
}

// ---- devices (ui-devices 2.10) ---------------------------------------------------------------

/// The live side of one device list, when it is loaded and parallel to its descriptions.
enum LiveList<'a> {
    Top(&'a mut Vec<Live>),
    Chain(&'a mut Vec<Option<DeviceRef>>),
    None,
}

impl LiveList<'_> {
    fn remove(&mut self, i: usize) {
        match self {
            LiveList::Top(v) => close_live(&v.remove(i)),
            LiveList::Chain(v) => {
                if let Some(d) = v.remove(i) {
                    d.imp.close_editor();
                }
            }
            LiveList::None => {}
        }
    }

    fn insert(&mut self, i: usize, l: Live) {
        match self {
            LiveList::Top(v) => v.insert(i, l),
            LiveList::Chain(v) => v.insert(i, if let Live::Dev(d) = l { Some(d) } else { None }),
            LiveList::None => {}
        }
    }

    fn move_item(&mut self, from: usize, to: usize) {
        match self {
            LiveList::Top(v) => move_item(v, from, to),
            LiveList::Chain(v) => move_item(v, from, to),
            LiveList::None => {}
        }
    }
}

fn move_item<T>(v: &mut Vec<T>, from: usize, to: usize) {
    let x = v.remove(from);
    v.insert(to, x);
}

/// The description list and live list of a strip's chain (`chain == None`) or of chain `c` of
/// the rack at `r`.
fn list_mut(
    app: &mut App,
    strip: usize,
    chain: Option<(usize, usize)>,
) -> Option<(&mut Vec<PluginDesc>, LiveList<'_>)> {
    let ch = app.chans.get_mut(strip)?;
    let aligned = live_aligned(ch);
    let Channel { s, live, .. } = ch;
    match chain {
        None => Some((
            &mut s.plugins,
            if aligned { LiveList::Top(live) } else { LiveList::None },
        )),
        Some((r, c)) => {
            let chains = s.plugins.get_mut(r)?.chains.as_mut()?;
            let n_chains = chains.len();
            let descs = &mut chains.get_mut(c)?.plugins;
            let l = match live.get_mut(r) {
                Some(Live::Rack(lc)) if aligned && lc.len() == n_chains && lc[c].len() == descs.len() => {
                    LiveList::Chain(&mut lc[c])
                }
                _ => LiveList::None,
            };
            Some((descs, l))
        }
    }
}

/// The list a location's device sits in, and its index there.
fn split(loc: DevLoc) -> (Option<(usize, usize)>, usize) {
    match loc.chain {
        None => (None, loc.dev),
        Some((c, j)) => (Some((loc.dev, c)), j),
    }
}

fn desc_at(app: &App, loc: DevLoc) -> Option<&PluginDesc> {
    let top = app.chans.get(loc.strip)?.s.plugins.get(loc.dev)?;
    match loc.chain {
        None => Some(top),
        Some((c, j)) => top.chains.as_ref()?.get(c)?.plugins.get(j),
    }
}

fn desc_at_mut(app: &mut App, loc: DevLoc) -> Option<&mut PluginDesc> {
    let (chain, i) = split(loc);
    list_mut(app, loc.strip, chain)?.0.get_mut(i)
}

/// True if the location names an existing device.
pub fn dev_exists(app: &App, loc: DevLoc) -> bool {
    desc_at(app, loc).is_some()
}

/// The live device at a location, if it is loaded.
fn live_dev(app: &App, loc: DevLoc) -> Option<DeviceRef> {
    let ch = app.chans.get(loc.strip)?;
    if !live_aligned(ch) {
        return None;
    }
    match (ch.live.get(loc.dev)?, loc.chain) {
        (Live::Dev(d), None) => Some(d.clone()),
        (Live::Rack(lc), Some((c, j))) => lc.get(c)?.get(j)?.clone(),
        _ => None,
    }
}

/// Index of the device selection inside list `(strip, chain)`, if it is in that list.
fn devsel_in(app: &App, strip: usize, chain: Option<(usize, usize)>) -> Option<usize> {
    let d = app.devsel?;
    if d.strip != strip {
        return None;
    }
    let (l, i) = split(d);
    (l == chain).then_some(i)
}

fn set_devsel_index(app: &mut App, i: usize) {
    if let Some(d) = &mut app.devsel {
        match &mut d.chain {
            None => d.dev = i,
            Some((_, j)) => *j = i,
        }
    }
}

fn toggle_dev(app: &mut App, loc: DevLoc) {
    let dev = live_dev(app, loc);
    let Some(d) = desc_at_mut(app, loc) else { return };
    d.enabled = !d.enabled;
    if let Some(dev) = dev {
        dev.set_on(d.enabled);
    }
    app.touch();
}

/// Deletes block `b` and, for Delete from the keyboard or the Edit menu (`include_extras`),
/// the Ctrl-toggled devices of its list, from the highest index down so that the indices
/// still to delete stay valid. The device selection ends (select-edits 2.2).
fn delete_block(app: &mut App, b: Block, include_extras: bool) {
    let mut indices: Vec<_> = (b.first.index()..b.end()).collect();
    if include_extras {
        indices.extend(app.extra_indices());
        indices.sort_unstable();
        indices.dedup();
    }
    app.devsel = None;
    app.dev_ui.selection = Selection::default();
    for i in indices.into_iter().rev() {
        delete_dev(app, b.first.at(i));
    }
}

fn delete_dev(app: &mut App, loc: DevLoc) {
    let (chain, i) = split(loc);
    let Some((descs, mut live)) = list_mut(app, loc.strip, chain) else {
        return;
    };
    if i >= descs.len() {
        return;
    }
    descs.remove(i);
    live.remove(i);
    if chain.is_none() {
        top_devs_moved(app, loc.strip, |j| removed_index(j, i));
        shift_rack_devsel(app, loc.strip, |j| removed_index(j, i));
    }
    close_browser_after_dev_edit(app, loc.strip, chain, None);
    // A choice (spec silent): the selection is dropped if its device is gone, and follows
    // its device if that moved down. A selection inside a rack of this strip has already
    // followed its rack (or gone with it) in `shift_rack_devsel` above: its `dev` is a new
    // index by now, so it must not be compared with `i` again.
    if let Some(d) = app.devsel {
        if d == loc {
            app.devsel = None;
        } else if let Some(j) = devsel_in(app, loc.strip, chain)
            && j > i
        {
            set_devsel_index(app, j - 1);
        }
    }
    app.touch_structure();
}

fn move_dev(app: &mut App, loc: DevLoc, delta: i32) {
    let (chain, old) = split(loc);
    let Some((descs, mut live)) = list_mut(app, loc.strip, chain) else {
        return;
    };
    let n = descs.len();
    if old >= n {
        return;
    }
    let new = (old as i64 + delta as i64).clamp(0, n as i64 - 1) as usize;
    if new == old {
        return;
    }
    move_item(descs, old, new);
    live.move_item(old, new);
    if chain.is_none() {
        top_devs_moved(app, loc.strip, |j| Some(moved_index(j, old, new)));
        shift_rack_devsel(app, loc.strip, |j| Some(moved_index(j, old, new)));
    }
    close_browser_after_dev_edit(app, loc.strip, chain, None);
    // The selection follows its device (a choice: the spec does not say).
    if let Some(j) = devsel_in(app, loc.strip, chain) {
        set_devsel_index(app, moved_index(j, old, new));
    }
    app.touch_structure();
}

/// Move Left / Right of the block at `loc` (select-edits 2.2): the neighbour on that side
/// jumps over the block; at either end of the list nothing happens. A moved range stays
/// selected (a choice: the spec infers it); the Ctrl set is cleared, as the original does.
fn move_block(app: &mut App, loc: DevLoc, delta: i32) {
    let Some(b) = app.block_at(loc) else { return };
    let Some(n) = b.first.list(app).map(<[PluginDesc]>::len) else {
        return;
    };
    let (s, e) = (b.first.index(), b.end());
    let (neighbour, first) = match delta.signum() {
        -1 if s > 0 => (s - 1, s - 1),
        1 if e < n => (e, s + 1),
        _ => return,
    };
    let range = app.selection() == Some(b);
    app.dev_ui.selection.extras.clear();
    let jump = if neighbour < s {
        b.count as i32
    } else {
        -(b.count as i32)
    };
    move_dev(app, b.first.at(neighbour), jump);
    if range {
        app.select_block(Block {
            first: b.first.at(first),
            count: b.count,
        });
    }
}

/// Where the device with runtime id `uid` sits in strip `strip`.
fn find_uid(app: &App, strip: usize, uid: u64) -> Option<DevLoc> {
    let top = &app.chans.get(strip)?.s.plugins;
    top.iter().enumerate().find_map(|(dev, d)| {
        if d.uid == uid {
            return Some(DevLoc {
                strip,
                dev,
                chain: None,
            });
        }
        d.chains.iter().flatten().enumerate().find_map(|(c, chain)| {
            let j = chain.plugins.iter().position(|p| p.uid == uid)?;
            Some(DevLoc {
                strip,
                dev,
                chain: Some((c, j)),
            })
        })
    })
}

/// Drop of a dragged device at gap `to` (select-edits 2.2): the block of `from` moves in list
/// order, device by device through the single move. Each move shifts indices, so the next
/// device is found by its uid, and goes right after the one moved before it. The moved block
/// ends up selected.
fn move_block_to(app: &mut App, from: DevLoc, to: DevLoc) {
    let Some(b) = app.block_at(from) else { return };
    let (target, at) = split(to);
    if from.strip != to.strip
        || (b.has_rack(app) && target.is_some())
        || (b.first.same_list(to) && (b.first.index()..=b.end()).contains(&at))
    {
        return;
    }
    app.identify_devices();
    let Some(uids) = b.devices(app).map(|d| d.iter().map(|p| p.uid).collect::<Vec<_>>()) else {
        return;
    };
    let mut gap = to;
    let mut last = None;
    let mut moved = 0;
    for uid in uids {
        let Some(loc) = find_uid(app, from.strip, uid) else {
            break;
        };
        let Some(end) = move_dev_to(app, loc, gap) else { break };
        gap = end.at(end.index() + 1);
        last = Some(end);
        moved += 1;
    }
    if let Some(last) = last {
        app.select_block(Block {
            first: last.at(last.index() + 1 - moved),
            count: moved,
        });
    }
}

/// Drop positions are gaps in the original lists, before the source has been removed.
/// Returns where the device landed.
fn move_dev_to(app: &mut App, from: DevLoc, mut to: DevLoc) -> Option<DevLoc> {
    let strip = from.strip;
    let desc = desc_at(app, from)?;
    if strip != to.strip || (desc.is_rack() && to.chain.is_some()) {
        return None;
    }
    let missing = app.missing_plugins.contains(&desc.path);
    let (source, old) = split(from);
    let (target, mut new) = split(to);
    let (dest, dest_live) = list_mut(app, strip, target)?;
    if target.is_none() && source.is_some() {
        new = new.min(dest.len());
        to.dev = new;
    } else if new > dest.len() {
        return None;
    }
    let dest_unloaded = matches!(dest_live, LiveList::None);
    let (descs, mut live) = list_mut(app, strip, source)?;
    // Never discard an instance if only one of the lists has a valid live mirror.
    if dest_unloaded != matches!(live, LiveList::None) {
        return None;
    }
    if source == target {
        new -= usize::from(old < new);
        if new == old {
            return None;
        }
        move_item(descs, old, new);
        live.move_item(old, new);
        if let Some((_, index)) = &mut to.chain {
            *index = new;
        } else {
            to.dev = new;
            top_devs_moved(app, strip, |j| Some(moved_index(j, old, new)));
        }
    } else {
        let desc = descs.remove(old);
        let instance = match live {
            LiveList::Top(v) => v.remove(old),
            LiveList::Chain(v) => match v.remove(old) {
                Some(dev) => Live::Dev(dev),
                None if missing => Live::Missing("Plugin not found".into()),
                None => Live::Unloaded,
            },
            LiveList::None => Live::Unloaded,
        };
        if source.is_none() {
            if matches!(instance, Live::Missing(_)) {
                app.missing_plugins.insert(desc.path.clone());
            }
            to.dev -= usize::from(old < to.dev);
            top_devs_moved(app, strip, |j| removed_index(j, old));
        } else if target.is_none() {
            top_devs_moved(app, strip, |j| Some(j + usize::from(j >= new)));
        }
        let (dest, mut dest_live) = list_mut(app, strip, split(to).0)?;
        dest.insert(new, desc);
        dest_live.insert(new, instance);
    }

    if source.is_some() {
        let rack = from.dev + usize::from(target.is_none() && to.dev <= from.dev);
        let ch = &mut app.chans[strip];
        if ch.s.plugins[rack]
            .chains
            .as_ref()
            .is_some_and(|cs| cs.iter().all(|c| c.plugins.is_empty()))
        {
            if live_aligned(ch) {
                ch.live.remove(rack);
            }
            ch.s.plugins.remove(rack);
            top_devs_moved(app, strip, |j| removed_index(j, rack));
            to.dev -= usize::from(rack < to.dev);
            close_browser_after_dev_edit(app, strip, None, None);
        }
    }
    if source.is_none() || target.is_none() {
        close_browser_after_dev_edit(app, strip, None, None);
    }
    app.devsel = Some(to);
    app.touch_structure();
    Some(to)
}

fn list_active(ch: &Channel, chain: Option<(usize, usize)>) -> bool {
    let Some((rack, index)) = chain else { return ch.s.active };
    let Some(desc) = ch.s.plugins.get(rack) else {
        return false;
    };
    ch.s.active
        && desc.enabled
        && desc
            .chains
            .as_ref()
            .and_then(|cs| cs.get(index))
            .is_some_and(|c| c.active)
}

/// Duplicate of the block at `loc` (select-edits 2.2): current plugin states are read, the
/// copies go right after the block in the same list and become the selection. A copy that
/// cannot be instantiated is kept (as a missing device) and named in the status bar, as
/// Duplicate does for strips.
fn duplicate_block(app: &mut App, loc: DevLoc) {
    let Some(b) = app.block_at(loc) else { return };
    if let Some(ch) = app.chans.get_mut(loc.strip)
        && live_aligned(ch)
    {
        device::sync_states(&mut ch.s.plugins, &ch.live);
    }
    let Some(copies) = b.devices(app).map(<[PluginDesc]>::to_vec) else {
        return;
    };
    clipboard::paste_devices(app, b.first.at(b.end()), copies);
}

pub(super) const ALREADY_IN_RACK: &str = "Already in a rack";
pub(super) const NO_NESTED_RACK: &str = "A rack can't go inside another rack. Select only plugins to group them.";

/// Group into Rack (Ctrl+G) of the block at `loc` (select-edits 2.2): a new "Audio Effect
/// Rack" with one "Chain 1" takes the block's place, the running instances move into it
/// without a reload, and the rack becomes the selection.
fn group_block(app: &mut App, loc: DevLoc) {
    if loc.chain.is_some() {
        if dev_exists(app, loc) {
            app.status = ALREADY_IN_RACK.into();
        }
        return;
    }
    let Some(b) = app.block_at(loc) else { return };
    if b.has_rack(app) {
        app.status = NO_NESTED_RACK.into();
        return;
    }
    let (s, e) = (b.first.index(), b.end());
    let Some(ch) = app.chans.get_mut(loc.strip) else { return };
    let aligned = live_aligned(ch);
    let mut rack = PluginDesc::rack();
    if let Some(cs) = rack.chains.as_mut() {
        cs[0].plugins = ch.s.plugins.drain(s..e).collect();
    }
    ch.s.plugins.insert(s, rack);
    if aligned {
        let inner = ch
            .live
            .drain(s..e)
            .map(|l| if let Live::Dev(d) = l { Some(d) } else { None })
            .collect();
        ch.live.insert(s, Live::Rack(vec![inner]));
    }
    // The grouped devices are inside the rack now, where they cannot be `DevOn` targets.
    top_devs_moved(app, loc.strip, |j| match j {
        j if j < s => Some(j),
        j if j < e => None,
        j => Some(j + 1 - (e - s)),
    });
    close_browser_after_dev_edit(app, loc.strip, None, None);
    app.select_block(Block {
        first: loc.at(s),
        count: 1,
    });
    app.touch_structure();
}

/// Live side of a rack: per chain, per device.
type RackLive = Vec<Vec<Option<DeviceRef>>>;

fn rack_mut(app: &mut App, strip: usize, rack: usize) -> Option<(&mut Vec<ChainDesc>, Option<&mut RackLive>)> {
    let ch = app.chans.get_mut(strip)?;
    let aligned = live_aligned(ch);
    let Channel { s, live, .. } = ch;
    let chains = s.plugins.get_mut(rack)?.chains.as_mut()?;
    let n = chains.len();
    let l = match live.get_mut(rack) {
        Some(Live::Rack(lc)) if aligned && lc.len() == n => Some(lc),
        _ => None,
    };
    Some((chains, l))
}

fn add_chain(app: &mut App, strip: usize, rack: usize) {
    let Some((chains, live)) = rack_mut(app, strip, rack) else {
        return;
    };
    chains.push(ChainDesc::new(&format!("Chain {}", chains.len() + 1)));
    if let Some(lc) = live {
        lc.push(Vec::new());
    }
    app.touch_structure();
}

/// A choice: the last chain of a rack can be deleted too (the rack then passes audio through).
fn delete_chain(app: &mut App, strip: usize, rack: usize, c: usize) {
    let Some((chains, live)) = rack_mut(app, strip, rack) else {
        return;
    };
    if c >= chains.len() {
        return;
    }
    chains.remove(c);
    if let Some(lc) = live {
        for d in lc.remove(c).into_iter().flatten() {
            d.imp.close_editor();
        }
    }
    close_browser_after_dev_edit(app, strip, Some((rack, c)), Some(c));
    if let Some(d) = &mut app.devsel
        && d.strip == strip
        && d.dev == rack
        && let Some((dc, j)) = d.chain
    {
        if dc == c {
            app.devsel = None;
        } else if dc > c {
            d.chain = Some((dc - 1, j));
        }
    }
    app.touch_structure();
}

/// Devices from the browser or a drop that wait for the loader thread: inserted, as one
/// edit, once loaded.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PendingInsert {
    /// Id of the strip `target` names: the result is installed on the strip with this id.
    pub(super) strip_id: u32,
    pub(super) target: BrowserTarget,
    pub(super) gap: Option<usize>,
    /// Whether the list inserted into runs, so the devices should run too.
    pub(super) active: bool,
    pub(super) devices: Vec<PluginDesc>,
}

/// One inserted description after its load, made on any thread: the slot, or the error that
/// keeps it out, and the plugins to mark as missing or found.
pub(super) struct Inserted {
    live: Result<Live, String>,
    failed: Vec<String>,
    missing: std::collections::HashSet<String>,
    found: bool,
}

impl Inserted {
    pub(super) fn failed(e: &str) -> Inserted {
        Inserted {
            live: Err(e.into()),
            failed: Vec::new(),
            missing: Default::default(),
            found: false,
        }
    }

    /// Prepares the loaded devices again for a rate or block size that changed meanwhile.
    pub(super) fn prepare(&mut self, (sr, block): (f64, usize)) {
        if let Ok(live) = &self.live {
            device::for_each(std::slice::from_ref(live), &mut |d| d.imp.prepare(sr, block));
        }
    }
}

/// Inserts devices (from the browser or a drop) into the list `t` names, at `gap` or at the
/// end. When a plugin among them should run, the insertion waits for the loader thread
/// ("LOADING PLUGINS..."): a plugin's load can take seconds, and the window must not freeze.
/// Built-ins alone are inserted at once.
fn insert_devices(app: &mut App, t: BrowserTarget, gap: Option<usize>, devices: impl IntoIterator<Item = PluginDesc>) {
    super::browser::close(app);
    let Some(ch) = app.chans.get(t.strip) else { return };
    let audio_track = ch.s.kind == Kind::Track && !ch.s.is_midi();
    let strip_id = ch.s.id;
    let active = list_active(ch, t.chain);
    let devices: Vec<PluginDesc> = devices
        .into_iter()
        .filter(|desc| !(desc.is_rack() && (t.chain.is_some() || gap.is_some())))
        .map(|mut desc| {
            if desc.path == model::BUILTIN_GATE && desc.sidechain.is_none() && audio_track {
                desc.sidechain = Some(0);
            }
            desc
        })
        .collect();
    let Some((list, _)) = list_mut(app, t.strip, t.chain) else {
        return;
    };
    if gap.is_some_and(|g| g > list.len()) {
        return;
    }
    if device::wants_plugin(&devices, active) {
        app.load_insert(PendingInsert {
            strip_id,
            target: t,
            gap,
            active,
            devices,
        });
        return;
    }
    let rate = rate(app);
    let loaded = devices
        .into_iter()
        .map(|mut desc| {
            let l = load_inserted(&mut desc, active, rate);
            (desc, l)
        })
        .collect();
    insert_loaded(app, t, gap, loaded);
}

/// Puts devices loaded for an insertion in place. A plugin that did not load is left out and
/// leaves no gap.
pub(super) fn insert_loaded(app: &mut App, t: BrowserTarget, gap: Option<usize>, devices: Vec<(PluginDesc, Inserted)>) {
    let chain = t.chain;
    let Some((list, _)) = list_mut(app, t.strip, chain) else {
        return;
    };
    let len = list.len();
    let start = gap.unwrap_or(len);
    if start > len {
        return;
    }
    let mut at = start;
    // Names of the plugins that did not load, and the message of a top-level failure.
    let (mut failed, mut error) = (Vec::new(), None);
    for (mut desc, loaded) in devices {
        let live = match apply_inserted(app, &mut desc, loaded, &mut failed) {
            Ok(live) => live,
            Err(e) => {
                failed.push(display_name(&desc));
                error = Some(e);
                continue;
            }
        };
        if desc.is_rack() {
            // The new rack is the whole selection, as after every other insertion.
            app.devsel = Some(DevLoc {
                strip: t.strip,
                dev: at,
                chain: None,
            });
            app.dev_ui.selection = Default::default();
        }
        let Some((descs, mut ll)) = list_mut(app, t.strip, chain) else {
            break;
        };
        descs.insert(at, desc);
        ll.insert(at, live);
        at += 1;
    }
    report_failures(app, &failed, error);
    if at == start {
        return;
    }
    // Failed loads leave no gap. Shift existing references by the successful count only.
    if start < len {
        let shift = |i| if i >= start { i + (at - start) } else { i };
        if chain.is_none() {
            top_devs_moved(app, t.strip, |i| Some(shift(i)));
            shift_rack_devsel(app, t.strip, |i| Some(shift(i)));
        }
        if let Some(i) = devsel_in(app, t.strip, chain) {
            set_devsel_index(app, shift(i));
        }
    }
    app.touch_structure();
}

/// Loads one inserted description at `rate`; needs no `App`, so it runs on the loader thread.
pub(super) fn load_inserted(desc: &mut PluginDesc, active: bool, (sr, block): (f64, usize)) -> Inserted {
    let mut out = Inserted::failed("");
    if desc.is_rack() {
        let mut errs = Vec::new();
        let plugins = std::slice::from_ref(desc);
        let live = device::load_chain_active(plugins, active, sr, block, &mut errs);
        super::app::record_failures(plugins, &live, active, &mut out.missing, &mut out.failed);
        out.live = live
            .into_iter()
            .next()
            .ok_or_else(|| format!("Could not load {}", desc.name));
        return out;
    }
    if !active || !desc.enabled {
        out.live = Ok(Live::Unloaded);
        return out;
    }
    match device::load(desc, sr, block) {
        Ok(dev) => {
            out.found = true;
            if desc.name.is_empty() {
                desc.name = dev.name.clone();
            }
            if desc.cid.is_empty() {
                desc.cid = dev.cid.clone();
            }
            out.live = Ok(Live::Dev(dev));
        }
        Err(e) => out.live = Err(e),
    }
    out
}

/// The UI side of an inserted description's load: records what is missing or found again,
/// and opens a new plugin's editor.
fn apply_inserted(
    app: &mut App,
    desc: &mut PluginDesc,
    loaded: Inserted,
    failed: &mut Vec<String>,
) -> Result<Live, String> {
    if desc.is_rack() {
        // A rack's own description cannot fail; its missing devices stay as empty slots.
        app.missing_plugins.extend(loaded.missing);
        failed.extend(loaded.failed);
    } else if loaded.found {
        app.missing_plugins.remove(&desc.path);
    }
    let live = loaded.live?;
    if let Live::Dev(dev) = &live
        && matches!(dev.kind, DevKind::Vst2 | DevKind::Vst3 | DevKind::Clap)
    {
        dev.imp.open_editor();
    }
    Ok(live)
}

/// A plugin's name for a message: its own, else its file name.
fn display_name(desc: &PluginDesc) -> String {
    if !desc.name.is_empty() {
        return desc.name.clone();
    }
    let file = desc.path.rsplit(['/', '\\']).next().unwrap_or(&desc.path);
    file.split('.').next().unwrap_or(file).to_string()
}

/// The status after an insertion in which some plugins did not load. One failure keeps
/// its own message; several give their number and the first names, as the status line
/// has room for only a few.
fn report_failures(app: &mut App, failed: &[String], error: Option<String>) {
    const NAMED: usize = 3;
    app.status = match (failed, error) {
        ([], _) => return,
        ([_], Some(e)) => e,
        ([name], None) => format!("Could not load: {name}"),
        (names, _) => {
            let first = names[..names.len().min(NAMED)].join(", ");
            let more = names.len().saturating_sub(NAMED);
            let more = if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            };
            format!("Could not load {} plugins: {first}{more}", names.len())
        }
    };
}

// ---- MIDI maps that carry an index (not copied from the original, ARCHITECTURE.md 2.15) -------

/// Rewrites the target of every MIDI map and of the armed control with `f`; `None` removes the
/// map (and disarms). Marks the session dirty when a map changed.
fn remap_targets(app: &mut App, f: impl Fn(Target) -> Option<Target>) {
    let mut changed = false;
    app.sess.maps.retain_mut(|m| match f(m.target) {
        Some(t) => {
            changed |= t != m.target;
            m.target = t;
            true
        }
        None => {
            changed = true;
            false
        }
    });
    if let Some(a) = app.armed {
        app.armed = f(a);
    }
    if changed {
        app.dirty = true;
    }
}

/// After an edit of the top-level device list of `strip`, everything that names one of its
/// devices by index follows that device: `f(old index)` gives the new index, `None` when the
/// device is no longer a top-level device. That is the `DevOn` maps, the Save Rack dialog
/// (closed when its rack is gone, so Save never writes another rack) and the chain shown in
/// each rack.
fn top_devs_moved(app: &mut App, strip: usize, f: impl Fn(usize) -> Option<usize>) {
    if let Some(d) = &mut app.dialog_ui.save_rack
        && d.strip == strip
    {
        match f(d.dev) {
            Some(n) => d.dev = n,
            None => app.dialog_ui.save_rack = None,
        }
    }
    if let Some(id) = app.chans.get(strip).map(|c| c.s.id) {
        app.dev_ui.remap_racks(id, &f);
    }
    remap_devon(app, strip, f);
}

/// `DevOn` maps of strip `strip` follow its top-level devices: `f(old index)` gives the new
/// index, `None` when the device is no longer a top-level device.
fn remap_devon(app: &mut App, strip: usize, f: impl Fn(usize) -> Option<usize>) {
    let Some(sid) = app.chans.get(strip).map(|c| c.s.id) else {
        return;
    };
    remap_targets(app, |t| match t {
        Target::DevOn(s, j) if s == sid => f(j as usize).map(|n| Target::DevOn(s, n.min(u16::MAX as usize) as u16)),
        t => Some(t),
    });
}

/// `Send` maps of every strip follow their Return: `f(old send index)` gives the new one,
/// `None` when that Return is gone.
fn remap_sends(app: &mut App, f: impl Fn(usize) -> Option<usize>) {
    remap_targets(app, |t| match t {
        Target::Send(s, j) => f(j as usize).map(|n| Target::Send(s, n.min(u16::MAX as usize) as u16)),
        t => Some(t),
    });
}

/// New index of an item at `j` after the item at `old` moved to `new` in the same list.
fn moved_index(j: usize, old: usize, new: usize) -> usize {
    if j == old {
        new
    } else if old < new && j > old && j <= new {
        j - 1
    } else if new < old && j >= new && j < old {
        j + 1
    } else {
        j
    }
}

/// New index of an item at `j` after the item at `i` was removed (`None` for that item).
fn removed_index(j: usize, i: usize) -> Option<usize> {
    match j.cmp(&i) {
        std::cmp::Ordering::Less => Some(j),
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Greater => Some(j - 1),
    }
}

/// Drops a device selection that no longer names a device, and closes a Save Rack dialog
/// that no longer names a rack.
pub(super) fn fix_refs(app: &mut App) {
    if let Some(d) = app.devsel
        && !dev_exists(app, d)
    {
        app.devsel = None;
    }
    if app.devsel.is_none() {
        app.dev_ui.selection = Selection::default();
    }
    if let Some(d) = &app.dialog_ui.save_rack
        && !app
            .chans
            .get(d.strip)
            .and_then(|c| c.s.plugins.get(d.dev))
            .is_some_and(|p| p.is_rack())
    {
        app.dialog_ui.save_rack = None;
    }
}

#[cfg(test)]
mod tests;
