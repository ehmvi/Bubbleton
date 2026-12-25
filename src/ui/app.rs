//! Application logic that is not drawing: start-up, the per-frame tick, engine rebuild and
//! parameter sync, audio start and restart, plugin loading, scanning, presets, session saving,
//! MIDI messages for the UI, shutdown.
//! Specs: `app-shell` (order, timing), `engine` section 2.12,
//! `audio-devices` sections 2.4 and 2.9, `midi` sections 2.5 and 2.6,
//! `ui-main` section 2.7 (presets), `strip-ops` section 2.10.
use super::{App, Channel, DevLoc};
use crate::audio::{
    Backend,
    programs::{self, Dir, OWN_DEVICE},
};
use crate::device::{self, DeviceRef, Live};
use crate::engine::{Chain, Ports, RackSlot, Slot, StripCfg};
use crate::midi;
use crate::model::{self, Input, Map, Out, PluginDesc, Preset, Session, Strip, Target, Theme};
use crate::persist;
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Exit time limits (see [`App::shutdown`]): plugin states, audio client close, engine lock,
/// editor close and device release.
#[cfg(target_os = "linux")]
const EXIT_STATE_WAIT: Duration = Duration::from_secs(5);
/// Pause before the second try of a failed save at exit.
const EXIT_SAVE_RETRY: Duration = Duration::from_millis(500);
const EXIT_AUDIO_WAIT: Duration = Duration::from_secs(3);
const EXIT_ENGINE_WAIT: Duration = Duration::from_secs(2);
#[cfg(target_os = "linux")]
const EXIT_DEVICE_WAIT: Duration = Duration::from_secs(5);

/// Why plugins are being loaded; decides the status text when the load is done.
#[derive(Clone, Debug, PartialEq)]
enum LoadWhy {
    /// The session's plugins at start-up. Audio is started when they are loaded.
    Start,
    /// A preset (name) was applied.
    Preset(String),
    /// Empty slots that should hold a device are filled; every device already live stays as
    /// it is.
    Slots(SlotWhy),
    /// Devices from the browser or a drop, inserted once they are loaded.
    Insert(super::ops::PendingInsert),
}

/// What put the empty slots of a [`LoadWhy::Slots`] there.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum SlotWhy {
    /// Undo (false) or Redo (true) restored devices that are not loaded.
    Restore(bool),
    /// Paste, Duplicate or a device, chain, rack or strip switched on: only failures are told.
    Edit,
    /// A saved rack was added: its name, and the built-ins of it that could not be loaded.
    Rack(String, Vec<String>),
}

/// What the loader thread returns: one live list per strip, in strip order, or for
/// [`LoadWhy::Slots`] the devices of the slots it was asked for, or for [`LoadWhy::Insert`]
/// the loaded devices to insert.
#[derive(Default)]
struct LoadResult {
    lives: Vec<Vec<Live>>,
    restored: Vec<(Restored, Live)>,
    inserted: Vec<(PluginDesc, super::ops::Inserted)>,
    failed: Vec<String>,
    /// "name: error" of each failure, for the rack wording.
    errors: Vec<String>,
    missing: HashSet<String>,
}

/// One empty slot a [`LoadWhy::Slots`] load fills: strip index and id, top-level index, the
/// rack chain and index inside it, and the description it was loaded from.
#[derive(Clone)]
struct Restored {
    strip: usize,
    strip_id: u32,
    dev: usize,
    chain: Option<(usize, usize)>,
    desc: PluginDesc,
}

/// A running loader thread and what it was given.
struct Loader {
    handle: JoinHandle<LoadResult>,
    why: LoadWhy,
    /// Strip ids and device paths at the time of the request. The result is only installed
    /// if the strip list still has this shape.
    shape: Vec<(u32, Vec<String>)>,
    /// Rate and block size the devices were prepared for.
    rate: (f64, usize),
    /// [`State::epoch`] when it started: a preset or session applied since makes it stale.
    epoch: u64,
}

/// State owned by this module (worker thread handles, timers, ...).
#[derive(Default)]
pub struct State {
    pub(super) clipboard: super::ops::Clipboard,
    pub(super) history: super::history::History,
    /// Number of `tick` calls so far (the first load waits for the second one).
    ticks: u64,
    /// Load requests not started yet, run one after the other.
    pending: VecDeque<LoadWhy>,
    loader: Option<Loader>,
    /// Counts the session and preset loads: a slot or insert load started before the
    /// latest one is for strips that are gone.
    epoch: u64,
    scan: Option<JoinHandle<crate::plugin::scan::Report>>,
    /// Extra audio devices last given to `Backend::set_extra`.
    extra: Option<Vec<(String, bool)>>,
    pub(super) programs: programs::Programs,
    /// egui context of the current window, for re-styling after a dropped theme.
    ctx: Option<eframe::egui::Context>,
    /// The plugin and strip the status last told about, while it is in trouble.
    #[cfg(target_os = "linux")]
    trouble: Option<String>,
    /// The status last set about another program's buffer size.
    #[cfg(target_os = "linux")]
    buffer: Option<String>,
    /// Where `save_session` writes; `None` = `paths::session_file()`. Set by tests.
    session_path: Option<std::path::PathBuf>,
    /// What opening the session or the last preset lost, for the status after its load.
    notice: Option<String>,
    /// Status text of a failed session save, until one works.
    save_error: Option<String>,
    /// The last audio start failed for want of a server: when it was last looked for.
    no_server: Option<Instant>,
    /// Ids of strips removed since the engine last installed the strip list. `ops` hands none
    /// of them to a new strip until then: `Engine::install` would carry the removed strip's
    /// ramps, held notes and loudness to it, and the prune of maps and sidechain sources in
    /// `rebuild_engine` would miss it.
    pub(super) retired: Vec<u32>,
}

/// What to say when `now` samples run instead of the `chosen` ones.
#[cfg(target_os = "linux")]
fn buffer_note(chosen: usize, now: usize) -> Option<String> {
    (chosen != 0 && now != chosen).then(|| {
        format!("Another program set the buffer to {now} samples. Your {chosen} samples return when it lets go.")
    })
}

