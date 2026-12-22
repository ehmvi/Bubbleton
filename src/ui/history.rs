//! Mixer checkpoints. Only the current snapshot owns devices, so a deletion can read their
//! final settings without keeping the plugin loaded for the lifetime of the undo stack.
use super::{App, Channel, app::sync_builtin_states, ops};
use crate::device::{self, DeviceRef, Live};
use crate::model::{self, Map, PluginDesc, Strip, Target};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

const DEPTH: usize = 100;

/// A wheel turn needs no held button, so its frames are merged by time: one entry once the wheel
/// has been still this long. The RL-EQ window's own history uses the same time, so one turn on
/// a band is one step in both.
pub(super) const WHEEL_QUIET: Duration = Duration::from_millis((super::eq::UNDO_MERGE * 1000.) as u64);

#[derive(Default)]
pub(super) struct History {
    current: Option<Snapshot>,
    undo: VecDeque<Entry>,
    redo: Vec<Entry>,
    next_id: u64,
    pub(super) pending: bool,
    pub(super) midi_change: Option<Instant>,
    /// The last frame in which a mouse wheel turned, in any window.
    pub(super) wheel_change: Option<Instant>,
    /// The next entry replaces the strips wholesale (a preset was applied).
    pub(super) fresh_next: bool,
}

struct Entry {
    strips: Vec<Strip>,
    maps: Vec<Map>,
    preset: String,
    /// States of the plugins this entry brings back, still being read by a helper thread
    /// (by uid, hex): read on the UI thread, one hung plugin would freeze the window.
    reading: Option<crossbeam_channel::Receiver<(u64, String)>>,
    /// The entry crosses a preset load: its strips are other strips than the ones they
    /// replace, even where the ids are the same, so they start fresh in the engine.
    fresh: bool,
}

/// How long a restore waits for each next state the helper thread still has to read. A
/// plugin that does not answer in time keeps its stored state.
const STATE_WAIT: Duration = Duration::from_secs(1);

struct Snapshot {
    entry: Entry,
    pool: HashMap<u64, DeviceRef>,
}

pub(super) fn visit(devices: &mut [PluginDesc], f: &mut impl FnMut(&mut PluginDesc)) {
    for d in devices {
        f(d);
        for chain in d.chains.iter_mut().flatten() {
            visit(&mut chain.plugins, f);
        }
    }
}

fn comparable(s: &Strip) -> Strip {
    let mut s = s.clone();
    s.folded = false;
    // Repairing a missing strip device id is not a routing edit.
    s.win = 0;
    visit(&mut s.plugins, &mut |d| {
        d.folded = false;
        if !d.path.starts_with("builtin:") {
            d.state.clear();
        }
    });
    s
}

impl Entry {
    fn changed(&self, new: &Self) -> bool {
        self.maps != new.maps
            || self.strips.len() != new.strips.len()
            || self
                .strips
                .iter()
                .zip(&new.strips)
                .any(|(a, b)| a != b && comparable(a) != comparable(b))
    }
}

impl Snapshot {
    fn take(app: &mut App) -> Self {
        app.identify_strip_devices();
        app.identify_devices();
        let mut pool = HashMap::new();
        for ch in &mut app.chans {
            if ch.live.len() == ch.s.plugins.len() {
                sync_builtin_states(&mut ch.s.plugins, &ch.live);
                for (d, dev) in device::pairs(&mut ch.s.plugins, &ch.live) {
                    pool.insert(d.uid, dev.clone());
                }
            }
        }
        let entry = Entry {
            strips: app.chans.iter().map(|ch| ch.s.clone()).collect(),
            maps: app.sess.maps.clone(),
            preset: app.sess.preset.clone(),
            reading: None,
            fresh: false,
        };
        Self { entry, pool }
    }

