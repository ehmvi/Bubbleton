//! The user interface. This file is the shared contract of the UI modules: the application
//! state, the commands the widgets queue, and which module owns which part of the frame.
//! It is frozen; module owners add their own state to the `State` struct in their file.
//!
//! Frame order (`frame::frame`, spec `ui-main` section 2.1):
//! `App::tick` -> loading overlay -> shortcuts -> dropped files -> `topbar::show` ->
//! status bar -> `devices::show` -> `mixer::show` -> `ops::run` (queued commands) ->
//! `prefs::show`, `browser::show`, `dialogs::show`, `perfmon::show` -> `strip::map_overlay` ->
//! `ops::run` again (commands queued by the windows) -> `App::flush_engine`.
use crate::audio::Backend;
use crate::device::Live;
use crate::engine::{EngineHandle, Meter};
use crate::midi;
use crate::model::{Kind, PluginDesc, Session, Strip, Target};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

pub mod app;
pub mod browser;
pub mod bubble;
mod device_windows;
pub mod devices;
pub mod dialogs;
mod eq;
pub mod frame;
mod glass;
mod history;
mod leveler;
pub mod mixer;
pub mod ops;
pub mod panels;
mod perfmon;
pub mod prefs;
pub mod strip;
pub mod style;
pub mod topbar;
pub mod widgets;

/// One mixer strip at runtime: its description plus everything live that belongs to it.
/// Strip operations move whole `Channel`s, so the live parts always follow their strip.
pub struct Channel {
    pub s: Strip,
    /// Parallel to `s.plugins`.
    pub live: Vec<Live>,
    pub meter: Arc<Meter>,
    /// Displayed (decaying) peak, linear, left and right.
    pub disp: [f32; 2],
}

impl Channel {
    /// A channel without live devices. Whoever creates one for a strip that has plugins
    /// loads them (`device::load_chain`) or leaves that to the loader thread.
    pub fn new(s: Strip) -> Channel {
        Channel {
            s,
            live: Vec::new(),
            meter: Arc::new(Meter::default()),
            disp: [0.0; 2],
        }
    }
}

/// A device in the device panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevLoc {
    /// Index in `App::chans`.
    pub strip: usize,
    /// Index in the strip's top-level chain (`s.plugins`). For a device inside a rack this is
    /// the rack's index.
    pub dev: usize,
    /// `Some((chain index, index in the chain))` for a device inside a rack chain.
    pub chain: Option<(usize, usize)>,
}

/// Where the plugin browser inserts: at the end of a strip's chain, or of a rack chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrowserTarget {
    pub strip: usize,
    /// `Some((rack index in the strip's chain, chain index))`.
    pub chain: Option<(usize, usize)>,
}

/// Application actions shared by menus and global shortcuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Undo,
    Redo,
    InsertAudio,
    InsertMidi,
    InsertReturn,
    Rename,
    Delete,
    Duplicate,
    Copy,
    Paste,
    Group,
    Ungroup,
    SelectAll,
    MapMode,
    SavePreset,
    SavePresetAs,
    Preferences,
    Fold,
    SoloSelected,
    ActiveSelected,
    Escape,
    /// F1..F8: payload 0..=7.
    ToggleActive,
    /// Left / Right: payload -1 / +1.
    Move,
}