/// Copies the state of the built-in devices of a chain (racks included) into their
/// descriptions; plugins are left alone.
pub(super) fn sync_builtin_states(descs: &mut [PluginDesc], live: &[Live]) {
    let builtin = |d: &DeviceRef| {
        !matches!(
            d.kind,
            device::DevKind::Vst2 | device::DevKind::Vst3 | device::DevKind::Clap
        )
    };
    for (desc, l) in descs.iter_mut().zip(live) {
        match l {
            Live::Dev(d) if builtin(d) => desc.state = model::hex_encode(&d.imp.state()),
            Live::Rack(chains) => {
                let Some(cd) = desc.chains.as_mut() else { continue };
                for (c, devs) in cd.iter_mut().zip(chains) {
                    for (p, d) in c.plugins.iter_mut().zip(devs) {
                        if let Some(d) = d.as_ref().filter(|d| builtin(d)) {
                            p.state = model::hex_encode(&d.imp.state());
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Quiet time after a change before the session is saved.
const SAVE_DIRTY: Duration = Duration::from_secs(2);
/// Quiet time after a plugin reported an edit before the session is saved.
const SAVE_EDITED: Duration = Duration::from_secs(5);

/// Time from a failed save to the next try.
const SAVE_RETRY: Duration = Duration::from_secs(10);

/// Session edits save at two seconds. Plugin-only edits wait beyond five seconds.
fn save_due(dirty: bool, edited: bool, elapsed: Duration) -> bool {
    (dirty && elapsed >= SAVE_DIRTY) || (edited && elapsed > SAVE_EDITED)
}

/// True when a plugin reported a parameter change since the last save.
fn plugin_edited() -> bool {
    crate::plugin::vst2::PLUGIN_EDITED.load(Ordering::Relaxed)
        || crate::plugin::vst3::PLUGIN_EDITED.load(Ordering::Relaxed)
        || crate::plugin::clap::PLUGIN_EDITED.load(Ordering::Relaxed)
}

fn clear_plugin_edited() {
    crate::plugin::vst2::PLUGIN_EDITED.store(false, Ordering::Relaxed);
    crate::plugin::vst3::PLUGIN_EDITED.store(false, Ordering::Relaxed);
    crate::plugin::clap::PLUGIN_EDITED.store(false, Ordering::Relaxed);
}

/// Only an active rack slot with no instance represents a load failure.
pub(super) fn record_failures(
    descs: &[PluginDesc],
    live: &[Live],
    active: bool,
    missing: &mut HashSet<String>,
    names: &mut Vec<String>,
) {
    record_failures_where(descs, live, active, missing, names, &|_| true);
}

/// [`record_failures`] for the descriptions `tried` accepts.
fn record_failures_where(
    descs: &[PluginDesc],
    live: &[Live],
    active: bool,
    missing: &mut HashSet<String>,
    names: &mut Vec<String>,
    tried: &dyn Fn(&PluginDesc) -> bool,
) {
    let mut record = |p: &PluginDesc| {
        if tried(p) {
            missing.insert(p.path.clone());
            names.push(p.name.clone());
        }
    };
    for (d, l) in descs.iter().zip(live) {
        match l {
            Live::Missing(_) => record(d),
            Live::Dev(_) | Live::Unloaded => {}
            Live::Rack(chains) => {
                let Some(cd) = &d.chains else { continue };
                for (c, devs) in cd.iter().zip(chains) {
                    for (p, dev) in c.plugins.iter().zip(devs) {
                        if dev.is_none() && !p.is_rack() && device::should_load(active, p.enabled, d.enabled, c.active)
                        {
                            record(p);
                        }
                    }
                }
            }
        }
    }
}

/// What a slot is given when its plugin failed to load before.
pub(super) const NOT_FOUND: &str = "Plugin not found";

/// [`record_failures`] for a chain whose built-ins alone were loaded: the empty plugin slots
/// are waiting for the loader thread, not missing.
pub(super) fn record_builtin_failures(
    descs: &[PluginDesc],
    live: &[Live],
    active: bool,
    missing: &mut HashSet<String>,
    names: &mut Vec<String>,
) {
    record_failures_where(descs, live, active, missing, names, &|p| device::is_builtin(&p.path));
}

/// Forgets the earlier failures of the plugins of `descs`, racks included: adding a plugin
/// again looks for it again (an Undo does not).
pub(super) fn retry_plugins(descs: &[PluginDesc], missing: &mut HashSet<String>) {
    for d in descs {
        missing.remove(&d.path);
        for c in d.chains.iter().flatten() {
            retry_plugins(&c.plugins, missing);
        }
    }
}

/// The status after a saved rack was added, with the devices of it that could not be loaded.
fn rack_status(name: &str, errors: &[String]) -> String {
    let mut status = format!("Loaded rack '{name}'");
    if !errors.is_empty() {
        status.push_str(&format!(". Not installed on this PC: {}", errors.join(", ")));
    }
    status
}

/// A replacement for a single slot, or None when its current instance should stay as it is.
/// A plugin that should run is never loaded here, on the UI thread, where a slow one would
/// freeze the window: `defer` is set for the loader thread to take it. One that failed to
/// load before is not looked for again: it shows as missing at once.
fn sync_device(
    desc: &mut PluginDesc,
    dev: Option<&DeviceRef>,
    wanted: bool,
    rate: (f64, usize),
    missing: &mut HashSet<String>,
    failed: &mut Vec<String>,
    defer: &mut bool,
) -> Option<Live> {
    match dev {
        Some(dev) if !wanted && !dev.imp.editor_open() => {
            let bytes = dev.imp.state();
            if !bytes.is_empty() {
                desc.state = model::hex_encode(&bytes);
            }
            Some(Live::Unloaded)
        }
        None if wanted && !device::is_builtin(&desc.path) => {
            if missing.contains(&desc.path) {
                return Some(Live::Missing(NOT_FOUND.into()));
            }
            *defer = true;
            None
        }
        None if wanted => Some(match device::load(desc, rate.0, rate.1) {
            Ok(dev) => {
                missing.remove(&desc.path);
                Live::Dev(dev)
            }
            Err(err) => {
                missing.insert(desc.path.clone());
                failed.push(desc.name.clone());
                Live::Missing(err)
            }
        }),
        _ => None,
    }
}

/// Engine slot of one device description and its live side (`None` while not loaded).
pub(crate) fn slot(desc: &PluginDesc, live: Option<&Live>) -> Slot {
    match live {
        Some(Live::Dev(d)) => {
            d.set_on(desc.enabled);
            match desc.sidechain {
                Some(source) => Slot::Sidechain {
                    dev: Some(d.clone()),
                    source,
                },
                None => Slot::Dev(d.clone()),
            }
        }
        Some(Live::Rack(chains)) => {
            let Some(cd) = &desc.chains else { return Slot::Empty };
            let chains = cd
                .iter()
                .zip(chains)
                .map(|(c, devs)| Chain {
                    vol: c.vol,
                    pan: c.pan,
                    active: c.active,
                    devs: c
                        .plugins
                        .iter()
                        .zip(devs)
                        .filter_map(|(p, d)| {
                            if let Some(d) = d {
                                d.set_on(p.enabled);
                            } else if p.sidechain.is_none() {
                                return None;
                            }
                            Some(RackSlot {
                                dev: d.clone(),
                                sidechain: p.sidechain,
                            })
                        })
                        .collect(),
                })
                .collect();
            Slot::Rack {
                enabled: desc.enabled,
                chains,
            }
        }
        Some(Live::Missing(_) | Live::Unloaded) | None => match desc.sidechain {
            Some(source) => Slot::Sidechain { dev: None, source },
            None => Slot::Empty,
        },
    }
}

/// The channel's live devices when they are parallel to its descriptions, else `None`.
fn live_of(c: &Channel) -> Option<&[Live]> {
    (c.live.len() == c.s.plugins.len()).then_some(c.live.as_slice())
}

/// The engine configuration of one channel.
fn strip_cfg(c: &Channel, audio: Option<&Backend>) -> StripCfg {
    let s = &c.s;
    let ports = |dev: &str, input: bool| {
        audio.map_or(Ports::default(), |b| {
            if dev == programs::LEGACY_DEVICE {
                Ports::default()
            } else if dev == OWN_DEVICE {
                b.ports(
                    &programs::node_name(s.win, if input { Dir::Play } else { Dir::Rec }),
                    input,
                )
            } else {
                b.ports(dev, input)
            }
        })
    };
    StripCfg {
        id: s.id,
        kind: s.kind,
        parent: s.parent,
        input: s.input,
        in_ports: ports(&s.in_dev, true),
        out: s.out,
        out_ports: ports(&s.out_dev, false),
        vol: s.vol,
        pan: s.pan,
        sends: s.sends.clone(),
        active: s.active,
        solo: s.solo,
        pre: s.pre,
        midi: if s.is_midi() { s.midi } else { None },
        // A live list that is not parallel to the descriptions (still loading) gives empty
        // slots, so no device ever runs in the slot of another.
        slots: s
            .plugins
            .iter()
            .enumerate()
            .map(|(i, d)| slot(d, live_of(c).and_then(|l| l.get(i))))
            .collect(),
        meter: c.meter.clone(),
    }
}

/// Distinct extra devices the strips name: `(name, true)` for audio tracks with an input
/// (audio-devices 2.7: only kind Track reads an input; MIDI tracks are left out since their
/// input is silence), `(name, false)` for strips that output to a device. `main_in` /
/// `main_out` are left out.
fn wanted_extra(strips: &[&Strip], main_in: &str, main_out: &str) -> Vec<(String, bool)> {
    let mut v: Vec<(String, bool)> = Vec::new();
    for s in strips {
        let audio_track = s.kind == model::Kind::Track && !s.is_midi();
        if audio_track
            && s.input != Input::None
            && !s.in_dev.is_empty()
            && !programs::reserved(&s.in_dev)
            && s.in_dev != main_in
        {
            let k = (s.in_dev.clone(), true);
            if !v.contains(&k) {
                v.push(k);
            }
        }
        if matches!(s.out, Out::Ext(_))
            && !s.out_dev.is_empty()
            && !programs::reserved(&s.out_dev)
            && s.out_dev != main_out
        {
            let k = (s.out_dev.clone(), false);
            if !v.contains(&k) {
                v.push(k);
            }
        }
    }
    v
}

/// Sets the saved theme. A new install starts with Night, and saves it like a theme picked in
/// Preferences; a session from an older version keeps the look it had. True when it set Night.
fn start_theme(sess: &mut Session, existed: bool) -> bool {
    if let Some(t) = persist::load_theme() {
        super::style::set_theme(t);
        return false;
    }
    if existed || crate::paths::theme_file().exists() {
        return false;
    }
    super::style::set_theme(Theme::NIGHT);
    let _ = persist::save_theme(&Theme::NIGHT);
    sess.theme = "Night".to_string();
    true
}

impl App {
    /// Start-up, without a window: theme, session, What's new decision, autostart first run,
    /// MIDI thread, plugin scan if the catalogue is empty. Plugins are loaded on a worker
    /// thread and audio is started by the following `tick`s.
    /// Built on `App::blank`.
    // No `Default`: start-up has side effects (threads, autostart entry); `blank` is the
    // side-effect-free constructor.
    #[allow(clippy::new_without_default)]
    pub fn new() -> App {
        let (mut sess, existed, notice) = persist::open_session(&crate::paths::session_file());
        let new_look = start_theme(&mut sess, existed);
        // Native Login Items are opt-in. Only Linux manages an autostart file.
        let first_run = cfg!(target_os = "linux") && !sess.autostart_set;
        let mut app = App::blank(sess);
        app.core.notice = notice;
        #[cfg(target_os = "linux")]
        if first_run {
            crate::shell::autostart::set(true);
            app.sess.autostart_set = true;
        } else if crate::shell::autostart::enabled() {
            // Rewrites the entry so a moved program is still found (app-shell 2.6 step 2).
            crate::shell::autostart::set(true);
        }
        app.init_whats_new(existed);
        app.dirty = first_run || new_look;
        midi::spawn(app.midi.clone(), app.engine.clone());
        // MIDI inputs are opened by `restart_audio` once audio runs.
        if app.sess.plugins.is_empty() {
            app.start_scan();
        }
        app.request_load(LoadWhy::Start);
        app
    }

    fn init_whats_new(&mut self, existed: bool) {
        if existed {
            self.dialog_ui.whats_new_items = super::dialogs::entries_since(&self.sess.seen_version);
        }
        self.whats_new = existed && !self.dialog_ui.whats_new_items.is_empty();
        self.sess.seen_version = model::VERSION.to_string();
    }

    /// Called when a window (and so an egui context) is created: applies the style.
    pub fn attach(&mut self, ctx: &eframe::egui::Context) {
        super::style::apply(ctx);
        self.core.ctx = Some(ctx.clone());
    }

    /// Everything that must happen regularly whether or not a window exists. Called at the
    /// start of every frame, and once per second while hidden (50 ms while loading).
    /// Order: finished plugin loads (then start audio) -> audio restart if wanted -> finished
    /// scan -> MIDI messages (apply mappings to the model, or learn) -> IR capture tick ->
    /// `flush_engine` -> refresh the shared MIDI maps -> session save timer.
    pub fn tick(&mut self) {
        self.tick_before_ui();
        self.finish_edits(false);
    }

    pub(super) fn tick_before_ui(&mut self) {
        self.core.ticks += 1;
        self.poll_loader();
        if self.audio.as_ref().is_some_and(|a| a.restart_wanted()) {
            self.restart_audio();
        }
        // The server went away (or never ran): start again once it is back (linux-platform:
        // a server restart asks for an audio restart). Looked for once a second.
        if self.audio.is_none()
            && self
                .core
                .no_server
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(1))
        {
            self.core.no_server = Some(Instant::now());
            // A server that has no playback device yet (a session manager still starting)
            // would fail again with "No output device": wait for a device.
            if crate::audio::server_reachable() && !crate::audio::devices(false).is_empty() {
                self.restart_audio();
            }
        }
        #[cfg(target_os = "linux")]
        if self.audio.as_mut().is_some_and(|a| a.follow_block()) {
            self.tell_buffer(true);
        }
        #[cfg(target_os = "macos")]
        if self.audio.as_ref().is_some_and(|a| a.midi_changed()) {
            self.reopen_midi();
        }
        #[cfg(target_os = "linux")]
        self.program_tick();
        // A device that appeared later: give the strips that name it their ports.
        if self.audio.as_ref().is_some_and(|a| a.devices_changed()) {
            self.core.extra = None;
            self.need_rebuild = true;
        }
        self.poll_scan();
        self.midi_tick();
        self.invalid_audio_tick();
        if !self.need_rebuild {
            self.sync_sidechains();
        }
        crate::builtin::ircapture::ui_tick();
        #[cfg(target_os = "linux")]
        self.plugin_tick();
        self.flush_engine();
        // After the flush: a rebuild may have pruned maps of deleted strips.
        self.midi.set_maps(&self.sess.maps);
        self.core.history.pending |= self.dirty;
        let since = self.last_save.elapsed();
        if !self.loading
            && save_due(self.dirty, plugin_edited(), since)
            && (self.core.save_error.is_none() || since >= SAVE_RETRY)
        {
            self.save_session(false);
        }
    }

    /// Tells when a plugin's process ended, and when the plugin runs again.
    #[cfg(target_os = "linux")]
    fn plugin_tick(&mut self) {
        if !crate::plugin::isolated::poll() {
            return;
        }
        let trouble = self.chans.iter().find_map(|c| {
            let (plugin, what) = device::trouble(&c.live)?;
            Some((format!("{plugin} on {}", c.s.name), what))
        });
        match trouble {
            Some((who, what)) => {
                self.status = format!("{who} {what}");
                self.core.trouble = Some(who);
            }
            None => {
                let told = self.core.trouble.take();
                // A restart can be over before a tick sees it.
                let restarted = self.chans.iter().find_map(|c| {
                    let (plugin, how) = device::restarted(&c.live)?;
                    Some(format!("{plugin} on {} {how} and runs again", c.s.name))
                });
                if let Some(s) = restarted.or(told.map(|who| format!("{who} runs again"))) {
                    self.status = s;
                }
            }
        }
    }

    /// The latest routing information, also available to a headless mixer.
    pub fn programs(&self) -> &programs::View {
        &self.core.programs.view
    }

    /// Sources for a routing popup, excluding this mixer's own devices.
    pub fn strip_sources(&self, input: bool) -> Vec<crate::audio::Dev> {
        #[cfg(target_os = "linux")]
        let mut sources = self.audio.as_ref().map_or_else(
            || crate::audio::all_sources(input),
            |b| b.strip_sources(input, self.programs()),
        );
        #[cfg(not(target_os = "linux"))]
        let mut sources = crate::audio::all_sources(input);
        sources.retain(|d| !programs::reserved(&d.name));
        sources
    }

    /// Creation defaults apply only to fresh strips, never to a paste or restore.
    pub(super) fn new_strip_device(&mut self, s: &mut Strip) {
        let text = match s.kind {
            model::Kind::Track if !s.is_midi() && self.programs().supports(Dir::Play) => {
                Dir::Play.select(s);
                "an output device for other programs. Pick it as a program's output, or choose another Audio From."
            }
            model::Kind::Return if self.programs().supports(Dir::Rec) => {
                Dir::Rec.select(s);
                "an input device for other programs. To hear this return in your mix instead, set its Audio To to Master."
            }
            _ => return,
        };
        self.status = format!(r#""{}" is now {text}"#, s.name);
    }

    pub(super) fn identify_strip_devices(&mut self) {
        if self.programs().available && programs::ensure_wins(self.chans.iter_mut().map(|c| &mut c.s)) {
            self.dirty = true;
        }
    }

    #[cfg(target_os = "linux")]
    fn program_tick(&mut self) {
        self.identify_strip_devices();
        let Some(b) = &mut self.audio else { return };
        b.collect_program_ports();
        let devices = programs::device_names(self.chans.iter().map(|c| &c.s), None)
            .into_iter()
            .filter(|d| d.win != 0)
            .collect();
        if self.core.programs.update(b.client_name(), devices, &mut self.status) {
            // A re-created node has the same stable key but different port serials.
            self.core.extra = None;
            self.need_rebuild = true;
        }
    }

    fn sync_unloaded_devices(&mut self) {
        if self.loading {
            return;
        }
        let rate = self.rate_block();
        let mut failed = Vec::new();
        let mut defer = false;
        let missing = &mut self.missing_plugins;
        for ch in &mut self.chans {
            if ch.live.len() != ch.s.plugins.len() {
                continue;
            }
            let active = ch.s.active;
            for (desc, slot) in ch.s.plugins.iter_mut().zip(&mut ch.live) {
                if let Live::Rack(chains) = slot {
                    let Some(cs) = &mut desc.chains else { continue };
                    for (chain, slots) in cs.iter_mut().zip(chains) {
                        for (p, dev) in chain.plugins.iter_mut().zip(slots) {
                            if p.is_rack() || (dev.is_none() && missing.contains(&p.path)) {
                                continue;
                            }
                            let wanted = device::should_load(active, p.enabled, desc.enabled, chain.active);
                            if let Some(next) =
                                sync_device(p, dev.as_ref(), wanted, rate, missing, &mut failed, &mut defer)
                            {
                                *dev = match next {
                                    Live::Dev(d) => Some(d),
                                    _ => None,
                                };
                                self.need_rebuild = true;
                            }
                        }
                    }
                } else {
                    let dev = match slot {
                        Live::Dev(d) => Some(&*d),
                        Live::Unloaded if !desc.is_rack() => None,
                        _ => continue,
                    };
                    let wanted = device::should_load(active, desc.enabled, true, true);
                    if let Some(next) = sync_device(desc, dev, wanted, rate, missing, &mut failed, &mut defer) {
                        *slot = next;
                        self.need_rebuild = true;
                    }
                }
            }
        }
        if !failed.is_empty() {
            self.status = format!("Could not load: {}", failed.join(", "));
        }
        if defer && !self.slots_queued() {
            self.request_load(LoadWhy::Slots(SlotWhy::Edit));
        }
    }

    /// Validate stored sources even for unloaded devices. VST3 handles bus changes idempotently.
    fn sync_sidechains(&mut self) {
        let ids: HashSet<_> = self.chans.iter().map(|ch| ch.s.id).collect();
        let mut changed = false;
        let mut sync = |desc: &mut PluginDesc, dev: Option<&DeviceRef>| {
            if desc.sidechain.is_some_and(|id| id != 0 && !ids.contains(&id)) {
                desc.sidechain = None;
                changed = true;
            }
            if let Some(dev) = dev {
                dev.imp.set_sidechain_active(desc.sidechain.is_some());
            }
        };
        for ch in &mut self.chans {
            let live = (ch.live.len() == ch.s.plugins.len()).then_some(&ch.live);
            for (i, desc) in ch.s.plugins.iter_mut().enumerate() {
                let slot = live.and_then(|l| l.get(i));
                sync(
                    desc,
                    match slot {
                        Some(Live::Dev(d)) => Some(d),
                        _ => None,
                    },
                );
                let Some(chains) = &mut desc.chains else { continue };
                for (c, chain) in chains.iter_mut().enumerate() {
                    let devices = match slot {
                        Some(Live::Rack(r)) => r.get(c).filter(|v| v.len() == chain.plugins.len()),
                        _ => None,
                    };
                    for (j, p) in chain.plugins.iter_mut().enumerate() {
                        sync(p, devices.and_then(|v| v[j].as_ref()));
                    }
                }
            }
        }
        if changed {
            self.touch_structure();
        }
    }

    /// Brings the engine up to date: a rebuild if `need_rebuild`, else a parameter sync if
    /// `need_sync` (a sync that reports a mismatch falls back to a rebuild); clears both flags.
    /// Called by `tick` and at the end of every frame, so a control change is heard at once.
    ///
    /// Devices are loaded and unloaded first, to match what the strips, racks, chains and
    /// devices now switch on: the engine never gets a strip switched on with the built-ins it
    /// needs still unloaded, which would play it dry for a frame. Plugins go to the loader
    /// thread behind "LOADING PLUGINS..." instead; their slots pass audio through until then,
    /// as after an Undo.
    pub fn flush_engine(&mut self) {
        self.engine.park.store(self.sess.park, Ordering::Relaxed);
        // The sync notices the new latency and rebuilds the delay compensation.
        if crate::plugin::clap::LATENCY_CHANGED.swap(false, Ordering::Relaxed) {
            self.need_sync = true;
        }
        self.sync_unloaded_devices();
        if self.need_rebuild {
            self.rebuild_engine();
        } else if self.need_sync {
            self.need_sync = false;
            self.reconcile_extra();
            let cfgs = self.build_cfgs();
            if !self.engine.sync(&cfgs) {
                self.rebuild_engine();
            }
        }
        self.need_rebuild = false;
        self.need_sync = false;
    }

    /// Rebuilds the engine from `chans` now (also prunes MIDI maps of strips that are gone
    /// and reconciles the extra audio devices).
    pub fn rebuild_engine(&mut self) {
        self.sync_sidechains();
        self.need_rebuild = false;
        self.need_sync = false;
        let n = self.sess.maps.len();
        let ids: Vec<u32> = self.chans.iter().map(|c| c.s.id).collect();
        self.sess.maps.retain(|m| ids.contains(&m.target.strip()));
        if self.sess.maps.len() != n {
            self.dirty = true;
        }
        self.reconcile_extra();
        let cfgs = self.build_cfgs();
        let (sr, block) = self.rate_block();
        self.engine.rebuild(cfgs, sr, block);
        self.core.retired.clear();
    }

    /// Stops audio, starts it again with `sess.audio`, prepares every device for the new rate
    /// and block size and rebuilds the engine. On failure: status "Audio device error: ...".
    pub fn restart_audio(&mut self) {
        let (sr, block) = self.rate_block();
        // Empty the engine first so no device is processed while it is prepared again.
        self.engine.rebuild(Vec::new(), sr, block);
        self.audio = None;
        self.core.extra = None;
        match Backend::start(&self.sess.audio, self.engine.clone(), self.midi.clone()) {
            Ok(b) => {
                self.core.no_server = None;
                // An error from an earlier failed start no longer holds.
                if self.status.starts_with("Audio device error: ") {
                    self.status.clear();
                }
                let (sr, block) = (b.info().sr, b.max_block());
                #[cfg(target_os = "linux")]
                self.core.programs.restart(b.client_name());
                self.audio = Some(b);
                for c in &self.chans {
                    device::for_each(&c.live, &mut |d| d.imp.prepare(sr, block));
                }
                #[cfg(target_os = "linux")]
                self.tell_buffer(false);
                self.reopen_midi();
                self.rebuild_engine();
            }
            Err(e) => {
                self.core.programs = programs::Programs::default();
                // Both get better without the user: the server starts, or its devices appear.
                self.core.no_server = (e == crate::audio::NO_SERVER || e == "No output device").then(Instant::now);
                self.status = format!("Audio device error: {e}");
                self.rebuild_engine();
            }
        }
    }

    /// Tells in the status that another program `changed` the buffer size, and takes that back
    /// once the chosen size runs. A session without a choice (0) follows the server silently.
    #[cfg(target_os = "linux")]
    fn tell_buffer(&mut self, changed: bool) {
        let Some(now) = self.audio.as_ref().map(|b| b.info().block) else {
            return;
        };
        let shown = self.core.buffer.take().is_some_and(|s| s == self.status);
        if shown {
            self.status.clear();
        }
        if shown || changed {
            self.core.buffer = buffer_note(self.sess.audio.block, now);
            if let Some(s) = &self.core.buffer {
                self.status = s.clone();
            }
        }
    }

    /// Reconnects the ticked MIDI inputs; sets "MIDI input unavailable: ..." on errors.
    /// Ticked names saved with stray bytes after a NUL are cleaned first and saved back.
    pub fn reopen_midi(&mut self) {
        if crate::midi::clean_port_names(&mut self.sess.midi_in) {
            self.dirty = true;
        }
        // The audio backend owns MIDI input connections.
        let Some(b) = self.audio.as_mut() else { return };
        let errs = b.set_midi_inputs(&self.sess.midi_in);
        if !errs.is_empty() {
            self.status = format!("MIDI input unavailable: {}", errs.join(", "));
        } else if self.status.starts_with("MIDI input unavailable: ") {
            self.status.clear();
        }
    }

    /// Starts a plugin scan on a worker thread (status "Scanning plugins...").
    pub fn start_scan(&mut self) {
        let dirs = self.sess.plugin_dirs.clone();
        self.status = "Scanning plugins...".to_string();
        // A scan still running is detached; its result is lost (plugins-vst2-scan 2.9).
        match std::thread::Builder::new()
            .name("scan".into())
            .spawn(move || crate::plugin::scan::scan(&dirs))
        {
            Ok(h) => {
                self.core.scan = Some(h);
                self.scanning = true;
            }
            Err(e) => eprintln!("bubbleton: cannot start the plugin scan: {e}"),
        }
    }

    /// Loads a device for a description at the current rate and block size.
    pub fn load_device(&self, desc: &PluginDesc) -> Result<DeviceRef, String> {
        if desc.is_rack() {
            // Choice: racks have no device of their own; callers load their chains instead.
            return Err(format!("Could not load {}", desc.name));
        }
        let (sr, block) = self.rate_block();
        device::load(desc, sr, block)
    }

    /// Copies the state of every live device into its description.
    pub fn sync_plugin_states(&mut self) {
        // A strip whose devices are not loaded keeps the states it was loaded with.
        for c in &mut self.chans {
            if c.live.len() == c.s.plugins.len() {
                device::sync_states(&mut c.s.plugins, &c.live);
            }
        }
    }

    /// Saves the session. `force` also collects plugin states first. The states of built-in
    /// devices are always collected: their edits only mark the session dirty, and reading them
    /// needs no plugin call.
    pub fn save_session(&mut self, force: bool) {
        if force || plugin_edited() {
            self.sync_plugin_states();
        } else {
            for c in &mut self.chans {
                if c.live.len() == c.s.plugins.len() {
                    sync_builtin_states(&mut c.s.plugins, &c.live);
                }
            }
        }
        self.write_session();
    }

    /// Writes the session file from the descriptions as they are (no state collection). After a
    /// failure the changes stay marked as unsaved and the status says so at each try.
    fn write_session(&mut self) {
        self.sess.strips = self.chans.iter().map(|c| c.s.clone()).collect();
        let path = self
            .core
            .session_path
            .clone()
            .unwrap_or_else(crate::paths::session_file);
        let saved = persist::save_session_to(&path, &self.sess);
        self.sess.strips.clear();
        self.last_save = Instant::now();
        let told = self.core.save_error.take();
        match saved {
            Ok(()) => {
                self.dirty = false;
                clear_plugin_edited();
                if told.is_some_and(|t| t == self.status) {
                    self.status.clear();
                }
            }
            Err(e) => {
                self.dirty = true;
                self.status = format!("Could not save the session, will try again: {e}");
                self.core.save_error = Some(self.status.clone());
            }
        }
    }

    /// Saves the current mixer as preset `name` (status "Saved preset '...'").
    pub fn save_preset(&mut self, name: &str) {
        self.sync_plugin_states();
        let p = Preset {
            strips: self.chans.iter().map(|c| c.s.clone()).collect(),
            maps: self.sess.maps.clone(),
        };
        match persist::save_preset(name, &p) {
            Ok(()) => {
                self.status = format!("Saved preset '{name}'");
                self.sess.preset = name.to_string();
                self.dirty = true;
            }
            Err(e) => self.status = format!("Could not save preset: {e}"),
        }
    }

    /// Loads preset `name`: replaces strips and maps, loads its plugins on the loader thread.
    pub fn load_preset(&mut self, name: &str) {
        let path = crate::paths::presets_dir().join(format!("{name}.json"));
        match persist::open_preset(&path) {
            Ok((p, notice)) => {
                self.core.notice = notice;
                self.apply_preset(name, p);
            }
            Err(e) => self.status = e,
        }
    }

    /// Append a saved rack to a strip, preserving the unloaded slots of inactive chains.
    pub fn load_rack(&mut self, strip: usize, path: &Path) {
        let rack = match persist::load_rack_desc(path) {
            Ok(rack) => rack,
            Err(e) => {
                // The persistence reader already prefixes I/O and JSON errors.
                self.status = if e == "Not a Bubbleton rack" || e.starts_with("Could not load rack: ") {
                    e
                } else {
                    format!("Could not load rack: {e}")
                };
                return;
            }
        };
        let (sr, block) = self.rate_block();
        let Some(active) = self.chans.get(strip).map(|ch| ch.s.active) else {
            return;
        };
        let descs = std::slice::from_ref(&rack);
        let mut errors = Vec::new();
        // Its plugins are loaded on the loader thread, which then tells what is missing.
        let plugins = device::wants_plugin(descs, active);
        let live = device::load_builtins_active(descs, active, sr, block, &mut errors);
        record_builtin_failures(descs, &live, active, &mut self.missing_plugins, &mut Vec::new());
        if plugins {
            retry_plugins(descs, &mut self.missing_plugins);
            self.request_load(LoadWhy::Slots(SlotWhy::Rack(rack.name.clone(), errors)));
        } else {
            self.status = rack_status(&rack.name, &errors);
        }
        let Some(ch) = self.chans.get_mut(strip) else { return };
        let dev = ch.s.plugins.len();
        ch.s.plugins.push(rack);
        ch.live.extend(live);
        self.dev_ui.selection = Default::default();
        self.devsel = Some(DevLoc {
            strip,
            dev,
            chain: None,
        });
        self.touch_structure();
    }

    /// Handle a dropped file using the most recently attached window, if any.
    pub fn dropped_file(&mut self, path: &Path) {
        let ctx = self.core.ctx.clone().unwrap_or_default();
        super::frame::dropped_file(self, &ctx, path);
    }

    /// Exit: save the session (plugin states collected first), stop audio (MIDI inputs go
    /// with it), empty the engine, close editors, then drop every device, in strip order.
    ///
    /// On Linux, slow plugin calls are bounded. On macOS plugin calls run on the
    /// AppKit main thread, so waiting here for a worker to dispatch back would deadlock.
    ///
    /// Choice, differing from app-shell 2.11 step 3: the session is saved even while plugins
    /// are loading. Strips whose devices are not loaded yet keep the states read from the
    /// file (`sync_plugin_states` skips them), so nothing half-loaded is written, and the
    /// changes made meanwhile (faders, names, strips, preset name) are not lost.
    pub fn shutdown(&mut self) {
        self.core.programs = programs::Programs::default();
        #[cfg(target_os = "macos")]
        self.sync_plugin_states();
        #[cfg(target_os = "linux")]
        {
            // A strip whose devices are not loaded keeps the states it was loaded with.
            let chains: Vec<(&mut [PluginDesc], &[Live])> = self
                .chans
                .iter_mut()
                .filter(|c| c.live.len() == c.s.plugins.len())
                .map(|c| (c.s.plugins.as_mut_slice(), c.live.as_slice()))
                .collect();
            let late = device::sync_states_until(chains, EXIT_STATE_WAIT);
            if !late.is_empty() {
                crate::shell::STUCK.store(true, std::sync::atomic::Ordering::SeqCst);
                eprintln!(
                    "bubbleton: no state from {} within {} s; the session keeps their last saved state",
                    late.join(", "),
                    EXIT_STATE_WAIT.as_secs()
                );
            }
        }
        self.write_session();
        if let Some(e) = &self.core.save_error {
            // Once more, for a disk that was only busy or full for a moment. The file of the
            // last save that worked is still there if this fails too.
            eprintln!("bubbleton: {e}");
            std::thread::sleep(EXIT_SAVE_RETRY);
            self.write_session();
            if self.core.save_error.is_some() {
                eprintln!("bubbleton: the changes since the last save are lost");
            }
        }

        if let Some(b) = self.audio.take()
            && crate::util::run_bounded("audio stop", EXIT_AUDIO_WAIT, move || drop(b)).is_none()
        {
            crate::shell::STUCK.store(true, std::sync::atomic::Ordering::SeqCst);
            eprintln!(
                "bubbleton: the audio server did not close the client within {} s; not waiting",
                EXIT_AUDIO_WAIT.as_secs()
            );
        }
        // The mapping thread lives on and holds the engine, and the engine holds every
        // device: an empty engine and empty live lists let the devices be released now
        // (plugins get their close calls) instead of never.
        let (sr, block) = self.rate_block();
        if !self.engine.try_rebuild(Vec::new(), sr, block, EXIT_ENGINE_WAIT) {
            crate::shell::STUCK.store(true, std::sync::atomic::Ordering::SeqCst);
            eprintln!(
                "bubbleton: the audio engine stayed busy for {} s; devices are not released",
                EXIT_ENGINE_WAIT.as_secs()
            );
            return;
        }
        let lives: Vec<Vec<Live>> = self.chans.iter_mut().map(|c| std::mem::take(&mut c.live)).collect();
        let history = std::mem::take(&mut self.core.history);
        let release = move || {
            drop(history);
            for l in &lives {
                device::close_editors(l);
            }
            drop(lives);
            #[cfg(target_os = "linux")]
            crate::plugin::isolated::wait_closed();
        };
        #[cfg(target_os = "macos")]
        release();
        #[cfg(target_os = "linux")]
        if crate::util::run_bounded("release devices", EXIT_DEVICE_WAIT, release).is_none() {
            crate::shell::STUCK.store(true, std::sync::atomic::Ordering::SeqCst);
            eprintln!(
                "bubbleton: plugins did not close within {} s; not waiting",
                EXIT_DEVICE_WAIT.as_secs()
            );
        }
    }

    // ---- private -------------------------------------------------------------------------

    /// Rate and largest block devices are prepared for: of the running audio, else of the settings (0 = 48000 / 128).
    pub(super) fn rate_block(&self) -> (f64, usize) {
        match &self.audio {
            Some(b) => (b.info().sr, b.max_block()),
            None => {
                let sr = if self.sess.audio.sr == 0 {
                    48000.0
                } else {
                    self.sess.audio.sr as f64
                };
                let block = if self.sess.audio.block == 0 {
                    128
                } else {
                    self.sess.audio.block
                };
                (sr, block)
            }
        }
    }

    /// One engine configuration per channel, in strip order.
    fn build_cfgs(&self) -> Vec<StripCfg> {
        self.chans.iter().map(|c| strip_cfg(c, self.audio.as_ref())).collect()
    }

    /// Makes the backend's extra devices match what the strips name (only when it changed).
    fn reconcile_extra(&mut self) {
        let Some(b) = self.audio.as_mut() else { return };
        let strips: Vec<&Strip> = self.chans.iter().map(|c| &c.s).collect();
        // The device really in use (the backend falls back when the saved one is missing).
        let main_out = b.info().out_name.clone();
        let wanted = wanted_extra(&strips, &self.sess.audio.wasapi_in, &main_out);
        if self.core.extra.as_ref() != Some(&wanted) {
            #[cfg(target_os = "linux")]
            {
                let mut groups: Vec<_> = wanted
                    .iter()
                    .map(|(name, input)| (name.clone(), *input, vec![]))
                    .collect();
                for s in &strips {
                    for dir in [Dir::Play, Dir::Rec] {
                        if dir.active(s)
                            && let Some(serials) = self.core.programs.view.ports.get(&(s.win, dir))
                        {
                            groups.push((programs::node_name(s.win, dir), dir == Dir::Play, serials.clone()));
                        }
                    }
                }
                b.set_extra_ports(&groups);
            }
            #[cfg(not(target_os = "linux"))]
            b.set_extra(&wanted);
            self.core.extra = Some(wanted);
        }
    }

    /// Replaces the mixer with a preset and queues its plugins for loading.
    fn apply_preset(&mut self, name: &str, p: Preset) {
        self.checkpoint();
        // The entry the load records brings back other strips: they start fresh on Undo too.
        self.core.history.fresh_next = true;
        for c in &self.chans {
            device::close_editors(&c.live);
        }
        let mut strips = p.strips;
        model::repair(&mut strips);
        self.chans = strips.into_iter().map(Channel::new).collect();
        // The preset's strips are new strips, even those with the id of a strip they replace:
        // the engine is emptied first, so that installing them carries none of the old strips'
        // ramps, held notes or loudness over (`Engine::install` keeps those by id and kind).
        let (sr, block) = self.rate_block();
        self.engine.rebuild(Vec::new(), sr, block);
        self.sess.maps = p.maps;
        self.sel = vec![0];
        self.cur = 0;
        self.devsel = None;
        self.dev_ui = Default::default();
        self.rename = None;
        self.armed = None;
        // Choice: an open browser would target a strip of the old list.
        super::browser::close(self);
        // The Save Rack dialog names a rack of the old list, perhaps by a strip index and id
        // the preset reuses.
        self.dialog_ui.save_rack = None;
        self.sess.preset = name.to_string();
        self.touch_structure();
        self.request_load(LoadWhy::Preset(name.to_string()));
    }

    /// The empty slots that should hold a device, are not known to be missing and whose
    /// description passes `pick`, in strip and list order.
    fn restore_jobs(&self, pick: impl Fn(&PluginDesc) -> bool) -> Vec<Restored> {
        let mut jobs = Vec::new();
        let missing = &self.missing_plugins;
        let wanted = |p: &PluginDesc| !p.is_rack() && !missing.contains(&p.path) && pick(p);
        for (strip, ch) in self.chans.iter().enumerate() {
            let Some(live) = live_of(ch) else { continue };
            let strip_id = ch.s.id;
            for (dev, (desc, slot)) in ch.s.plugins.iter().zip(live).enumerate() {
                match slot {
                    Live::Unloaded if wanted(desc) && device::should_load(ch.s.active, desc.enabled, true, true) => {
                        jobs.push(Restored {
                            strip,
                            strip_id,
                            dev,
                            chain: None,
                            desc: desc.clone(),
                        })
                    }
                    Live::Rack(chains) => {
                        let Some(cs) = &desc.chains else { continue };
                        for (c, (chain, devs)) in cs.iter().zip(chains).enumerate() {
                            for (i, (p, d)) in chain.plugins.iter().zip(devs).enumerate() {
                                if d.is_none()
                                    && wanted(p)
                                    && device::should_load(ch.s.active, p.enabled, desc.enabled, chain.active)
                                {
                                    jobs.push(Restored {
                                        strip,
                                        strip_id,
                                        dev,
                                        chain: Some((c, i)),
                                        desc: p.clone(),
                                    });
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        jobs
    }

    /// After Undo or Redo put back devices that are not loaded: when a plugin is among them,
    /// they are loaded on the loader thread behind "LOADING PLUGINS...", as a preset's are,
    /// so a slow or hung plugin cannot hold the window. Built-ins alone load at once in the
    /// next engine flush. Returns whether a load was queued.
    pub(super) fn load_restored(&mut self, redo: bool) -> bool {
        let plugin = |p: &PluginDesc| !device::is_builtin(&p.path);
        if self.restore_jobs(plugin).is_empty() {
            return false;
        }
        self.request_load(LoadWhy::Slots(SlotWhy::Restore(redo)));
        true
    }

    /// Fills, on the loader thread, the plugin slots an edit has just left empty (Paste,
    /// Duplicate), forgetting earlier failures of those plugins.
    pub(super) fn load_added(&mut self, descs: &[PluginDesc]) {
        retry_plugins(descs, &mut self.missing_plugins);
        if !self.slots_queued() {
            self.request_load(LoadWhy::Slots(SlotWhy::Edit));
        }
    }

    /// Inserts devices once the loader thread has loaded them (see `ops::insert_devices`).
    pub(super) fn load_insert(&mut self, insert: super::ops::PendingInsert) {
        self.request_load(LoadWhy::Insert(insert));
    }

    /// True when a slot load is waiting or running: it fills every empty slot it finds.
    fn slots_queued(&self) -> bool {
        let slots = |w: &LoadWhy| matches!(w, LoadWhy::Slots(_));
        self.core.pending.iter().any(slots) || self.core.loader.as_ref().is_some_and(|l| slots(&l.why))
    }

    /// Queues a load. A session or preset load replaces every strip: it supersedes the loads
    /// before it, waiting or running.
    fn request_load(&mut self, why: LoadWhy) {
        if matches!(why, LoadWhy::Start | LoadWhy::Preset(_)) {
            self.core.pending.clear();
            self.core.epoch += 1;
        }
        self.core.pending.push_back(why);
        self.loading = true;
    }

    fn shape(&self) -> Vec<(u32, Vec<String>)> {
        self.chans
            .iter()
            .map(|c| (c.s.id, c.s.plugins.iter().map(|p| p.path.clone()).collect()))
            .collect()
    }

    /// Installs a finished load, or starts a pending one (not before the second tick, so the
    /// window paints "LOADING PLUGINS..." first).
    fn poll_loader(&mut self) {
        if self.core.loader.as_ref().is_some_and(|l| l.handle.is_finished())
            && let Some(l) = self.core.loader.take()
        {
            let res = l.handle.join();
            // A stale load is dropped: a session or preset load replaced its strips.
            if l.epoch == self.core.epoch {
                let slots = matches!(l.why, LoadWhy::Slots(_));
                let insert = matches!(l.why, LoadWhy::Insert(_));
                match res {
                    // An insert finds its strip by id.
                    Ok(result) if insert => self.install(result, l.why, l.rate),
                    Ok(result) if l.shape == self.shape() && (slots || result.lives.len() == self.chans.len()) => {
                        self.install(result, l.why, l.rate);
                    }
                    Ok(_) => self.core.pending.push_front(l.why),
                    // Each slot's or inserted device's load is caught on its own; nothing to mark.
                    Err(_) if slots || insert => self.finish_load(Vec::new(), l.why),
                    Err(_) => {
                        // A panicking plugin load: mark everything missing rather than retry.
                        for c in &mut self.chans {
                            self.missing_plugins.extend(c.s.plugins.iter().map(|p| p.path.clone()));
                            c.live =
                                c.s.plugins
                                    .iter()
                                    .map(|_| Live::Missing("Could not load".into()))
                                    .collect();
                        }
                        self.finish_load(Vec::new(), l.why);
                    }
                }
            }
        }
        if self.core.loader.is_none()
            && self.core.ticks >= 2
            && let Some(why) = self.core.pending.pop_front()
        {
            self.spawn_loader(why);
        }
        self.loading = self.core.loader.is_some() || !self.core.pending.is_empty();
    }

    fn spawn_loader(&mut self, why: LoadWhy) {
        let rate = self.rate_block();
        let shape = self.shape();
        let work: Box<dyn FnOnce() -> LoadResult + Send> = match &why {
            LoadWhy::Slots(_) => {
                let jobs = self.restore_jobs(|_| true);
                if jobs.is_empty() {
                    self.finish_load(Vec::new(), why);
                    return;
                }
                Box::new(move || {
                    let mut result = LoadResult::default();
                    for job in jobs {
                        // One plugin that panics while loading leaves the others to load.
                        let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            device::load(&job.desc, rate.0, rate.1)
                        }))
                        .unwrap_or_else(|_| Err("Could not load".into()));
                        let live = match loaded {
                            Ok(dev) => Live::Dev(dev),
                            Err(e) => {
                                result.missing.insert(job.desc.path.clone());
                                result.failed.push(job.desc.name.clone());
                                result.errors.push(format!("{}: {e}", job.desc.name));
                                Live::Missing(e)
                            }
                        };
                        result.restored.push((job, live));
                    }
                    result
                })
            }
            LoadWhy::Insert(insert) => {
                let insert = insert.clone();
                Box::new(move || {
                    let mut result = LoadResult::default();
                    for mut desc in insert.devices {
                        let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            super::ops::load_inserted(&mut desc, insert.active, rate)
                        }))
                        .unwrap_or_else(|_| super::ops::Inserted::failed("Could not load"));
                        result.inserted.push((desc, loaded));
                    }
                    result
                })
            }
            LoadWhy::Start | LoadWhy::Preset(_) => {
                // Devices already live (a load started again after the strips changed) are
                // loaded from their current state, not from the one they were first loaded with.
                self.sync_plugin_states();
                let descs: Vec<_> = self.chans.iter().map(|c| (c.s.active, c.s.plugins.clone())).collect();
                Box::new(move || {
                    let mut errors = Vec::new();
                    let mut result = LoadResult::default();
                    for (active, plugins) in descs {
                        let live = device::load_chain_active(&plugins, active, rate.0, rate.1, &mut errors);
                        record_failures(&plugins, &live, active, &mut result.missing, &mut result.failed);
                        result.lives.push(live);
                    }
                    result
                })
            }
        };
        match std::thread::Builder::new().name("plugin loader".into()).spawn(work) {
            Ok(handle) => {
                self.core.loader = Some(Loader {
                    handle,
                    why,
                    shape,
                    rate,
                    epoch: self.core.epoch,
                })
            }
            Err(e) => {
                eprintln!("bubbleton: cannot start the plugin loader: {e}");
                self.finish_load(Vec::new(), why);
            }
        }
    }

    fn install(&mut self, result: LoadResult, why: LoadWhy, rate: (f64, usize)) {
        let now = self.rate_block();
        if let LoadWhy::Insert(insert) = &why {
            let mut devices = result.inserted;
            if now != rate {
                for (_, loaded) in &mut devices {
                    loaded.prepare(now);
                }
            }
            // The strip may have moved; one that is gone takes nothing.
            let strip = match self.chans.get(insert.target.strip) {
                Some(ch) if ch.s.id == insert.strip_id => Some(insert.target.strip),
                _ => self.chans.iter().position(|ch| ch.s.id == insert.strip_id),
            };
            if let Some(strip) = strip {
                let target = super::BrowserTarget { strip, ..insert.target };
                super::ops::insert_loaded(self, target, insert.gap, devices);
                super::ops::fix_refs(self);
            }
            self.finish_load(Vec::new(), why);
            return;
        }
        if matches!(why, LoadWhy::Slots(_)) {
            for (job, live) in result.restored {
                if let Live::Dev(d) = &live {
                    self.missing_plugins.remove(&job.desc.path);
                    if now != rate {
                        d.imp.prepare(now.0, now.1);
                    }
                }
                // The slot must still be the empty one the job was made for: edits made
                // during the load may have moved or filled it.
                let Some(ch) = self.chans.get_mut(job.strip).filter(|ch| ch.s.id == job.strip_id) else {
                    continue;
                };
                if ch.live.len() != ch.s.plugins.len() {
                    continue;
                }
                let (Some(desc), Some(slot)) = (ch.s.plugins.get(job.dev), ch.live.get_mut(job.dev)) else {
                    continue;
                };
                let same = |p: &PluginDesc| p.path == job.desc.path && p.uid == job.desc.uid;
                match (job.chain, slot) {
                    (None, slot @ Live::Unloaded) if same(desc) => *slot = live,
                    (Some((c, i)), Live::Rack(chains)) => {
                        let path = desc.chains.as_ref().and_then(|cs| cs.get(c)?.plugins.get(i));
                        if let Some(empty @ None) = chains.get_mut(c).and_then(|devs| devs.get_mut(i))
                            && path.is_some_and(same)
                            && let Live::Dev(d) = live
                        {
                            *empty = Some(d);
                        }
                    }
                    _ => {}
                }
            }
            self.missing_plugins.extend(result.missing);
            let failed = match why {
                // The rack wording names each device with its error.
                LoadWhy::Slots(SlotWhy::Rack(..)) => result.errors,
                _ => result.failed,
            };
            self.finish_load(failed, why);
            return;
        }
        self.missing_plugins = result.missing;
        for (c, live) in self.chans.iter_mut().zip(result.lives) {
            if now != rate {
                device::for_each(&live, &mut |d| d.imp.prepare(now.0, now.1));
            }
            // Instances replaced by a new load: their editor windows go with them.
            device::close_editors(&c.live);
            c.live = live;
        }
        self.finish_load(result.failed, why);
    }

    /// Status text and engine/audio start after a load.
    fn finish_load(&mut self, failed: Vec<String>, why: LoadWhy) {
        self.loading = self.core.loader.is_some() || !self.core.pending.is_empty();
        let notice = match &why {
            LoadWhy::Start | LoadWhy::Preset(_) => self.core.notice.clone(),
            _ => None,
        };
        // The loader followed the on/off states of when it started: devices switched on since
        // are loaded before the engine is built from the list.
        self.sync_unloaded_devices();
        let list = failed.join(", ");
        match why {
            LoadWhy::Start => {
                if !failed.is_empty() {
                    // Choice: the session has no name, so the Duplicate wording is used.
                    self.status = format!("Could not load: {list}");
                }
                self.restart_audio();
            }
            LoadWhy::Preset(name) => {
                self.status = if failed.is_empty() {
                    format!("Loaded preset '{name}'")
                } else {
                    format!("Loaded '{name}', could not load: {list}")
                };
                self.rebuild_engine();
            }
            LoadWhy::Slots(SlotWhy::Restore(redo)) => {
                self.status = match (failed.is_empty(), redo) {
                    (true, false) => "Undone (Ctrl+Y to redo)".into(),
                    (true, true) => "Redone".into(),
                    (false, false) => format!("Undone, could not load: {list}"),
                    (false, true) => format!("Redone, could not load: {list}"),
                };
                self.rebuild_engine();
            }
            LoadWhy::Slots(SlotWhy::Edit) => {
                if !failed.is_empty() {
                    self.status = format!("Could not load: {list}");
                }
                self.rebuild_engine();
            }
            LoadWhy::Slots(SlotWhy::Rack(name, mut errors)) => {
                errors.extend(failed);
                self.status = rack_status(&name, &errors);
                self.rebuild_engine();
            }
            // `ops::insert_loaded` told the outcome.
            LoadWhy::Insert(_) => self.rebuild_engine(),
        }
        // Lost settings matter most, and the tiles show what did not load.
        if let Some(notice) = notice {
            self.status = notice;
        }
        self.checkpoint();
    }

    fn poll_scan(&mut self) {
        if !self.core.scan.as_ref().is_some_and(|h| h.is_finished()) {
            return;
        }
        let Some(h) = self.core.scan.take() else { return };
        self.scanning = false;
        // A panicked scan changes nothing (plugins-vst2-scan 2.9).
        if let Ok(list) = h.join() {
            // The first scan after a lost session must not hide the news of it.
            if self.core.notice.as_ref() != Some(&self.status) {
                self.status = list.status();
            }
            self.sess.plugins = list.entries;
            self.dirty = true;
        }
    }

    /// Target text for status lines ("(deleted)" when the strip is gone).
    fn target_name(&self, t: Target) -> String {
        let Some(c) = self.chans.iter().find(|c| c.s.id == t.strip()) else {
            return "(deleted)".to_string();
        };
        let dev = match t {
            Target::DevOn(_, i) => c.s.plugins.get(i as usize).map_or("", |p| p.name.as_str()),
            _ => "",
        };
        midi::target_text(t, &c.s.name, "", dev)
    }

    /// Names, once, a device whose invalid audio the engine had to remove.
    fn invalid_audio_tick(&mut self) {
        let found = self
            .chans
            .iter()
            .find_map(|c| device::newly_invalid(&c.live).map(|dev| (dev, &c.s.name)));
        if let Some((dev, strip)) = found {
            self.status = format!(
                "{dev} on {strip} put out invalid audio, which was removed. If it stays silent, switch it off and on."
            );
        }
    }

    /// MIDI messages for the UI: learning in Map Mode, else mappings applied to the model.
    fn midi_tick(&mut self) {
        self.midi.map_mode.store(self.map_mode, Ordering::Relaxed);
        let msgs = self.midi.take_ui();
        if msgs.is_empty() {
            return;
        }
        self.last_midi = Some(Instant::now());
        for [status, d1, d2] in msgs {
            if !midi::is_learnable(status, d2) {
                continue;
            }
            if self.map_mode {
                self.learn(status, d1);
            } else {
                self.apply_maps(status, d1, d2);
            }
        }
    }

    fn learn(&mut self, status: u8, d1: u8) {
        let msg = [status, d1];
        let Some(t) = self.armed else {
            self.status = midi::received_text(msg);
            return;
        };
        // A control has at most one message; other controls on the same message stay.
        self.sess.maps.retain(|m| m.target != t);
        self.sess.maps.push(Map {
            msg,
            target: t,
            min: 0.0,
            max: 1.0,
        });
        self.status = midi::mapped_text(msg, &self.target_name(t));
        self.dirty = true;
    }

    fn apply_maps(&mut self, status: u8, d1: u8, d2: u8) {
        let found: Vec<Map> = self
            .sess
            .maps
            .iter()
            .filter(|m| midi::matches(m, status, d1))
            .copied()
            .collect();
        let mut any = false;
        for m in &found {
            let Some(c) = self.chans.iter_mut().find(|c| c.s.id == m.target.strip()) else {
                continue;
            };
            match midi::apply_to_strip(&mut c.s, m, status, d2) {
                midi::Applied::Nothing => {}
                midi::Applied::Strip => any = true,
                midi::Applied::Device(i) => {
                    // A rack's enable reaches the engine through the sync.
                    if let (Some(Live::Dev(d)), Some(p)) = (c.live.get(i), c.s.plugins.get(i)) {
                        d.set_on(p.enabled);
                    }
                    any = true;
                }
            }
        }
        if any {
            self.core.history.midi_change = Some(Instant::now());
            self.touch();
        }
    }
}

/// Run a file-writing test in a child so HOME and the global theme stay private to that test.
#[cfg(test)]
pub(super) fn isolated_home() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("BUBBLETON_UI_TEST_HOME") {
        return Some(dir.into());
    }
    let thread = std::thread::current();
    let test = thread.name().unwrap();
    let dir = std::env::temp_dir().join(format!("bubbleton-{test}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test])
        .env("BUBBLETON_UI_TEST_HOME", &dir)
        .env("HOME", &dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .status()
        .unwrap();
    let _ = std::fs::remove_dir_all(dir);
    assert!(status.success());
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind;

    #[test]
    fn only_a_new_install_gets_night() {
        if isolated_home().is_none() {
            return;
        }
        let theme = super::super::style::theme;
        // An older session that never picked a theme keeps the look it had.
        let mut sess = Session::default();
        assert!(!start_theme(&mut sess, true));
        assert_eq!((theme(), sess.theme.as_str()), (Theme::CLASSIC_DARK, ""));
        assert!(!crate::paths::theme_file().exists());
        // A new install gets Night, and still has it at the next start.
        assert!(start_theme(&mut sess, false));
        assert_eq!((theme(), sess.theme.as_str()), (Theme::NIGHT, "Night"));
        super::super::style::set_theme(Theme::DEFAULT);
        assert!(!start_theme(&mut sess, true));
        assert_eq!(theme(), Theme::NIGHT);
        // A saved theme always wins.
        persist::save_theme(&Theme::WARM_DARK).unwrap();
        assert!(!start_theme(&mut Session::default(), false));
        assert_eq!(theme(), Theme::WARM_DARK);
    }

    #[test]
    fn reopening_midi_cleans_the_ticked_names() {
        let mut app = App::blank(Session {
            midi_in: vec!["Pad\0junk".into(), "Keys".into(), "Pad".into()],
            ..Session::default()
        });
        app.reopen_midi();
        assert_eq!(app.sess.midi_in, ["Pad", "Keys"]);
        assert!(app.dirty);
        app.dirty = false;
        app.reopen_midi();
        assert!(!app.dirty);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn another_buffer_size_is_told_unless_none_was_chosen() {
        assert_eq!(
            buffer_note(128, 512).unwrap(),
            "Another program set the buffer to 512 samples. Your 128 samples return when it lets go."
        );
        assert_eq!(buffer_note(128, 128), None);
        assert_eq!(buffer_note(0, 512), None);
    }

    fn default_app() -> App {
        App::blank(Session::default())
    }

    #[test]
    fn save_rule() {
        let s = Duration::from_secs;
        assert!(!save_due(true, false, s(2) - Duration::from_nanos(1)));
        assert!(save_due(true, false, s(2)));
        assert!(save_due(true, false, s(2) + Duration::from_nanos(1)));
        assert!(!save_due(false, false, s(100)));
        assert!(!save_due(false, true, s(5)));
        assert!(save_due(false, true, Duration::from_millis(5001)));
        assert!(save_due(true, true, Duration::from_millis(2001)));
    }

    #[test]
    fn cfgs_default_session() {
        let app = default_app();
        let cfgs = app.build_cfgs();
        assert_eq!(cfgs.len(), 5);
        let kinds: Vec<Kind> = cfgs.iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            vec![Kind::Track, Kind::Track, Kind::Return, Kind::Return, Kind::Master]
        );
        assert_eq!(cfgs.iter().map(|c| c.id).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5]);
        assert_eq!(cfgs[0].sends, vec![-70.0, -70.0]);
        assert!(cfgs[2].sends.is_empty());
        assert_eq!(cfgs[1].input, Input::Stereo(1));
        assert_eq!(cfgs[4].out, Out::Ext(Input::Stereo(0)));
        assert!(
            cfgs.iter()
                .all(|c| c.slots.is_empty() && c.in_ports == Ports::default())
        );
        assert!(std::sync::Arc::ptr_eq(&cfgs[0].meter, &app.chans[0].meter));
    }

    #[test]
    fn cfgs_reference_session() {
        let mut sess = Session::default();
        let mut midi = model::Strip::new(Kind::Track, "Synth", 2, 2);
        midi.id = 9;
        midi.midi = Some(0);
        midi.plugins
            .push(PluginDesc::builtin(model::BUILTIN_LIMITER, "Limiter"));
        sess.strips.insert(0, midi);
        let app = App::blank(sess.clone());
        let cfgs = app.build_cfgs();
        assert_eq!(cfgs.len(), app.chans.len());
        for (c, s) in cfgs.iter().zip(&app.chans) {
            assert_eq!(c.id, s.s.id);
            assert_eq!(c.kind, s.s.kind);
            assert_eq!(c.sends, s.s.sends);
            assert_eq!(c.slots.len(), s.s.plugins.len());
            // Nothing is loaded in a blank app: every slot is empty.
            assert!(c.slots.iter().all(|x| matches!(x, Slot::Empty)));
            assert_eq!(c.midi, if s.s.is_midi() { s.s.midi } else { None });
        }
        // The engine accepts the list, and a sync of the same list matches it.
        app.engine.rebuild(app.build_cfgs(), 48000.0, 128);
        assert!(app.engine.sync(&app.build_cfgs()));
    }

    #[test]
    fn cfg_slot_shapes_with_live_devices() {
        let mut app = default_app();
        let lim = PluginDesc::builtin(model::BUILTIN_LIMITER, "Limiter");
        let mut rack = PluginDesc::rack();
        if let Some(ch) = rack.chains.as_mut() {
            let mut off = PluginDesc::builtin(model::BUILTIN_UTILITY, "Utility");
            off.enabled = false;
            ch[0].plugins = vec![lim.clone(), off];
            ch[0].vol = -6.0;
            ch.push(model::ChainDesc::new("Chain 2"));
        }
        let missing = PluginDesc::builtin("builtin:nope", "Nope");
        app.chans[0].s.plugins = vec![lim.clone(), rack.clone(), missing.clone()];
        let mut errs = Vec::new();
        app.chans[0].live = device::load_chain(&app.chans[0].s.plugins, 48000.0, 128, &mut errs);
        let mut failed = Vec::new();
        record_failures(
            &app.chans[0].s.plugins,
            &app.chans[0].live,
            true,
            &mut app.missing_plugins,
            &mut failed,
        );
        assert_eq!(failed, vec!["Nope".to_string()]);
        let cfgs = app.build_cfgs();
        let s = &cfgs[0].slots;
        assert_eq!(s.len(), 3);
        assert!(matches!(s[0], Slot::Dev(_)));
        match &s[1] {
            Slot::Rack { enabled, chains } => {
                assert!(*enabled);
                assert_eq!(chains.len(), 2);
                assert_eq!(chains[0].devs.len(), 2);
                assert_eq!(chains[0].vol, -6.0);
                assert!(!chains[0].devs[1].is_on());
                assert!(chains[1].devs.is_empty());
            }
            _ => panic!("rack expected"),
        }
        assert!(matches!(s[2], Slot::Empty));
        // Device::enabled follows the description on every build.
        app.chans[0].s.plugins[0].enabled = false;
        let _ = app.build_cfgs();
        let Live::Dev(d) = &app.chans[0].live[0] else { panic!() };
        assert!(!d.is_on());
    }

    #[test]
    fn extra_devices() {
        let mut a = Strip::new(Kind::Track, "A", 0, 0);
        a.in_dev = "Mic".into();
        let mut b = Strip::new(Kind::Track, "B", 0, 0);
        b.in_dev = "Mic".into();
        b.out = Out::Ext(Input::Stereo(0));
        b.out_dev = "Phones".into();
        let mut c = Strip::new(Kind::Track, "C", 0, 0);
        c.in_dev = "Off".into();
        c.input = Input::None;
        let mut d = Strip::new(Kind::Track, "D", 0, 0);
        d.in_dev = "Keys".into();
        d.midi = Some(0);
        let mut e = Strip::new(Kind::Return, "E", 0, 0);
        e.out_dev = "Unused".into();
        let w = wanted_extra(&[&a, &b, &c, &d, &e], "", "");
        assert_eq!(w, vec![("Mic".to_string(), true), ("Phones".to_string(), false)]);
        assert!(wanted_extra(&[&a], "Mic", "").is_empty());

        // Only tracks read an input (audio-devices 2.7); any kind may output to a device.
        let mut f = Strip::new(Kind::Group, "F", 0, 0);
        f.input = Input::Mono(0);
        f.in_dev = "GroupIn".into();
        let mut g = Strip::new(Kind::Return, "G", 0, 0);
        g.input = Input::Stereo(0);
        g.in_dev = "ReturnIn".into();
        g.out = Out::Ext(Input::Stereo(1));
        g.out_dev = "ReturnOut".into();
        assert_eq!(wanted_extra(&[&f, &g], "", ""), vec![("ReturnOut".to_string(), false)]);

        // The main output is the device really opened (`Info::out_name`): when the saved one is
        // missing and the backend fell back, a strip naming the fallback uses the main ports,
        // and a strip naming the missing one asks for an extra group (which will not open).
        let mut h = Strip::new(Kind::Track, "H", 0, 0);
        h.out = Out::Ext(Input::Stereo(0));
        h.out_dev = "Fallback Sink".into();
        let mut i = h.clone();
        i.out_dev = "Saved Sink".into();
        assert_eq!(
            wanted_extra(&[&h, &i], "", "Fallback Sink"),
            vec![("Saved Sink".to_string(), false)]
        );
    }

    #[test]
    fn live_not_parallel_to_descs_is_not_used() {
        let mut app = default_app();
        let mut lim = PluginDesc::builtin(model::BUILTIN_LIMITER, "Limiter");
        lim.state = "abcd".into();
        app.chans[0].s.plugins = vec![lim.clone(), lim.clone()];
        let mut errs = Vec::new();
        app.chans[0].live = device::load_chain(&app.chans[0].s.plugins[..1], 48000.0, 128, &mut errs);
        let cfgs = app.build_cfgs();
        assert_eq!(cfgs[0].slots.len(), 2);
        assert!(cfgs[0].slots.iter().all(|s| matches!(s, Slot::Empty)));
        app.sync_plugin_states();
        assert!(app.chans[0].s.plugins.iter().all(|p| p.state == "abcd"));
        // Parallel again: used, and the state is the device's own.
        app.chans[0].s.plugins.truncate(1);
        assert!(matches!(app.build_cfgs()[0].slots[0], Slot::Dev(_)));
        app.sync_plugin_states();
        assert_ne!(app.chans[0].s.plugins[0].state, "abcd");
    }

    #[test]
    fn missing_plugins_keep_their_state_when_saved() {
        let mut app = default_app();
        let win = PluginDesc {
            uid: 0,
            path: r"C:\Program Files\Common Files\VST3\Pro-Q 3.vst3".into(),
            cid: "72C4DB717A4D459AB97E51745D84B39D".into(),
            name: "Pro-Q 3".into(),
            enabled: true,
            state: "0a0b".into(),
            chains: None,
            sidechain: None,
            folded: false,
        };
        let mut rack = PluginDesc::rack();
        if let Some(c) = rack.chains.as_mut() {
            c[0].plugins.push(win.clone());
        }
        app.chans[0].s.plugins = vec![win.clone(), rack.clone()];
        let mut errs = Vec::new();
        app.chans[0].live = device::load_chain(&app.chans[0].s.plugins, 48000.0, 128, &mut errs);
        assert!(matches!(app.chans[0].live[0], Live::Missing(_)));
        let mut failed = Vec::new();
        record_failures(
            &app.chans[0].s.plugins,
            &app.chans[0].live,
            true,
            &mut app.missing_plugins,
            &mut failed,
        );
        assert_eq!(failed, vec!["Pro-Q 3".to_string(), "Pro-Q 3".to_string()]);
        app.sync_plugin_states();
        assert_eq!(app.chans[0].s.plugins, vec![win, rack]);
        let cfgs = app.build_cfgs();
        assert!(matches!(cfgs[0].slots[0], Slot::Empty));
        match &cfgs[0].slots[1] {
            Slot::Rack { chains, .. } => assert!(chains[0].devs.is_empty()),
            _ => panic!("rack expected"),
        }
    }

    /// Runs the engine on two blocks of constant input 0.5 on channels 1/2 and returns the peak
    /// of the last block on output 1 (default session: track 1 reads 1/2, master writes 1/2).
    fn engine_out(app: &App) -> f32 {
        let one = vec![0.5f32; 64];
        let mut o1 = vec![0.0f32; 64];
        let mut o2 = vec![0.0f32; 64];
        for _ in 0..3 {
            let mut outs: Vec<&mut [f32]> = vec![&mut o1, &mut o2];
            app.engine
                .engine
                .lock()
                .process(&[one.as_slice(), one.as_slice()], &mut outs, 64, &[]);
        }
        o1.iter().fold(0.0f32, |m, x| m.max(x.abs()))
    }

    /// Ticks until `done` or about 2 s, as the window would.
    fn tick_until(app: &mut App, done: impl Fn(&App) -> bool) {
        for _ in 0..400 {
            app.tick();
            if done(app) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("condition not reached");
    }

    /// MIDI from the audio side through the real mapping thread and `App::tick`: the engine
    /// and the model follow the same rules, and Map Mode learns instead of applying.
    #[test]
    fn midi_through_thread_engine_and_tick() {
        let mut app = default_app();
        // No session save while this test ticks (the save path is the user's).
        app.last_save = Instant::now() + Duration::from_secs(3600);
        // Engine strips that are fed by channels 1/2 only: track 2 reads 3/4, which do not exist.
        let ports = Ports { off: 0, n: 2 };
        app.chans[0].s.sends = vec![-70.0, -70.0];
        app.sess.maps = vec![Map {
            msg: [0xB0, 7],
            target: Target::Active(1),
            min: 0.0,
            max: 1.0,
        }];
        midi::spawn(app.midi.clone(), app.engine.clone());
        let mut cfgs = app.build_cfgs();
        for c in &mut cfgs {
            c.in_ports = ports;
            c.out_ports = ports;
        }
        app.engine.rebuild(cfgs, 48000.0, 64);
        // `tick` syncs with Ports::default() (no audio); give the engine its ports back after.
        let reports = |app: &App| {
            let mut cfgs = app.build_cfgs();
            for c in &mut cfgs {
                c.in_ports = ports;
                c.out_ports = ports;
            }
            assert!(app.engine.sync(&cfgs));
        };
        app.tick();
        reports(&app);
        assert!(engine_out(&app) > 0.4);

        // Mapped CC: kept from MIDI tracks; value 0 leaves a toggle alone; value > 0 toggles.
        assert!(!app.midi.from_audio([0xB0, 7, 0]));
        tick_until(&mut app, |a| a.last_midi.is_some());
        assert!(app.chans[0].s.active);
        assert!(app.midi.from_audio([0xB0, 8, 5]));
        app.midi.from_audio([0xB0, 7, 100]);
        tick_until(&mut app, |a| !a.chans[0].s.active);
        assert!(app.dirty);
        reports(&app);
        assert_eq!(engine_out(&app), 0.0);
        app.midi.from_audio([0x90, 60, 0]);
        app.midi.from_audio([0xB0, 7, 1]);
        tick_until(&mut app, |a| a.chans[0].s.active);
        reports(&app);
        assert!(engine_out(&app) > 0.4);

        // Map Mode: the thread applies nothing, the UI learns; the armed control stays armed.
        app.map_mode = true;
        app.armed = Some(Target::Vol(1));
        app.tick();
        app.midi.from_audio([0xB0, 7, 100]);
        app.midi.from_audio([0xB1, 20, 0]);
        tick_until(&mut app, |a| a.sess.maps.len() == 2 && a.status.contains("CC 20"));
        assert!(app.chans[0].s.active, "no mapping applied in Map Mode");
        assert_eq!(
            app.sess.maps[1],
            Map {
                msg: [0xB1, 20],
                target: Target::Vol(1),
                min: 0.0,
                max: 1.0
            }
        );
        assert_eq!(app.status, "Mapped CC 20 ch2 to 1 Audio Volume");
        assert_eq!(app.armed, Some(Target::Vol(1)));
        // The shared copy follows the session list.
        assert_eq!(*app.midi.maps.read(), app.sess.maps);

        // Normal mode again: CC 20 ch2 at 0 silences the fader, in the engine and the model.
        app.map_mode = false;
        app.tick();
        app.midi.from_audio([0xB1, 20, 0]);
        tick_until(&mut app, |a| a.chans[0].s.vol == -70.0);
        reports(&app);
        assert_eq!(engine_out(&app), 0.0);

        // A program change is learned too, program 0 included. The same program on another
        // channel does nothing and still reaches the MIDI tracks.
        app.map_mode = true;
        app.tick();
        assert!(app.midi.from_audio([0xC1, 0, 0]));
        tick_until(&mut app, |a| a.status == "Mapped Program 0 ch2 to 1 Audio Volume");
        app.map_mode = false;
        app.tick();
        assert!(app.midi.from_audio([0xC0, 0, 0]));
        assert!(!app.midi.from_audio([0xC1, 0, 0]));
        tick_until(&mut app, |a| a.chans[0].s.vol == 0.0);
        reports(&app);
        assert!(engine_out(&app) > 0.4);

        // The strip is deleted: its maps are pruned by the next rebuild, later messages do nothing.
        app.chans.remove(0);
        app.touch_structure();
        app.tick();
        assert!(app.sess.maps.is_empty());
        assert!(app.midi.maps.read().is_empty());
        app.last_midi = None;
        app.dirty = false;
        let before = app.chans[0].s.clone();
        app.midi.from_audio([0xC1, 0, 0]);
        tick_until(&mut app, |a| a.last_midi.is_some());
        assert_eq!(app.chans[0].s, before);
        assert!(!app.dirty);
    }

    /// A blank app that saves into a fresh temp folder, never into the user's config.
    fn temp_app(tag: &str) -> (App, std::path::PathBuf) {
        let d = std::env::temp_dir().join(format!("bubbleton-app-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let mut app = default_app();
        app.core.session_path = Some(d.join("session.json"));
        app.last_save = Instant::now() + Duration::from_secs(3600);
        (app, d)
    }

    fn loaded_limiter(app: &mut App, strip: usize) -> DeviceRef {
        app.chans[strip].s.plugins = vec![PluginDesc::builtin(model::BUILTIN_LIMITER, "Limiter")];
        let mut errs = Vec::new();
        app.chans[strip].live = device::load_chain(&app.chans[strip].s.plugins, 48000.0, 128, &mut errs);
        let Live::Dev(d) = &app.chans[strip].live[0] else {
            panic!("limiter")
        };
        d.clone()
    }

    #[test]
    fn disabled_plugin_or_strip_round_trips_state_and_releases_the_engine_reference() {
        let mut app = default_app();
        let mut live = loaded_limiter(&mut app, 0);
        app.rebuild_engine();
        for (off, gain) in [(true, 6.5), (false, 13.0)] {
            live.imp.params()[0].set(gain);
            let state = model::hex_encode(&live.imp.state());
            let weak = std::sync::Arc::downgrade(&live);
            drop(live);
            app.chans[0].s.plugins[0].enabled = !off;
            app.chans[0].s.active = off;
            app.tick();
            assert!(matches!(app.chans[0].live[0], Live::Unloaded));
            assert_eq!(app.chans[0].s.plugins[0].state, state);
            assert!(weak.upgrade().is_none());
            app.chans[0].s.plugins[0].enabled = true;
            app.chans[0].s.active = true;
            app.tick();
            let Live::Dev(dev) = &app.chans[0].live[0] else {
                panic!()
            };
            assert_eq!(dev.imp.params()[0].get(), gain);
            live = dev.clone();
        }
    }

    #[test]
    fn rack_and_chain_activation_control_live_slots() {
        let mut app = default_app();
        let mut rack = PluginDesc::rack();
        rack.chains.as_mut().unwrap()[0]
            .plugins
            .push(PluginDesc::builtin(model::BUILTIN_LIMITER, "Limiter"));
        let ch = &mut app.chans[0];
        ch.s.plugins.push(rack);
        ch.live = device::load_chain(&ch.s.plugins, 48000.0, 128, &mut Vec::new());
        for (rack_on, chain_on) in [(true, false), (false, true)] {
            let Live::Rack(live) = &app.chans[0].live[0] else {
                panic!()
            };
            let dev = live[0][0].as_ref().unwrap();
            dev.imp.params()[0].set(8.0);
            let state = model::hex_encode(&dev.imp.state());
            let rack = &mut app.chans[0].s.plugins[0];
            rack.enabled = rack_on;
            rack.chains.as_mut().unwrap()[0].active = chain_on;
            app.tick();
            assert!(matches!(&app.chans[0].live[0], Live::Rack(live) if live[0][0].is_none()));
            let rack = &mut app.chans[0].s.plugins[0];
            let chain = &mut rack.chains.as_mut().unwrap()[0];
            assert_eq!(chain.plugins[0].state, state);
            rack.enabled = true;
            chain.active = true;
            app.tick();
            let Live::Rack(live) = &app.chans[0].live[0] else {
                panic!()
            };
            assert_eq!(live[0][0].as_ref().unwrap().imp.params()[0].get(), 8.0);
        }
    }

    #[derive(Default)]
    struct Editor {
        open: std::sync::atomic::AtomicBool,
        sidechain: std::sync::atomic::AtomicBool,
    }

    impl device::Processor for Editor {
        fn prepare(&self, _: f64, _: usize) {}
        fn process(&self, _: &mut [f32], _: &mut [f32]) {}
        fn state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn set_state(&self, _: &[u8]) {}
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn editor_open(&self) -> bool {
            self.open.load(Ordering::Relaxed)
        }
        fn set_sidechain_active(&self, active: bool) {
            self.sidechain.store(active, Ordering::Relaxed);
        }
    }

    #[test]
    fn editor_delays_unload_and_deleted_sources_deactivate_buses() {
        let mut app = default_app();
        let id = app.chans[1].s.id;
        let mut desc = PluginDesc::builtin(model::BUILTIN_UTILITY, "Editor");
        desc.sidechain = Some(id);
        desc.state = "abcd".into();
        let mut dev = device::load(&desc, 48000.0, 128).unwrap();
        std::sync::Arc::get_mut(&mut dev).unwrap().imp = Box::<Editor>::default();
        let editor = dev.imp.as_any().downcast_ref::<Editor>().unwrap();
        editor.open.store(true, Ordering::Relaxed);
        desc.enabled = false;
        let mut rack = PluginDesc::rack();
        let mut input = desc.clone();
        input.sidechain = Some(0);
        rack.chains.as_mut().unwrap()[0].plugins = vec![desc.clone(), input];
        app.chans[0].s.plugins = vec![desc, rack];
        app.chans[0].live = vec![Live::Dev(dev.clone()), Live::Rack(vec![vec![None, None]])];
        app.tick();
        assert!(editor.sidechain.load(Ordering::Relaxed));
        assert!(matches!(app.chans[0].live[0], Live::Dev(_)));
        app.chans.remove(1);
        app.sync_sidechains();
        assert!(app.need_rebuild && app.dirty);
        assert!(!editor.sidechain.load(Ordering::Relaxed));
        assert_eq!(app.chans[0].s.plugins[0].sidechain, None);
        let chain = &app.chans[0].s.plugins[1].chains.as_ref().unwrap()[0];
        assert_eq!(chain.plugins[0].sidechain, None);
        assert_eq!(chain.plugins[1].sidechain, Some(0));
        editor.open.store(false, Ordering::Relaxed);
        app.tick();
        assert!(matches!(app.chans[0].live[0], Live::Unloaded));
        assert_eq!(app.chans[0].s.plugins[0].state, "abcd");
    }

    #[test]
    fn loader_finishes_without_a_window_and_does_not_retry_missing_plugins() {
        let mut app = default_app();
        let mut off = PluginDesc::builtin("builtin:off", "Off");
        off.enabled = false;
        let mut rack = PluginDesc::rack();
        rack.chains.as_mut().unwrap()[0].plugins = vec![off.clone(), PluginDesc::builtin("builtin:inner", "Inner")];
        app.chans[0].s.plugins = vec![
            off,
            rack,
            PluginDesc::builtin("builtin:outer", "Outer"),
            PluginDesc::builtin(model::BUILTIN_LIMITER, "On"),
        ];
        app.chans[1].s.active = false;
        app.chans[1]
            .s
            .plugins
            .push(PluginDesc::builtin("builtin:inactive", "Inactive"));
        app.request_load(LoadWhy::Preset("Hidden".into()));
        tick_until(&mut app, |a| !a.loading);
        assert!(app.core.ctx.is_none());
        assert_eq!(app.status, "Loaded 'Hidden', could not load: Inner, Outer");
        assert_eq!(
            app.missing_plugins,
            HashSet::from(["builtin:inner".into(), "builtin:outer".into()])
        );
        assert!(matches!(app.chans[0].live[0], Live::Unloaded));
        assert!(matches!(app.chans[0].live[2], Live::Missing(_)));
        assert!(matches!(app.chans[0].live[3], Live::Dev(_)));
        assert!(matches!(app.chans[1].live[0], Live::Unloaded));
        app.chans[0].s.plugins[0].enabled = true;
        app.tick();
        assert_eq!(app.status, "Could not load: Off");
        assert!(app.missing_plugins.contains("builtin:off"));
        app.status.clear();
        app.tick();
        assert!(app.status.is_empty());
    }

    #[test]
    fn load_rack_selects_and_reports_only_active_missing_devices() {
        let (mut app, dir) = temp_app("rack");
        let path = dir.join("Voice.bubbletonrack");
        let mut desc = PluginDesc::builtin(model::BUILTIN_LIMITER, "Limiter");
        let write = |d: &PluginDesc| std::fs::write(&path, serde_json::to_vec(d).unwrap()).unwrap();
        app.load_rack(0, &path);
        assert!(app.status.starts_with("Could not load rack: "));
        assert_eq!(app.status.matches("Could not load rack: ").count(), 1);
        write(&desc);
        app.load_rack(0, &path);
        assert_eq!(app.status, "Not a Bubbleton rack");
        assert!(app.chans[0].s.plugins.is_empty());
        let mut rack = PluginDesc::rack();
        desc.sidechain = Some(2);
        let mut disabled = PluginDesc::builtin("builtin:off", "Off");
        disabled.enabled = false;
        rack.chains.as_mut().unwrap()[0].plugins = vec![desc, disabled];
        write(&rack);
        app.load_rack(100, &path);
        assert_eq!(app.status, "Not a Bubbleton rack");
        super::super::ops::exec(&mut app, super::super::Cmd::LoadRack(0, path.clone()));
        assert_eq!(app.status, "Loaded rack 'Voice'");
        assert_eq!(
            app.devsel,
            Some(DevLoc {
                strip: 0,
                dev: 0,
                chain: None
            })
        );
        assert!(app.need_rebuild && app.dirty);
        let Live::Rack(live) = &app.chans[0].live[0] else {
            panic!()
        };
        assert!(live[0][0].is_some() && live[0][1].is_none());
        assert!(app.missing_plugins.is_empty());
        assert_eq!(
            app.chans[0].s.plugins[0].chains.as_ref().unwrap()[0].plugins[0].sidechain,
            None
        );
        rack.chains.as_mut().unwrap()[0].plugins[1].enabled = true;
        write(&rack);
        app.load_rack(0, &path);
        assert_eq!(
            app.status,
            "Loaded rack 'Voice'. Not installed on this PC: Off: Could not load builtin:off"
        );
        assert!(app.missing_plugins.contains("builtin:off"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn startup_filters_release_notes_only_for_existing_sessions() {
        for (exists, seen) in [(false, ""), (true, "0.1.0"), (true, "999.0"), (true, "invalid")] {
            let mut app = default_app();
            app.sess.seen_version = seen.into();
            app.init_whats_new(exists);
            let expected = if exists {
                super::super::dialogs::entries_since(seen)
            } else {
                Vec::new()
            };
            assert_eq!(app.dialog_ui.whats_new_items, expected);
            assert_eq!(app.whats_new, !expected.is_empty());
            assert_eq!(app.sess.seen_version, model::VERSION);
        }
    }

    /// After `shutdown` nothing but the test holds a device, although the
    /// mapping thread still holds the engine.
    #[test]
    fn shutdown_releases_every_device() {
        let (mut app, dir) = temp_app("shutdown");
        let d = loaded_limiter(&mut app, 0);
        midi::spawn(app.midi.clone(), app.engine.clone());
        app.rebuild_engine();
        assert!(std::sync::Arc::strong_count(&d) > 2);
        app.shutdown();
        assert_eq!(std::sync::Arc::strong_count(&d), 1);
        let (s, _) = persist::load_session_from(&dir.join("session.json"));
        assert_eq!(s.strips[0].plugins[0].state, model::hex_encode(&d.imp.state()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A plugin that never answers its state call (stands for one stuck on the plugin thread).
    #[cfg(target_os = "linux")]
    struct Stuck;
    #[cfg(target_os = "linux")]
    impl device::Processor for Stuck {
        fn prepare(&self, _: f64, _: usize) {}
        fn process(&self, _: &mut [f32], _: &mut [f32]) {}
        fn state(&self) -> Vec<u8> {
            std::thread::sleep(Duration::from_secs(60));
            vec![1]
        }
        fn set_state(&self, _: &[u8]) {}
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    /// Quit with a plugin that never answers: shutdown still ends (within the state limit
    /// plus a little), the session is written with every other state, and the stuck plugin
    /// keeps the state it had in the file.
    #[test]
    #[cfg(target_os = "linux")]
    fn shutdown_with_a_stuck_plugin_saves_and_ends() {
        let (mut app, dir) = temp_app("stuck");
        let d = loaded_limiter(&mut app, 0);
        let mut p = PluginDesc::builtin(model::BUILTIN_UTILITY, "Stuck");
        p.state = "0a0b".into();
        app.chans[1].s.plugins = vec![p];
        app.chans[1].live = vec![Live::Dev(std::sync::Arc::new(device::Device {
            path: String::new(),
            cid: String::new(),
            name: "Stuck".into(),
            kind: device::DevKind::Vst3,
            enabled: std::sync::atomic::AtomicBool::new(true),
            busy_ns: Default::default(),
            invalid: Default::default(),
            imp: Box::new(Stuck),
        }))];
        app.chans[2].s.vol = -7.0;
        app.rebuild_engine();
        let t0 = Instant::now();
        app.shutdown();
        let took = t0.elapsed();
        assert!(
            took >= EXIT_STATE_WAIT && took < EXIT_STATE_WAIT + Duration::from_secs(2),
            "{took:?}"
        );
        let (s, _) = persist::load_session_from(&dir.join("session.json"));
        assert_eq!(s.strips[0].plugins[0].state, model::hex_encode(&d.imp.state()));
        assert_eq!(s.strips[1].plugins[0].state, "0a0b");
        assert_eq!(s.strips[2].vol, -7.0);
        assert!(app.chans.iter().all(|c| c.live.is_empty()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An autosave (not forced, no plugin edit) still writes the current
    /// state of built-in devices.
    #[test]
    fn autosave_writes_builtin_states() {
        let (mut app, dir) = temp_app("builtin");
        let d = loaded_limiter(&mut app, 0);
        assert!(!d.imp.state().is_empty());
        assert_eq!(app.chans[0].s.plugins[0].state, "");
        app.save_session(false);
        assert_eq!(app.chans[0].s.plugins[0].state, model::hex_encode(&d.imp.state()));
        let (s, _) = persist::load_session_from(&dir.join("session.json"));
        assert_eq!(s.strips[0].plugins[0].state, model::hex_encode(&d.imp.state()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A save that fails loses nothing: the changes stay marked, the status tells, and a later
    /// try writes them. In a process of its own, since the edit marks belong to all plugins.
    #[test]
    fn a_failed_save_is_told_and_tried_again() {
        if isolated_home().is_none() {
            return;
        }
        let (mut app, dir) = temp_app("save-fails");
        let edited = &crate::plugin::vst2::PLUGIN_EDITED;
        // The temp file cannot be created over a folder.
        let block = dir.join("session.tmp");
        std::fs::create_dir(&block).unwrap();
        app.chans[0].s.name = "Kept".into();
        app.touch();
        edited.store(true, Ordering::Relaxed);
        let ago = |s| Instant::now().checked_sub(Duration::from_secs(s)).unwrap();
        app.last_save = ago(3);
        app.tick();
        let told = "Could not save the session, will try again: ";
        assert!(app.status.starts_with(told), "{}", app.status);
        assert!(app.dirty && plugin_edited());

        // Not again before its time, whatever else the status says meanwhile.
        app.status = "Other".into();
        app.last_save = ago(9);
        app.tick();
        assert_eq!(app.status, "Other");
        app.last_save = ago(11);
        app.tick();
        assert!(app.status.starts_with(told) && app.dirty && plugin_edited());

        std::fs::remove_dir(&block).unwrap();
        app.last_save = ago(11);
        app.tick();
        assert_eq!(app.status, "");
        assert!(!app.dirty && !plugin_edited());
        let saved = || persist::load_session_from(&dir.join("session.json")).0;
        assert_eq!(saved().strips[0].name, "Kept");

        // At exit it is tried twice, and the last good file stays.
        std::fs::create_dir(&block).unwrap();
        app.chans[0].s.name = "Late".into();
        app.shutdown();
        assert_eq!(saved().strips[0].name, "Kept");
        std::fs::remove_dir(&block).unwrap();
        app.shutdown();
        assert_eq!(saved().strips[0].name, "Late");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_a_load_lost_is_told_after_it() {
        let (mut app, dir) = temp_app("notice");
        app.core.notice = Some("Lost".into());
        app.chans[0].s.plugins = vec![PluginDesc::builtin("builtin:gone", "Gone")];
        app.finish_load(vec!["Gone".into()], LoadWhy::Preset("P".into()));
        assert_eq!(app.status, "Lost");
        app.finish_load(vec!["Gone".into()], LoadWhy::Slots(SlotWhy::Edit));
        assert_eq!(app.status, "Could not load: Gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Quitting while plugins load saves the changes made meanwhile, and the
    /// devices not loaded yet keep the states from the file.
    #[test]
    fn shutdown_while_loading_saves_and_keeps_unloaded_states() {
        let (mut app, dir) = temp_app("quit-loading");
        let mut p = PluginDesc::builtin(model::BUILTIN_LIMITER, "Limiter");
        p.state = "0a0b0c".into();
        app.chans[0].s.plugins = vec![p];
        app.request_load(LoadWhy::Start);
        assert!(app.loading);
        app.chans[1].s.vol = -5.0;
        app.chans[1].s.name = "Renamed".into();
        app.shutdown();
        let (s, _) = persist::load_session_from(&dir.join("session.json"));
        assert_eq!(s.strips[0].plugins[0].state, "0a0b0c");
        assert_eq!((s.strips[1].vol, s.strips[1].name.as_str()), (-5.0, "Renamed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A load started again (strips changed during a load) uses the
    /// current state of devices that are already live.
    #[test]
    fn reload_uses_current_states_of_live_devices() {
        let (mut app, dir) = temp_app("reload");
        let d = loaded_limiter(&mut app, 0);
        assert_eq!(app.chans[0].s.plugins[0].state, "");
        app.core.ticks = 2;
        app.request_load(LoadWhy::Start);
        app.poll_loader();
        assert!(app.core.loader.is_some());
        assert_eq!(app.chans[0].s.plugins[0].state, model::hex_encode(&d.imp.state()));
        // Let the loader finish so its thread does not outlive the test's folder.
        for _ in 0..400 {
            if app.core.loader.as_ref().is_some_and(|l| l.handle.is_finished()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Against a server (`tools/private-pipewire.sh`, run with `--ignored`): the saved
    /// output device is missing, so the backend falls back; strips naming the fallback use the
    /// main ports, strips naming another device get an extra group, and a device that appears
    /// later reaches its strip through `devices_changed` and `tick`.
    #[test]
    #[ignore]
    #[cfg(target_os = "linux")]
    fn server_fallback_output_and_late_device() {
        let playback = crate::audio::devices(false);
        assert!(playback.len() >= 2, "two playback devices expected: {playback:?}");
        let (mut app, dir) = temp_app("server");
        app.sess.audio.wasapi_out = "Missing Sink".into();
        app.chans[1].s.input = Input::Stereo(0);
        app.chans[1].s.in_dev = "Late Source".into();
        app.restart_audio();
        let info = app.audio.as_ref().expect("audio runs").info().clone();
        assert_ne!(info.out_name, "Missing Sink");
        assert!(playback.iter().any(|d| d.name == info.out_name));
        let other = playback
            .iter()
            .find(|d| d.name != info.out_name)
            .map(|d| d.name.clone())
            .unwrap_or_default();
        app.chans[0].s.out = Out::Ext(Input::Stereo(0));
        app.chans[0].s.out_dev = info.out_name.clone();
        app.chans[2].s.out = Out::Ext(Input::Stereo(0));
        app.chans[2].s.out_dev = other.clone();
        app.chans[3].s.out = Out::Ext(Input::Stereo(0));
        app.chans[3].s.out_dev = "Missing Sink".into();
        app.touch_structure();
        app.tick();
        let cfgs = app.build_cfgs();
        assert_eq!(cfgs[0].out_ports, Ports { off: 0, n: info.out_ch });
        assert_eq!(cfgs[2].out_ports, Ports { off: info.out_ch, n: 2 });
        assert_eq!(cfgs[3].out_ports, Ports { off: 0, n: 0 });
        assert_eq!(cfgs[1].in_ports, Ports { off: 0, n: 0 });

        let (late, _) = jack::Client::new("Late Source", jack::ClientOptions::NO_START_SERVER).expect("client");
        let _a = late.register_port("out_1", jack::AudioOut::default()).expect("port");
        let _b = late.register_port("out_2", jack::AudioOut::default()).expect("port");
        let active = late.activate_async((), ()).expect("activate");
        tick_until(&mut app, |a| a.build_cfgs()[1].in_ports.n == 2);
        // The engine got the new ports too: a sync with the same list matches.
        assert!(app.engine.sync(&app.build_cfgs()));
        app.shutdown();
        drop(active);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rebuild_prunes_maps() {
        let mut app = default_app();
        app.sess.maps = vec![
            Map {
                msg: [0xB0, 1],
                target: Target::Vol(2),
                min: 0.0,
                max: 1.0,
            },
            Map {
                msg: [0xB0, 2],
                target: Target::Vol(9),
                min: 0.0,
                max: 1.0,
            },
            Map {
                msg: [0xB0, 3],
                target: Target::Send(1, 7),
                min: 0.0,
                max: 1.0,
            },
        ];
        app.rebuild_engine();
        let t: Vec<Target> = app.sess.maps.iter().map(|m| m.target).collect();
        assert_eq!(t, vec![Target::Vol(2), Target::Send(1, 7)]);
        assert!(app.dirty);
        app.chans.remove(1);
        app.touch_structure();
        app.flush_engine();
        assert_eq!(app.sess.maps.len(), 1);
        assert!(!app.need_rebuild && !app.need_sync);
    }

    #[test]
    fn a_plugin_latency_change_is_synced() {
        use crate::plugin::clap::LATENCY_CHANGED;
        let mut app = default_app();
        app.flush_engine();
        LATENCY_CHANGED.store(true, Ordering::Relaxed);
        app.flush_engine();
        assert!(!LATENCY_CHANGED.load(Ordering::Relaxed));
    }

    #[test]
    fn midi_learn_and_apply() {
        let mut app = default_app();
        app.map_mode = true;
        app.midi.ui_queue.lock().push([0xB0, 7, 64]);
        app.midi_tick();
        assert_eq!(
            app.status,
            "Received CC 7 ch1. Click a control first, then press it again."
        );
        assert!(app.sess.maps.is_empty());
        assert!(app.last_midi.is_some());

        app.chans[0].s.name = "Mic".into();
        app.armed = Some(Target::Vol(1));
        // Note off and velocity 0 are not learnable.
        app.midi
            .ui_queue
            .lock()
            .extend([[0x80, 60, 0], [0x90, 60, 0], [0xB0, 7, 64], [0xB0, 8, 1]]);
        app.midi_tick();
        assert_eq!(app.status, "Mapped CC 8 ch1 to Mic Volume");
        assert_eq!(
            app.sess.maps,
            vec![Map {
                msg: [0xB0, 8],
                target: Target::Vol(1),
                min: 0.0,
                max: 1.0
            }]
        );
        // Another control may share the message.
        app.armed = Some(Target::Active(2));
        app.midi.ui_queue.lock().push([0xB0, 8, 1]);
        app.midi_tick();
        assert_eq!(app.sess.maps.len(), 2);
        assert_eq!(app.status, "Mapped CC 8 ch1 to 2 Audio Track Activator");

        // Normal mode: CC 8 = 127 drives the fader to +6 dB and toggles track 2 off.
        app.map_mode = false;
        app.dirty = false;
        app.midi.ui_queue.lock().push([0xB0, 8, 127]);
        app.midi_tick();
        assert!((app.chans[0].s.vol - 6.0).abs() < 1e-4);
        assert!(!app.chans[1].s.active);
        assert!(app.dirty && app.need_sync);
        // CC value 0 leaves the toggle alone.
        app.midi.ui_queue.lock().push([0xB0, 8, 0]);
        app.midi_tick();
        assert!(!app.chans[1].s.active);
        assert_eq!(app.chans[0].s.vol, -70.0);
        // Map Mode flag is mirrored for the mapping thread.
        assert!(!app.midi.map_mode.load(Ordering::Relaxed));
    }

    #[test]
    fn invalid_audio_is_told_once_per_device() {
        let mut app = default_app();
        app.chans[0].s.name = "Mic".into();
        app.chans[0].s.plugins = vec![
            PluginDesc::builtin(model::BUILTIN_LIMITER, "Limiter"),
            PluginDesc::builtin(model::BUILTIN_UTILITY, "Utility"),
        ];
        app.chans[0].live = device::load_chain(&app.chans[0].s.plugins, 48000.0, 128, &mut Vec::new());
        let block = |app: &App, i: usize| {
            let Live::Dev(d) = &app.chans[0].live[i] else { panic!() };
            d.invalid.blocks.fetch_add(1, Ordering::Relaxed);
        };
        app.status = "before".into();
        app.invalid_audio_tick();
        assert_eq!(app.status, "before");
        block(&app, 1);
        app.invalid_audio_tick();
        assert!(
            app.status.starts_with("Utility on Mic put out invalid audio"),
            "{}",
            app.status
        );
        app.status.clear();
        block(&app, 1);
        app.invalid_audio_tick();
        assert_eq!(app.status, "");
        block(&app, 0);
        app.invalid_audio_tick();
        assert!(app.status.starts_with("Limiter on Mic"), "{}", app.status);
    }

    #[test]
    fn midi_device_toggle_reaches_live_device() {
        let mut app = default_app();
        app.chans[0].s.plugins = vec![PluginDesc::builtin(model::BUILTIN_LIMITER, "Limiter")];
        let mut errs = Vec::new();
        app.chans[0].live = device::load_chain(&app.chans[0].s.plugins, 48000.0, 128, &mut errs);
        app.sess.maps = vec![Map {
            msg: [0x90, 60],
            target: Target::DevOn(1, 0),
            min: 0.0,
            max: 1.0,
        }];
        app.midi.ui_queue.lock().push([0x90, 60, 100]);
        app.midi_tick();
        assert!(!app.chans[0].s.plugins[0].enabled);
        let Live::Dev(d) = &app.chans[0].live[0] else { panic!() };
        assert!(!d.is_on());
    }

    #[test]
    fn dropped_and_preset_files_in_temp_home() {
        let Some(dir) = isolated_home() else { return };
        assert!(crate::paths::presets_dir().starts_with(&dir));

        let mut app = default_app();
        app.chans[0].s.name = "Voice".into();
        app.chans[0].s.vol = -3.0;
        app.sess.maps = vec![Map {
            msg: [0xB0, 1],
            target: Target::Pan(1),
            min: 0.0,
            max: 1.0,
        }];
        app.save_preset("Live Set");
        assert_eq!(app.status, "Saved preset 'Live Set'");
        assert_eq!(app.sess.preset, "Live Set");
        assert!(crate::paths::presets_dir().join("Live Set.json").is_file());

        app.chans[0].s.name = "Changed".into();
        app.sess.maps.clear();
        app.sel = vec![3, 1];
        app.cur = 3;
        app.armed = Some(Target::Vol(1));
        app.sess.preset.clear();
        app.chans[0].s.plugins.push(PluginDesc::rack());
        super::super::dialogs::open_save_rack(&mut app, 0, 0, "Rack".into());
        let json = |app: &App| {
            let mut session = app.sess.clone();
            session.strips = app.chans.iter().map(|ch| ch.s.clone()).collect();
            serde_json::to_value(session).unwrap()
        };
        let before = json(&app);
        app.load_preset("Live Set");
        assert_eq!(app.chans[0].s.name, "Voice");
        assert_eq!(app.chans[0].s.vol, -3.0);
        assert_eq!(app.sess.maps.len(), 1);
        assert_eq!(app.sel, vec![0]);
        assert_eq!(app.cur, 0);
        assert_eq!(app.armed, None);
        assert_eq!(app.sess.preset, "Live Set");
        assert!(app.dialog_ui.save_rack.is_none());
        assert!(app.loading);
        // The loader waits for the second tick; the default session has no plugins.
        app.last_save = Instant::now();
        app.poll_loader();
        assert!(app.loading);
        app.core.ticks = 2;
        for _ in 0..200 {
            app.poll_loader();
            if !app.loading {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!app.loading);
        assert_eq!(app.status, "Loaded preset 'Live Set'");

        let after = json(&app);
        app.undo_redo(false);
        assert_eq!(json(&app), before);
        app.undo_redo(true);
        assert_eq!(json(&app), after);

        app.load_preset("Nope");
        assert!(app.status.starts_with("Could not load preset: "));

        // Dropped files.
        let bad = dir.join("bad.json");
        std::fs::write(&bad, b"not json").unwrap();
        app.dropped_file(&bad);
        assert_eq!(app.status, "Not a valid theme file");
        // Even preset-shaped JSON is imported as a theme. Only the preset menu loads presets.
        let good = dir.join("Dropped.json");
        std::fs::copy(crate::paths::presets_dir().join("Live Set.json"), &good).unwrap();
        app.dropped_file(&good);
        assert_eq!(app.sess.theme, "Dropped");
        assert_eq!(app.sess.preset, "Live Set");
        assert!(!app.loading);

        // Session save fills the strips only for writing.
        app.dirty = true;
        app.save_session(false);
        assert!(!app.dirty && app.sess.strips.is_empty());
        let (s, existed) = persist::load_session_from(&crate::paths::session_file());
        assert!(existed);
        assert_eq!(s.strips[0].name, "Voice");
        assert_eq!(s.maps.len(), 1);
    }

    #[test]
    fn reactivated_strip_is_not_synced_without_its_devices() {
        let mut app = default_app();
        let _dev = loaded_limiter(&mut app, 0);
        app.rebuild_engine();
        app.chans[0].s.active = false;
        app.touch();
        app.flush_engine();
        app.tick();
        assert!(matches!(app.chans[0].live[0], Live::Unloaded));
        app.chans[0].s.active = true;
        app.touch();
        app.flush_engine();
        assert!(
            matches!(app.chans[0].live[0], Live::Dev(_)),
            "engine synced: strip on, limiter not loaded"
        );
    }

    #[test]
    fn devices_switched_on_during_a_load_are_loaded_before_the_engine_build() {
        let mut app = default_app();
        app.chans[0].s.plugins = vec![PluginDesc::builtin(model::BUILTIN_LIMITER, "Limiter")];
        // As the loader leaves a strip that was off when it started.
        app.chans[0].live = vec![Live::Unloaded];
        app.loading = true;
        app.finish_load(Vec::new(), LoadWhy::Preset("P".into()));
        assert!(matches!(app.chans[0].live[0], Live::Dev(_)));
    }

    /// A preset's strips are other strips than the ones they replace, even where their ids
    /// are the same: none inherits the engine state (here a fader ramp) of the strip it
    /// replaces.
    #[test]
    fn preset_strips_start_fresh_in_the_engine() {
        // The engine strips as `rebuild_engine` builds them, fed by channels 1/2 and writing
        // to 1/2 (there is no audio backend to give them ports).
        let install = |app: &App| {
            let mut cfgs = app.build_cfgs();
            for c in &mut cfgs {
                c.in_ports = Ports { off: 0, n: 2 };
                c.out_ports = Ports { off: 0, n: 2 };
            }
            app.engine.rebuild(cfgs, 48000.0, 64);
        };
        let mut app = default_app();
        app.chans[0].s.sends = vec![model::DB_OFF; 2];
        install(&app);
        // Track 1 at 0 dB: its gain has reached it.
        assert!(engine_out(&app) > 0.4);
        let mut strips: Vec<Strip> = app.chans.iter().map(|c| c.s.clone()).collect();
        strips[0].vol = model::DB_OFF;
        strips[0].name = "Quiet".into();
        app.apply_preset(
            "P",
            Preset {
                strips,
                maps: Vec::new(),
            },
        );
        install(&app);
        assert_eq!(app.chans[0].s.name, "Quiet");
        // The first block: a strip that carried the old one's gain would fade out from 0 dB.
        let one = vec![0.5f32; 64];
        let mut o1 = vec![0.0f32; 64];
        let mut o2 = vec![0.0f32; 64];
        let mut outs: Vec<&mut [f32]> = vec![&mut o1, &mut o2];
        app.engine
            .engine
            .lock()
            .process(&[one.as_slice(), one.as_slice()], &mut outs, 64, &[]);
        let peak = o1.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak < 1e-3, "peak {peak}");
    }

    /// Undoing a preset load brings back strips that share their ids with the preset's: they
    /// must not inherit the preset strips' engine state either. Here a silent strip comes
    /// back in place of a loud preset strip: one that carried the preset strip's gain would
    /// fade out from full level instead of staying silent.
    #[test]
    fn strips_brought_back_across_a_preset_start_fresh_in_the_engine() {
        let install = |app: &App| {
            let mut cfgs = app.build_cfgs();
            for c in &mut cfgs {
                c.in_ports = Ports { off: 0, n: 2 };
                c.out_ports = Ports { off: 0, n: 2 };
            }
            app.engine.rebuild(cfgs, 48000.0, 64);
        };
        let first_block = |app: &App| {
            let one = vec![0.5f32; 64];
            let mut o1 = vec![0.0f32; 64];
            let mut o2 = vec![0.0f32; 64];
            let mut outs: Vec<&mut [f32]> = vec![&mut o1, &mut o2];
            app.engine
                .engine
                .lock()
                .process(&[one.as_slice(), one.as_slice()], &mut outs, 64, &[]);
            o1.iter().fold(0.0f32, |m, x| m.max(x.abs()))
        };
        let mut app = default_app();
        app.chans[0].s.sends = vec![model::DB_OFF; 2];
        app.chans[0].s.vol = model::DB_OFF;
        install(&app);
        assert!(engine_out(&app) < 1e-3);
        let mut strips: Vec<Strip> = app.chans.iter().map(|c| c.s.clone()).collect();
        strips[0].vol = 0.0;
        app.apply_preset(
            "P",
            Preset {
                strips,
                maps: Vec::new(),
            },
        );
        tick_until(&mut app, |a| !a.loading);
        install(&app);
        assert!(engine_out(&app) > 0.4, "the preset's strip is loud");
        for _ in 0..2 {
            app.undo_redo(false);
            assert_eq!(app.chans[0].s.vol, model::DB_OFF);
            install(&app);
            let peak = first_block(&app);
            assert!(peak < 1e-3, "peak {peak}");
            app.undo_redo(true);
            assert_eq!(app.chans[0].s.vol, 0.0);
            install(&app);
            assert!(engine_out(&app) > 0.4, "the preset's strip is loud again");
        }
    }

    /// A preset's and the session's plugins load on the loader thread: applying either returns
    /// at once, with the overlay up, and a slot load queued before a preset is dropped.
    #[test]
    fn preset_and_session_plugins_load_off_the_ui_thread() {
        use crate::device::slow;
        for (key, start) in [("preset", false), ("session", true)] {
            let hold = slow::hold(key);
            let mut app = default_app();
            let mut strip = app.chans[0].s.clone();
            strip.plugins = vec![PluginDesc::builtin(&slow::path(key), key)];
            let t = Instant::now();
            if start {
                app.chans[0].s = strip;
                app.request_load(LoadWhy::Start);
            } else {
                app.request_load(LoadWhy::Slots(SlotWhy::Edit));
                app.apply_preset(
                    "Slow",
                    Preset {
                        strips: vec![strip],
                        maps: Vec::new(),
                    },
                );
                assert_eq!(app.core.pending, [LoadWhy::Preset("Slow".into())]);
            }
            app.core.ticks = 2;
            app.poll_loader();
            assert!(t.elapsed() < Duration::from_secs(1), "{key}: waited {:?}", t.elapsed());
            assert!(app.loading && app.core.loader.is_some());
            for _ in 0..200 {
                if slow::started(key) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(slow::started(key), "{key}");
            drop(hold);
            if start {
                // Not installed: the end of a start-up load starts audio, which a test must
                // never do. The loader thread is left to finish.
                for _ in 0..400 {
                    if app.core.loader.as_ref().is_some_and(|l| l.handle.is_finished()) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                continue;
            }
            tick_until(&mut app, |a| !a.loading);
            assert!(matches!(&app.chans[0].live[0], Live::Dev(d) if d.name == key), "{key}");
        }
    }
}