    fn trim(mut self, new: &Self) -> Entry {
        let mut present = HashSet::new();
        for s in &new.entry.strips {
            for p in &s.plugins {
                present.insert(p.uid);
                present.extend(p.chains.iter().flatten().flat_map(|c| c.plugins.iter().map(|d| d.uid)));
            }
        }
        let mut removed = Vec::new();
        for s in &mut self.entry.strips {
            visit(&mut s.plugins, &mut |d| {
                if d.path.starts_with("builtin:") {
                    return;
                }
                if present.contains(&d.uid) {
                    d.state = String::new();
                } else if let Some(dev) = self.pool.get(&d.uid) {
                    removed.push((d.uid, dev.clone()));
                }
            });
        }
        self.entry.reading = read_states(&mut self.entry.strips, removed);
        self.entry
    }
}

/// The states of removed plugins, for an entry that brings them back. On Linux a helper
/// thread reads them, and the entry's stored states (those of the last save) stand in for
/// any that never come. On macOS plugin calls run on the main thread, which is this one, so
/// they are read here.
#[cfg(target_os = "linux")]
fn read_states(_: &mut [Strip], removed: Vec<(u64, DeviceRef)>) -> Option<crossbeam_channel::Receiver<(u64, String)>> {
    if removed.is_empty() {
        return None;
    }
    let (tx, rx) = crossbeam_channel::unbounded();
    let reader = std::thread::Builder::new().name("undo states".into()).spawn(move || {
        for (uid, dev) in removed {
            // The entry is gone (dropped from the history): nobody needs the rest.
            if tx.send((uid, model::hex_encode(&dev.imp.state()))).is_err() {
                break;
            }
        }
    });
    reader.is_ok().then_some(rx)
}

#[cfg(not(target_os = "linux"))]
fn read_states(
    strips: &mut [Strip],
    removed: Vec<(u64, DeviceRef)>,
) -> Option<crossbeam_channel::Receiver<(u64, String)>> {
    let states: HashMap<u64, Vec<u8>> = removed.into_iter().map(|(uid, dev)| (uid, dev.imp.state())).collect();
    for s in strips {
        visit(&mut s.plugins, &mut |d| {
            if let Some(state) = states.get(&d.uid) {
                d.state = model::hex_encode(state);
            }
        });
    }
    None
}

impl App {
    pub(super) fn identify_devices(&mut self) {
        let mut seen = HashSet::new();
        let next = &mut self.core.history.next_id;
        for ch in &mut self.chans {
            visit(&mut ch.s.plugins, &mut |d| {
                if d.uid == 0 || !seen.insert(d.uid) {
                    loop {
                        *next = next.wrapping_add(1);
                        if *next != 0 && seen.insert(*next) {
                            d.uid = *next;
                            break;
                        }
                    }
                }
            });
        }
    }

    pub(super) fn begin_edits(&mut self) {
        if self.core.history.current.is_none() {
            self.checkpoint();
        }
    }

    pub(super) fn finish_edits(&mut self, busy: bool) {
        let h = &mut self.core.history;
        h.pending |= self.dirty;
        let quiet = |change: Option<Instant>, period| change.is_none_or(|t| t.elapsed() >= period);
        if h.pending
            && !busy
            && !self.loading
            && quiet(h.midi_change, Duration::from_secs(1))
            && quiet(h.wheel_change, WHEEL_QUIET)
        {
            self.checkpoint();
        }
    }

    pub(super) fn checkpoint(&mut self) {
        if self.loading {
            return;
        }
        let new = Snapshot::take(self);
        let h = &mut self.core.history;
        h.pending = false;
        let fresh = std::mem::take(&mut h.fresh_next);
        if let Some(old) = h.current.take()
            && old.entry.changed(&new.entry)
        {
            let mut entry = old.trim(&new);
            entry.fresh = fresh;
            h.undo.push_back(entry);
            if h.undo.len() > DEPTH {
                h.undo.pop_front();
            }
            h.redo.clear();
        }
        h.current = Some(new);
    }
}