/// Commands queued during drawing and run by `ops::run` after the mixer is drawn, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    /// An action with its payload (0 when unused).
    Action(Action, i32),
    // Strip commands (spec `strip-ops` section 2.8). Indices into `App::chans`.
    Select(usize),
    CommitRename(usize),
    DeleteStrip(usize),
    SetColour(usize, usize),
    ToggleFold(usize),
    UngroupStrip(usize),
    /// Strip index and pointer x at release.
    DragDrop(usize, f32),
    // Device commands (spec `ui-devices` section 2.10).
    OpenBrowser(BrowserTarget),
    SelectDev(DevLoc),
    ExtendDev(DevLoc),
    ToggleSelection(DevLoc),
    ToggleDev(DevLoc),
    CopyDev(DevLoc),
    PasteDev(DevLoc),
    Cut,
    /// The tile's "x": this device alone.
    DeleteDev(DevLoc),
    /// The context menu's Delete: the selected range when the device lies in it.
    DeleteBlock(DevLoc),
    /// Move, Duplicate and Group act on the selected range when the device lies in it.
    MoveDev(DevLoc, i32),
    DuplicateDev(DevLoc),
    GroupIntoRack(DevLoc),
    /// Strip index, rack index.
    AddChain(usize, usize),
    /// Strip index, rack index, chain index.
    DeleteChain(usize, usize, usize),
    /// Insert a new device at the end of the target's list: a plugin, a built-in or a rack.
    InsertDev(BrowserTarget, PluginDesc),
    /// Insert the browser selection at a gap in a strip or rack chain.
    DropPlugins(DevLoc, Vec<PluginDesc>),
    /// Load the named preset from the presets folder.
    LoadPreset(String),
    /// Toggle a device or rack's folded (collapsed) visual state.
    ToggleDevFold(DevLoc),
    /// Set a device's sidechain source (`None` = own sound, `Some(0)` = Track input, `Some(id)` = strip id).
    SetSidechain(DevLoc, Option<u32>),
    /// Open the Save Rack dialog for a top-level rack `(strip_idx, rack_idx)`.
    OpenSaveRack(usize, usize),
    /// Load a saved `.bubbletonrack` file onto a strip.
    LoadRack(usize, PathBuf),
    /// Move a device from `from` to `to` (within or across top-level / rack chains of the same strip).
    MoveDevTo {
        from: DevLoc,
        to: DevLoc,
    },
}

pub struct App {
    // ---- model -------------------------------------------------------------------------
    /// The strips, in the order tracks and groups, returns, master.
    pub chans: Vec<Channel>,
    /// Everything of the session except the strips (`sess.strips` is empty at runtime).
    pub sess: Session,

    // ---- selection ---------------------------------------------------------------------
    /// Selected strip indices, in the order they were selected.
    pub sel: Vec<usize>,
    /// The current strip (the one the device panel shows and single-strip actions use).
    pub cur: usize,
    /// The selected device of the device panel, if any.
    pub devsel: Option<DevLoc>,
    /// Inline rename in progress: strip index and edit buffer.
    pub rename: Option<(usize, String)>,

    // ---- MIDI --------------------------------------------------------------------------
    pub midi: Arc<midi::Shared>,
    /// MIDI Map Mode. Whoever changes it also stores it in `midi.map_mode`.
    pub map_mode: bool,
    /// The control armed in Map Mode.
    pub armed: Option<Target>,
    /// Mappable controls drawn this frame: screen rectangle and target. Cleared at the start
    /// of each frame, filled by the strip and device widgets, used by `strip::map_overlay`.
    pub map_ctrls: Vec<(eframe::egui::Rect, Target)>,
    /// Time of the last MIDI message seen by the UI (top-bar indicator).
    pub last_midi: Option<Instant>,

    // ---- engine and audio --------------------------------------------------------------
    pub engine: EngineHandle,
    /// `None` when no audio is running ("No audio device").
    pub audio: Option<Backend>,
    /// Set by anything that changes the structure of the mixer (strips, devices, a strip's
    /// audio device). `App::tick` then rebuilds the engine.
    pub need_rebuild: bool,
    /// Set by anything that changes a parameter. `App::tick` then does a parameter sync.
    pub need_sync: bool,

    // ---- persistence -------------------------------------------------------------------
    /// The session has unsaved changes.
    pub dirty: bool,
    pub last_save: Instant,

    // ---- windows and messages ----------------------------------------------------------
    /// Status bar text. Stays until replaced.
    pub status: String,
    pub show_prefs: bool,
    /// The plugin browser is open for this target.
    pub browser: Option<BrowserTarget>,
    pub whats_new: bool,
    /// True while the session's or a preset's plugins are being loaded ("LOADING PLUGINS...").
    pub loading: bool,
    /// True while a plugin scan runs.
    pub scanning: bool,
    /// Commands queued this frame.
    pub cmds: Vec<Cmd>,
    /// Plugin paths that failed to load (shown as "Plugin not found" instead of "Off: unloaded").
    pub missing_plugins: HashSet<String>,