impl App {
    /// Whether Undo (or Redo) has a step to take, as [`App::undo_redo`] would find it: an
    /// edit not recorded yet is one to undo, and takes away what Redo held. It takes a
    /// snapshot, so it is asked only while the Edit menu is open.
    pub(super) fn can_step(&mut self, redo: bool) -> bool {
        if self.loading {
            return false;
        }
        let now = Snapshot::take(self);
        let h = &self.core.history;
        let unrecorded = h.current.as_ref().is_some_and(|c| c.entry.changed(&now.entry));
        if redo {
            !h.redo.is_empty() && !unrecorded
        } else {
            !h.undo.is_empty() || unrecorded
        }
    }

    pub(super) fn undo_redo(&mut self, redo: bool) {
        if self.loading {
            return;
        }
        // Even a MIDI move still inside the quiet period must be undoable now.
        self.flush_engine();
        self.checkpoint();
        let h = &mut self.core.history;
        let entry = if redo { h.redo.pop() } else { h.undo.pop_back() };
        let Some(entry) = entry else {
            self.status = if redo { "Nothing to redo" } else { "Nothing to undo" }.into();
            return;
        };
        let Some(old) = h.current.take() else { return };
        let fresh = entry.fresh;
        entry.restore(self, &old.pool, redo);
        let new = Snapshot::take(self);
        let mut reverse = old.trim(&new);
        reverse.fresh = fresh;
        let h = &mut self.core.history;
        if redo {
            h.undo.push_back(reverse);
        } else {
            h.redo.push(reverse);
        }
        h.current = Some(new);
        self.status = if redo { "Redone" } else { "Undone (Ctrl+Y to redo)" }.into();
    }
}

impl Entry {
    fn restore(mut self, app: &mut App, pool: &HashMap<u64, DeviceRef>, redo: bool) {
        if let Some(rx) = self.reading.take() {
            let mut states = HashMap::new();
            // Ends when every state came (the reader is done) or one took too long.
            while let Ok((uid, state)) = rx.recv_timeout(STATE_WAIT) {
                states.insert(uid, state);
            }
            for s in &mut self.strips {
                visit(&mut s.plugins, &mut |d| {
                    if let Some(state) = states.remove(&d.uid) {
                        d.state = state;
                    }
                });
            }
        }
        // Racks keep the chain they show by uid, wherever the restored list puts them.
        let shown: HashMap<u64, usize> = app
            .dev_ui
            .chain_sel
            .iter()
            .filter_map(|(&(strip, r), &c)| {
                let p = app.chans.iter().find(|ch| ch.s.id == strip)?.s.plugins.get(r)?;
                (p.is_rack() && p.uid != 0).then_some((p.uid, c))
            })
            .collect();
        let mut meters = HashMap::new();
        let mut states = HashMap::new();
        for mut ch in std::mem::take(&mut app.chans) {
            if !self.fresh {
                meters.insert(ch.s.id, (ch.meter, ch.disp));
            }
            visit(&mut ch.s.plugins, &mut |p| {
                if !p.path.starts_with("builtin:") {
                    states.insert(p.uid, std::mem::take(&mut p.state));
                }
            });
        }
        let mut kept = HashSet::new();
        let mut reuse = |p: &mut PluginDesc| {
            if let Some(state) = states.remove(&p.uid) {
                p.state = state;
            }
            let dev = pool.get(&p.uid)?;
            kept.insert(p.uid);
            dev.set_on(p.enabled);
            if p.path.starts_with("builtin:") && model::hex_encode(&dev.imp.state()) != p.state {
                dev.imp.set_state(&model::hex_decode(&p.state));
            }
            Some(dev.clone())
        };
        for s in self.strips {
            let mut ch = Channel::new(s);
            if let Some((meter, disp)) = meters.remove(&ch.s.id) {
                ch.meter = meter;
                ch.disp = disp;
            }
            // The normal activation pass fills only the empty slots that should be running.
            for p in &mut ch.s.plugins {
                ch.live.push(match &mut p.chains {
                    Some(chains) => Live::Rack(
                        chains
                            .iter_mut()
                            .map(|c| c.plugins.iter_mut().map(&mut reuse).collect())
                            .collect(),
                    ),
                    None => reuse(p).map_or(Live::Unloaded, Live::Dev),
                });
            }
            app.chans.push(ch);
        }
        for (uid, dev) in pool {
            if !kept.contains(uid) {
                dev.imp.close_editor();
            }
        }
        app.sess.preset = self.preset;
        app.sess.maps = self.maps;
        let returns = app.n_returns();
        app.sess.maps.retain(|m| {
            let Some(ch) = app.chans.iter().find(|c| c.s.id == m.target.strip()) else {
                return false;
            };
            match m.target {
                Target::DevOn(_, i) => usize::from(i) < ch.s.plugins.len(),
                Target::Send(_, i) => usize::from(i) < returns.min(ch.s.sends.len()),
                _ => true,
            }
        });
        app.cur = app.cur.min(app.chans.len().saturating_sub(1));
        app.sel.retain(|&i| i < app.chans.len());
        if app.sel.is_empty() && !app.chans.is_empty() {
            app.sel.push(app.cur);
        }
        app.rename = None;
        app.strip_ui = Default::default();
        app.armed = None;
        app.map_ctrls.clear();
        app.browser = None;
        app.dialog_ui.save_rack = None;
        app.dev_ui.chain_sel = app
            .chans
            .iter()
            .flat_map(|ch| {
                let shown = &shown;
                ch.s.plugins.iter().enumerate().filter_map(move |(r, p)| {
                    let c = *shown.get(&p.uid).filter(|_| p.is_rack())?;
                    Some(((ch.s.id, r), c))
                })
            })
            .collect();
        app.dev_ui.selection = Default::default();
        // `missing_plugins` stays: a plugin that failed to load is not looked for again on
        // every undo. Loading a session or preset, or inserting it again, retries it.
        ops::fix_refs(app);
        // A selected device inside a rack stays in sight.
        if let Some(d) = app.devsel
            && let Some((c, _)) = d.chain
            && let Some(ch) = app.chans.get(d.strip)
        {
            app.dev_ui.chain_sel.insert((ch.s.id, d.dev), c);
        }
        if self.fresh {
            // As for the preset itself: `Engine::install` keeps ramps, held notes and
            // loudness by strip id and kind, so the engine is emptied first.
            let (sr, block) = app.rate_block();
            app.engine.rebuild(Vec::new(), sr, block);
        }
        // Plugins that must be loaded again go to the loader thread; the flush then skips them.
        app.load_restored(redo);
        app.touch_structure();
        app.flush_engine();
        app.midi.set_maps(&app.sess.maps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Session;
    use std::sync::Arc;

    #[test]
    fn drag_midi_and_history_limit() {
        let mut app = App::blank(Session::default());
        app.begin_edits();
        for i in 1..=4 {
            app.chans[0].s.vol = -(i as f32);
            app.touch();
            app.finish_edits(true);
        }
        assert!(app.core.history.undo.is_empty());
        app.finish_edits(false);
        assert_eq!(app.core.history.undo.len(), 1);
        app.core.history.midi_change = Some(Instant::now());
        app.chans[0].s.pan = 0.1;
        app.finish_edits(false);
        assert_eq!(app.core.history.undo.len(), 1);
        app.core.history.midi_change = Some(Instant::now() - Duration::from_secs(1));
        app.finish_edits(false);
        assert_eq!(app.core.history.undo.len(), 2);
        for i in 0..110 {
            app.chans[0].s.name = i.to_string();
            app.checkpoint();
        }
        assert_eq!(app.core.history.undo.len(), DEPTH);
        assert_eq!(app.core.history.undo[0].strips[0].name, "9");
    }

    /// One wheel turn on an RL-EQ band changes the device every frame without a held button:
    /// the whole turn is one entry once the wheel has been still for the EQ's merge time.
    #[test]
    fn a_wheel_burst_is_one_entry() {
        let mut app = App::blank(Session::default());
        let desc = PluginDesc::builtin(model::BUILTIN_EQ, "RL-EQ");
        app.chans[0].live = device::load_chain(std::slice::from_ref(&desc), 48000.0, 128, &mut Vec::new());
        app.chans[0].s.plugins = vec![desc];
        let Live::Dev(dev) = &app.chans[0].live[0] else {
            unreachable!()
        };
        let dev = dev.clone();
        let eq = dev.imp.as_any().downcast_ref::<crate::builtin::eq::Eq>().unwrap();
        let before = eq.settings();
        app.begin_edits();
        for i in 1..=10 {
            let mut s = eq.settings();
            s.output = -(i as f64);
            eq.set_settings(s);
            app.core.history.wheel_change = Some(Instant::now());
            app.touch();
            app.finish_edits(false);
        }
        assert!(app.core.history.undo.is_empty(), "the turn is still going");
        app.core.history.wheel_change = Some(Instant::now() - WHEEL_QUIET);
        app.finish_edits(false);
        assert_eq!(app.core.history.undo.len(), 1);
        app.undo_redo(false);
        assert_eq!(eq.settings(), before);
        assert_eq!(WHEEL_QUIET, Duration::from_secs_f64(crate::ui::eq::UNDO_MERGE));
    }

    /// Reading a built-in's state twice gives the same blob, so an idle mixer never records an
    /// entry, whatever built-ins it runs.
    #[test]
    fn idle_built_ins_record_nothing() {
        let mut app = App::blank(Session::default());
        let descs: Vec<PluginDesc> = model::BUILTINS
            .iter()
            .map(|(path, name)| PluginDesc::builtin(path, name))
            .collect();
        app.chans[0].live = device::load_chain(&descs, 48000.0, 128, &mut Vec::new());
        app.chans[0].s.plugins = descs;
        assert!(app.chans[0].live.iter().all(|l| matches!(l, Live::Dev(_))));
        app.begin_edits();
        for _ in 0..3 {
            app.touch();
            app.finish_edits(false);
        }
        assert!(app.core.history.undo.is_empty());
        // An RL-EQ settings change is one entry like any built-in edit; undo puts the settings
        // back into the same running instance.
        let Live::Dev(dev) = &app.chans[0].live[0] else {
            unreachable!()
        };
        let dev = dev.clone();
        let eq = dev.imp.as_any().downcast_ref::<crate::builtin::eq::Eq>().unwrap();
        let before = eq.settings();
        let mut louder = before.clone();
        louder.output += 3.0;
        assert!(eq.set_settings(louder.clone()));
        app.touch();
        app.finish_edits(false);
        assert_eq!(app.core.history.undo.len(), 1);
        app.undo_redo(false);
        assert_eq!(eq.settings(), before);
        assert!(matches!(&app.chans[0].live[0], Live::Dev(d) if Arc::ptr_eq(d, &dev)));
        app.undo_redo(true);
        assert_eq!(eq.settings(), louder);
    }

    #[test]
    fn ignore_folds_external_knobs_and_preset_name_only() {
        let mut app = App::blank(Session::default());
        let mut rack = PluginDesc::rack();
        rack.chains.as_mut().unwrap()[0]
            .plugins
            .push(PluginDesc::builtin("effect.so", "FX"));
        app.chans[0].s.plugins = vec![rack];
        app.begin_edits();
        let s = &mut app.chans[0].s;
        s.folded = true;
        s.plugins[0].folded = true;
        let child = &mut s.plugins[0].chains.as_mut().unwrap()[0].plugins[0];
        child.folded = true;
        child.state = "aa".into();
        app.sess.preset = "B".into();
        app.checkpoint();
        assert!(app.core.history.undo.is_empty());
        app.chans[0].s.pan = 0.5;
        app.checkpoint();
        assert_eq!(app.core.history.undo[0].preset, "B");
        assert!(app.core.history.undo[0].strips[0].folded);
    }
}