    // ---- state owned by one module each --------------------------------------------------
    pub core: app::State,
    pub frame_ui: frame::State,
    pub top_ui: topbar::State,
    pub mixer_ui: mixer::State,
    pub strip_ui: strip::State,
    pub bubbles: bubble::State,
    pub dev_ui: devices::State,
    pub panel_ui: panels::State,
    pub browser_ui: browser::State,
    pub prefs_ui: prefs::State,
    pub dialog_ui: dialogs::State,
}

impl App {
    /// An application state made from a session, with nothing running: no audio, no loaded
    /// devices (every `Channel::live` is empty), strip 0 selected. `sess.strips` is moved into
    /// `chans` after `model::repair`. Used by `App::new`, by tests and by UI harnesses.
    pub fn blank(mut sess: Session) -> App {
        let mut strips = std::mem::take(&mut sess.strips);
        crate::model::repair(&mut strips);
        App {
            chans: strips.into_iter().map(Channel::new).collect(),
            sess,
            sel: vec![0],
            cur: 0,
            devsel: None,
            rename: None,
            midi: midi::Shared::new(),
            map_mode: false,
            armed: None,
            map_ctrls: Vec::new(),
            last_midi: None,
            engine: EngineHandle::new(),
            audio: None,
            need_rebuild: false,
            need_sync: false,
            dirty: false,
            last_save: Instant::now(),
            status: String::new(),
            show_prefs: false,
            browser: None,
            whats_new: false,
            loading: false,
            scanning: false,
            cmds: Vec::new(),
            missing_plugins: HashSet::new(),
            core: Default::default(),
            frame_ui: Default::default(),
            top_ui: Default::default(),
            mixer_ui: Default::default(),
            strip_ui: Default::default(),
            bubbles: Default::default(),
            dev_ui: Default::default(),
            panel_ui: Default::default(),
            browser_ui: Default::default(),
            prefs_ui: Default::default(),
            dialog_ui: Default::default(),
        }
    }

    /// Number of tracks and groups = index of the first Return (or of the Master).
    pub fn n_tracks(&self) -> usize {
        self.chans
            .iter()
            .position(|c| matches!(c.s.kind, Kind::Return | Kind::Master))
            .unwrap_or(self.chans.len())
    }

    /// Number of Return strips.
    pub fn n_returns(&self) -> usize {
        self.chans.iter().filter(|c| c.s.kind == Kind::Return).count()
    }

    /// Marks a parameter change: engine sync in the next tick and a session save later.
    pub fn touch(&mut self) {
        self.need_sync = true;
        self.dirty = true;
    }

    /// Marks a structural change: engine rebuild in the next tick and a session save later.
    pub fn touch_structure(&mut self) {
        self.need_rebuild = true;
        self.dirty = true;
    }

    pub fn queue(&mut self, c: Cmd) {
        self.cmds.push(c);
    }

    pub fn act(&mut self, a: Action) {
        self.cmds.push(Cmd::Action(a, 0));
    }

    /// Strips offered in the Sidechain / "Listens to" menu for `cur_strip`: every strip except
    /// `cur_strip` itself and Master, with Return strips prefixed by their letter (`"A Name"`).
    pub fn sidechain_strip_choices(&self, cur_strip: usize) -> Vec<(u32, String)> {
        let first_ret = self
            .chans
            .iter()
            .position(|c| c.s.kind == Kind::Return)
            .unwrap_or(self.chans.len());
        let mut out = Vec::new();
        for (i, c) in self.chans.iter().enumerate() {
            if i == cur_strip || c.s.kind == Kind::Master {
                continue;
            }
            let label = if c.s.kind == Kind::Return {
                let letter = (b'A' + (i.saturating_sub(first_ret) as u8)) as char;
                format!("{letter} {}", c.s.name)
            } else {
                c.s.name.clone()
            };
            out.push((c.s.id, label));
        }
        out
    }
}
