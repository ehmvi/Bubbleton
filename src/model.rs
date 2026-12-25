//! Serialised data model: session, presets, theme, plugin catalogue.
//! Field names, field order and enum forms stay stable across versions.
use serde::{Deserialize, Serialize};

/// Version this build is equivalent to. Used for `Session::seen_version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Whether a changelog entry is newer than the last seen version. A longer
/// version wins on a shared prefix, so 0.3.0 follows 0.3.
pub fn version_newer(entry: &str, seen: &str) -> bool {
    fn parse(version: &str) -> Option<Vec<u32>> {
        version.trim().split('.').map(|part| part.parse().ok()).collect()
    }

    let seen = if seen.is_empty() { "0" } else { seen };
    matches!((parse(entry), parse(seen)), (Some(entry), Some(seen)) if entry > seen)
}

/// Display name and `PluginDesc::name` of a rack. A rack has `path == ""` and `chains == Some(..)`.
pub const RACK_NAME: &str = "Audio Effect Rack";

pub const BUILTIN_EQ: &str = "builtin:eq";
/// Tube-style leveling compressor.
pub const BUILTIN_2A: &str = "builtin:2a";
pub const BUILTIN_LIMITER: &str = "builtin:limiter";
pub const BUILTIN_UTILITY: &str = "builtin:utility";
pub const BUILTIN_GATE: &str = "builtin:gate";
pub const BUILTIN_VOICE: &str = "builtin:voice";
pub const BUILTIN_IRLOADER: &str = "builtin:irloader";
pub const BUILTIN_IRCAPTURE: &str = "builtin:ircapture";
pub const BUILTIN_TUNER: &str = "builtin:tuner";

/// Built-in device paths and display names in browser order.
pub const BUILTINS: &[(&str, &str)] = &[
    (BUILTIN_EQ, "RL-EQ"),
    (BUILTIN_2A, "RL-2A"),
    (BUILTIN_LIMITER, "Limiter"),
    (BUILTIN_UTILITY, "Utility"),
    (BUILTIN_GATE, "Adaptive Gate"),
    (BUILTIN_VOICE, "Voice Cleaner"),
    (BUILTIN_IRLOADER, "IR Loader"),
    (BUILTIN_IRCAPTURE, "IR Capture"),
    (BUILTIN_TUNER, "Strobe Tuner"),
];

/// dB value that means "off / minus infinity" for volumes and sends.
pub const DB_OFF: f32 = -70.0;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Session {
    /// Only filled while loading and saving. At runtime the strips live in `ui::App::chans`.
    pub strips: Vec<Strip>,
    pub audio: AudioCfg,
    pub plugin_dirs: Vec<String>,
    /// Bubbleton has its own version numbers. Remember this migration even
    /// after a user removes every CLAP folder in Preferences.
    #[serde(default)]
    pub clap_dirs_added: bool,
    /// Plugin catalogue shown in the browser (result of the last scan).
    pub plugins: Vec<Entry>,
    pub autostart_set: bool,
    /// Names of the MIDI inputs that are ticked in Preferences.
    pub midi_in: Vec<String>,
    pub maps: Vec<Map>,
    /// Name of the current preset, or "".
    pub preset: String,
    pub seen_version: String,
    /// Kept only for file compatibility.
    pub count_me: bool,
    /// Kept only for file compatibility.
    pub setup_asked: bool,
    /// Show knobs for sends and pan on all strips.
    pub expanded: bool,
    /// Selected theme label. The colours are stored in theme.json.
    pub theme: String,
    /// Spectrum settings shared by the RL-EQ windows.
    pub eq_analyzer: EqAnalyzer,
    /// Pause device chains after 30 seconds of silence.
    pub park: bool,
    /// Favourite plugin keys in the form `path|cid`.
    pub favs: Vec<String>,
    /// Saved rack file stems hidden from the browser.
    pub hidden_racks: Vec<String>,
    /// Kept only for file compatibility.
    pub nag_at: u64,
}

/// Spectrum display settings shared by all RL-EQ windows.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(default)]
pub struct EqAnalyzer {
    pub range: f32,
    pub res: usize,
    pub speed: usize,
    pub tilt: f32,
}

impl Default for EqAnalyzer {
    fn default() -> Self {
        Self {
            range: 90.,
            res: 2,
            speed: 2,
            tilt: 4.5,
        }
    }
}

/// Audio settings. The field names are those of the Windows program so that files stay
/// compatible.
/// - `asio`, `asio_driver`: unused, kept as read.
/// - `wasapi_in`: input device name, "" = none.
/// - `wasapi_out`: output device name, "" = the system default.
/// - `sr`: requested sample rate, 0 = use the server rate. `block`: requested buffer size.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct AudioCfg {
    pub asio: bool,
    pub asio_driver: String,
    pub wasapi_in: String,
    pub wasapi_out: String,
    pub sr: u32,
    pub block: usize,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Preset {
    pub strips: Vec<Strip>,
    #[serde(default)]
    pub maps: Vec<Map>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Strip {
    #[serde(default)]
    pub id: u32,
    pub kind: Kind,
    pub name: String,
    /// Palette index, used as `color % 14`.
    pub color: usize,
    pub input: Input,
    pub out: Out,
    /// "Audio From" device name. "" = the main device.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub in_dev: String,
    /// "Audio To" device name. "" = the main device.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub out_dev: String,
    /// Stable identity shared by this strip’s playback and recording devices.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub win: u64,
    /// Fader in dB. `<= -70.0` is silence.
    pub vol: f32,
    /// -1.0 (left) ..= 1.0 (right).
    pub pan: f32,
    /// One dB value per Return strip, in Return order. Empty for Return and Master.
    pub sends: Vec<f32>,
    pub active: bool,
    pub solo: bool,
    /// Only meaningful on a Return: its sends are taken pre-fader.
    pub pre: bool,
    pub plugins: Vec<PluginDesc>,
    /// Id of the Group this strip belongs to, 0 = none.
    #[serde(default)]
    pub parent: u32,
    #[serde(default)]
    pub folded: bool,
    /// `Some(ch)` makes a Track a MIDI track. 0 = all channels, 1..=16 = one channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi: Option<u8>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Track,
    Return,
    Master,
    Group,
}

/// A channel choice on a device. `Mono(k)` is channel k (0-based). `Stereo(p)` is the pair
/// of channels `2p` and `2p + 1`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    None,
    Mono(u16),
    Stereo(u16),
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Out {
    Master,
    SendsOnly,
    Ext(Input),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PluginDesc {
    /// Runtime identity across moves and history restores. Copies receive a new identity.
    #[serde(skip)]
    pub uid: u64,
    /// `builtin:*`, a `.vst3` bundle path, a CLAP or VST2 plugin path, or "" for a rack.
    pub path: String,
    /// VST3 class id as 32 upper-case hex digits or CLAP descriptor id, otherwise "".
    pub cid: String,
    pub name: String,
    pub enabled: bool,
    /// Lower-case hex of the device state bytes.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chains: Option<Vec<ChainDesc>>,
    /// None uses the device's own sound, 0 the track input, and other values a strip id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidechain: Option<u32>,
    /// Collapse this device in the device panel.
    #[serde(default, skip_serializing_if = "is_false")]
    pub folded: bool,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ChainDesc {
    pub name: String,
    /// dB, same law as a strip fader.
    pub vol: f32,
    pub pan: f32,
    pub active: bool,
    pub plugins: Vec<PluginDesc>,
}

/// One catalogue item of the plugin browser.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub cid: String,
    pub vst3: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Map {
    /// `[status byte including the channel, data1]`.
    pub msg: [u8; 2],
    pub target: Target,
    #[serde(default)]
    pub min: f32,
    #[serde(default = "one")]
    pub max: f32,
}

impl Map {
    /// Control position (0..=1, fader or pan scale) for data byte `d2` (0..=127), scaled
    /// into `min..=max`. Always finite and inside 0..=1, whatever `min` and `max` hold: they
    /// come from files, and a value past the control's ends would give an unbounded gain.
    /// A NaN `min` reads as 0, a NaN `max` as 1.
    pub fn position(&self, d2: u8) -> f32 {
        let unit = |v: f32, nan: f32| if v.is_nan() { nan } else { v.clamp(0.0, 1.0) };
        let (lo, hi) = (unit(self.min, 0.0), unit(self.max, 1.0));
        // The clamp catches rounding past an end and a data byte above 127.
        (lo + (hi - lo) * f32::from(d2) / 127.0).clamp(0.0, 1.0)
    }
}

fn one() -> f32 {
    1.0
}

/// A mappable control. The `u32` is a `Strip::id`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Vol(u32),
    Pan(u32),
    /// Strip id, send index.
    Send(u32, u16),
    Active(u32),
    Solo(u32),
    /// Strip id, index in the strip's top-level device chain.
    DevOn(u32, u16),
}

impl Target {
    pub fn strip(self) -> u32 {
        match self {
            Target::Vol(i)
            | Target::Pan(i)
            | Target::Send(i, _)
            | Target::Active(i)
            | Target::Solo(i)
            | Target::DevOn(i, _) => i,
        }
    }
}

/// UI colours as `[r, g, b]`. Written to `theme.json` as pretty JSON, 2-space indent.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(default)]
pub struct Theme {
    pub win_bg: [u8; 3],
    pub strip_bg: [u8; 3],
    pub strip_sel: [u8; 3],
    pub panel: [u8; 3],
    pub field: [u8; 3],
    pub text: [u8; 3],
    pub dim: [u8; 3],
    pub teal: [u8; 3],
    pub orange: [u8; 3],
    pub amber: [u8; 3],
    pub off: [u8; 3],
    pub cyan: [u8; 3],
    pub solo: [u8; 3],
    pub map: [u8; 3],
    /// Scanline opacity. Bubbleton's themes and older files default to zero.
    #[serde(default)]
    pub scanlines: u8,
}

impl Theme {
    /// Bubbleton's own dark theme, given to new installs.
    pub const NIGHT: Theme = Theme {
        win_bg: [18, 11, 28],
        strip_bg: [31, 21, 48],
        strip_sel: [46, 33, 69],
        panel: [25, 17, 38],
        field: [12, 7, 20],
        text: [244, 238, 251],
        dim: [157, 144, 180],
        teal: [74, 58, 140],
        orange: [255, 176, 32],
        amber: [255, 198, 92],
        off: [59, 47, 80],
        cyan: [185, 168, 255],
        solo: [124, 149, 255],
        map: [124, 92, 230],
        scanlines: 0,
    };

    /// Bubbleton's own light theme.
    pub const PEARL: Theme = Theme {
        win_bg: [226, 217, 234],
        strip_bg: [246, 241, 249],
        strip_sel: [230, 220, 245],
        panel: [238, 231, 243],
        field: [255, 253, 255],
        text: [28, 13, 46],
        dim: [102, 88, 121],
        teal: [207, 192, 255],
        orange: [207, 106, 0],
        amber: [154, 86, 0],
        off: [203, 193, 216],
        cyan: [106, 79, 216],
        solo: [111, 140, 255],
        map: [109, 73, 214],
        scanlines: 0,
    };

    /// Classic dark theme.
    pub const CLASSIC_DARK: Theme = Theme {
        win_bg: [16, 16, 18],
        strip_bg: [30, 30, 34],
        strip_sel: [44, 44, 50],
        panel: [23, 23, 26],
        field: [13, 13, 15],
        text: [232, 232, 236],
        dim: [136, 136, 146],
        teal: [50, 98, 146],
        orange: [242, 158, 48],
        amber: [240, 184, 72],
        off: [56, 56, 64],
        cyan: [72, 202, 184],
        solo: [96, 168, 250],
        map: [94, 106, 210],
        scanlines: 0,
    };

    /// Classic light theme.
    pub const CLASSIC_LIGHT: Theme = Theme {
        win_bg: [206, 208, 214],
        strip_bg: [230, 232, 236],
        strip_sel: [214, 219, 228],
        panel: [220, 222, 227],
        field: [246, 247, 249],
        text: [28, 30, 36],
        dim: [104, 108, 118],
        teal: [156, 198, 240],
        orange: [216, 120, 18],
        amber: [184, 112, 12],
        off: [196, 199, 206],
        cyan: [18, 148, 132],
        solo: [76, 152, 242],
        map: [84, 96, 206],
        scanlines: 0,
    };

    /// Cool dark theme.
    pub const COOL_DARK: Theme = Theme {
        win_bg: [34, 36, 44],
        strip_bg: [47, 50, 61],
        strip_sel: [66, 70, 87],
        panel: [40, 43, 53],
        field: [25, 27, 34],
        text: [218, 224, 240],
        dim: [128, 136, 162],
        teal: [74, 84, 140],
        orange: [255, 128, 178],
        amber: [255, 160, 200],
        off: [58, 62, 77],
        cyan: [255, 112, 168],
        solo: [104, 160, 255],
        map: [92, 104, 230],
        scanlines: 0,
    };

    /// Warm dark theme.
    pub const WARM_DARK: Theme = Theme {
        win_bg: [30, 29, 28],
        strip_bg: [55, 53, 51],
        strip_sel: [76, 72, 67],
        panel: [43, 42, 40],
        field: [23, 22, 21],
        text: [226, 222, 214],
        dim: [142, 135, 126],
        teal: [122, 80, 36],
        orange: [255, 165, 41],
        amber: [255, 192, 92],
        off: [66, 63, 59],
        cyan: [255, 178, 64],
        solo: [108, 166, 255],
        map: [92, 104, 230],
        scanlines: 0,
    };

    /// Fills the colours missing from a theme file, and the look of a session from before
    /// Night that never picked a theme. New installs get [`Theme::NIGHT`].
    pub const DEFAULT: Theme = Self::CLASSIC_DARK;
}

impl Default for Theme {
    fn default() -> Self {
        Self::CLASSIC_DARK
    }
}

/// Strip colours, indexed by `Strip::color % 14`.
pub const PALETTE: [[u8; 3]; 14] = [
    [255, 148, 166],
    [255, 165, 41],
    [204, 153, 39],
    [247, 244, 124],
    [191, 251, 0],
    [26, 255, 47],
    [37, 255, 168],
    [92, 255, 232],
    [139, 197, 255],
    [84, 128, 228],
    [146, 167, 255],
    [216, 108, 228],
    [229, 83, 160],
    [255, 255, 255],
];

impl Strip {
    /// `n_sends` is the number of Return strips; it only matters for Track and Group.
    pub fn new(kind: Kind, name: &str, color: usize, n_sends: usize) -> Strip {
        Strip {
            id: 0,
            kind,
            name: name.to_string(),
            color,
            input: if kind == Kind::Track {
                Input::Stereo(0)
            } else {
                Input::None
            },
            out: if kind == Kind::Master {
                Out::Ext(Input::Stereo(0))
            } else {
                Out::Master
            },
            in_dev: String::new(),
            out_dev: String::new(),
            win: 0,
            vol: 0.0,
            pan: 0.0,
            sends: match kind {
                Kind::Track | Kind::Group => vec![DB_OFF; n_sends],
                _ => Vec::new(),
            },
            active: true,
            solo: false,
            pre: false,
            plugins: Vec::new(),
            parent: 0,
            folded: false,
            midi: None,
        }
    }

    pub fn is_midi(&self) -> bool {
        self.kind == Kind::Track && self.midi.is_some()
    }
}

impl PluginDesc {
    pub fn is_rack(&self) -> bool {
        self.chains.is_some()
    }

    pub fn builtin(path: &str, name: &str) -> PluginDesc {
        PluginDesc {
            uid: 0,
            path: path.to_string(),
            cid: String::new(),
            name: name.to_string(),
            enabled: true,
            state: String::new(),
            chains: None,
            sidechain: None,
            folded: false,
        }
    }

    /// A new rack with one empty chain called "Chain 1".
    pub fn rack() -> PluginDesc {
        PluginDesc {
            uid: 0,
            path: String::new(),
            cid: String::new(),
            name: RACK_NAME.to_string(),
            enabled: true,
            state: String::new(),
            chains: Some(vec![ChainDesc::new("Chain 1")]),
            sidechain: None,
            folded: false,
        }
    }
}

impl ChainDesc {
    pub fn new(name: &str) -> ChainDesc {
        ChainDesc {
            name: name.to_string(),
            vol: 0.0,
            pan: 0.0,
            active: true,
            plugins: Vec::new(),
        }
    }
}

impl Default for AudioCfg {
    fn default() -> Self {
        AudioCfg {
            asio: false,
            asio_driver: String::new(),
            wasapi_in: String::new(),
            wasapi_out: String::new(),
            sr: 48000,
            block: 128,
        }
    }
}

impl Default for Session {
    /// The first-run session: two tracks, two returns, one master. Ids are 0 here; the caller
    /// runs [`repair`] after loading.
    fn default() -> Self {
        let mut t2 = Strip::new(Kind::Track, "2 Audio", 8, 2);
        t2.input = Input::Stereo(1);
        Session {
            strips: vec![
                Strip::new(Kind::Track, "1 Audio", 1, 2),
                t2,
                Strip::new(Kind::Return, "Return", 7, 0),
                Strip::new(Kind::Return, "Return", 10, 0),
                Strip::new(Kind::Master, "Main", 3, 0),
            ],
            audio: AudioCfg::default(),
            plugin_dirs: default_plugin_dirs(),
            clap_dirs_added: true,
            plugins: Vec::new(),
            autostart_set: false,
            midi_in: Vec::new(),
            maps: Vec::new(),
            preset: String::new(),
            seen_version: String::new(),
            count_me: true,
            setup_asked: false,
            expanded: false,
            theme: String::new(),
            eq_analyzer: EqAnalyzer::default(),
            park: true,
            favs: Vec::new(),
            hidden_racks: Vec::new(),
            nag_at: 0,
        }
    }
}

/// Standard per-user and system plugin bundles on macOS.
#[cfg(target_os = "macos")]
pub fn default_plugin_dirs() -> Vec<String> {
    let home = std::env::var("HOME").ok().filter(|h| !h.is_empty());
    let mut dirs = Vec::new();
    for format in ["VST3", "VST"] {
        let path = format!("/Library/Audio/Plug-Ins/{format}");
        if let Some(home) = &home {
            dirs.push(format!("{home}{path}"));
        }
        dirs.push(path);
    }
    add_clap_dirs(&mut dirs);
    dirs
}

/// Linux plugin folders offered in a new session: the standard VST3 and VST2 locations plus
/// the NixOS profile locations.
#[cfg(target_os = "linux")]
pub fn default_plugin_dirs() -> Vec<String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let user = std::env::var("USER").unwrap_or_default();
    let mut v = Vec::new();
    // Entries built from an unset HOME or USER would name folders that mean nothing.
    for sub in ["vst3", "vst"] {
        if !home.is_empty() {
            v.push(format!("{home}/.{sub}"));
        }
        v.push(format!("/usr/lib/{sub}"));
        v.push(format!("/usr/local/lib/{sub}"));
        if !home.is_empty() {
            v.push(format!("{home}/.nix-profile/lib/{sub}"));
        }
        if !user.is_empty() {
            v.push(format!("/etc/profiles/per-user/{user}/lib/{sub}"));
        }
        v.push(format!("/run/current-system/sw/lib/{sub}"));
    }
    add_clap_dirs(&mut v);
    v
}

/// Add native CLAP search paths without duplicating user folders.
pub(crate) fn add_clap_dirs(dirs: &mut Vec<String>) {
    let mut add = |path: String| {
        if !path.is_empty() && !dirs.iter().any(|d| d.eq_ignore_ascii_case(&path)) {
            dirs.push(path);
        }
    };
    let home = std::env::var("HOME").ok().filter(|h| !h.is_empty());
    #[cfg(target_os = "linux")]
    {
        if let Some(home) = home {
            add(format!("{home}/.clap"));
        }
        add("/usr/lib/clap".into());
        add("/usr/local/lib/clap".into());
        if let Some(paths) = std::env::var_os("CLAP_PATH") {
            for path in std::env::split_paths(&paths) {
                add(path.to_string_lossy().into_owned());
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let path = "/Library/Audio/Plug-Ins/CLAP";
        if let Some(home) = home {
            add(format!("{home}{path}"));
        }
        add(path.into());
    }
}

/// Highest volume the fader reaches (dB).
pub const VOL_MAX: f32 = 6.0;
/// Highest send level the send bar reaches (dB).
pub const SEND_MAX: f32 = 0.0;

/// Repairs strip ids after a session or preset load (spec: `strip-ops`). If any id
/// is 0 or two strips share an id, every strip gets the id `index + 1` and every group link
/// (`parent`) is cleared. Otherwise nothing changes. Also gives tracks and groups exactly one
/// send per return (short lists are padded with -70 dB, the surplus of long ones is dropped:
/// the UI keeps one send per return, and a stale surplus level would be inherited by the next
/// return inserted), empties the `sends` of returns and the master, clears the `parent` of
/// returns, of the master and of any strip whose parent names no Group, and brings values from
/// the file into the ranges the controls offer (see [`clamp_ranges`]).
///
/// Returns true when the ids were renumbered: MIDI maps stored with these strips name strip
/// ids, so the caller drops them (they would point at whichever strip now has each id).
pub fn repair(strips: &mut [Strip]) -> bool {
    for s in strips.iter_mut() {
        clamp_ranges(s);
    }
    let mut seen = std::collections::HashSet::new();
    let renumber = strips.iter().any(|s| s.id == 0 || !seen.insert(s.id));
    if renumber {
        for (i, s) in strips.iter_mut().enumerate() {
            s.id = i as u32 + 1;
            s.parent = 0;
        }
    }
    // The UI only ever puts tracks and groups in a Group. The engine already ignores any other
    // link, but the UI's block and sibling tests would follow one.
    let groups: std::collections::HashSet<u32> =
        strips.iter().filter(|s| s.kind == Kind::Group).map(|s| s.id).collect();
    for s in strips.iter_mut() {
        if matches!(s.kind, Kind::Return | Kind::Master) || !groups.contains(&s.parent) {
            s.parent = 0;
        }
    }
    let returns = strips.iter().filter(|s| s.kind == Kind::Return).count();
    for s in strips.iter_mut() {
        let n = if matches!(s.kind, Kind::Track | Kind::Group) {
            returns
        } else {
            0
        };
        s.sends.resize(n, DB_OFF);
    }
    renumber
}

/// Choice (the original copies file values as they are): gains above what the controls reach
/// are lowered to the control's top (volume and rack chain volume +6 dB, sends 0 dB), pans are
/// clamped to -1..=1, and a MIDI channel above 16 becomes 0 ("All Channels"). A hand-edited
/// or damaged file can then not drive the outputs at an unbounded gain. Values below -70 dB
/// already mean silence and are kept.
///
/// No float stays non-finite: a number beyond f32's range in the file is read as an infinity,
/// and serde_json writes an infinity as `null`, which no later load accepts (the whole session
/// would be reset). -inf (and NaN) gains become [`DB_OFF`], NaN pans become centre.
fn clamp_ranges(s: &mut Strip) {
    s.vol = gain(s.vol, VOL_MAX);
    s.pan = pan(s.pan);
    for v in &mut s.sends {
        *v = gain(*v, SEND_MAX);
    }
    if s.midi.is_some_and(|c| c > 16) {
        s.midi = Some(0);
    }
    // The Master always plays and has no activator. Left off by a file, its devices would
    // stay unloaded while the engine plays it: the mix would pass them dry.
    if s.kind == Kind::Master {
        s.active = true;
    }
    clamp_chains(&mut s.plugins);
}

/// [`clamp_ranges`] for the rack chains in `descs` (nested racks included): a rack file is
/// read without a strip around it.
pub fn clamp_chains(descs: &mut [PluginDesc]) {
    for d in descs {
        for c in d.chains.iter_mut().flatten() {
            c.vol = gain(c.vol, VOL_MAX);
            c.pan = pan(c.pan);
            clamp_chains(&mut c.plugins);
        }
    }
}

/// A dB gain at most `max`. Finite values below [`DB_OFF`] are kept (they mean silence too).
fn gain(db: f32, max: f32) -> f32 {
    if db.is_nan() || db == f32::NEG_INFINITY {
        DB_OFF
    } else {
        db.min(max)
    }
}

/// Brings the ranges of MIDI maps read from a file to those the UI creates: `min` and `max`
/// in 0..=1 (a non-finite value takes the field's default, 0 or 1). Beyond that range a
/// mapped fader would reach gains no control offers.
pub fn clamp_maps(maps: &mut [Map]) {
    let unit = |v: f32, default: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { default };
    for m in maps {
        m.min = unit(m.min, 0.0);
        m.max = unit(m.max, 1.0);
    }
}

/// A pan in -1..=1.
fn pan(p: f32) -> f32 {
    if p.is_nan() { 0.0 } else { p.clamp(-1.0, 1.0) }
}

/// True for a path written by the Windows program (`C:\...`, `\\server\...`, any backslash):
/// such a path names nothing on Unix.
pub fn is_windows_path(p: &str) -> bool {
    let b = p.as_bytes();
    p.contains('\\') || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// `n` ids for new strips: every one non-zero and not in `taken`. Counts up from the highest
/// id taken, then fills the gaps from 1: a file may hold the id `u32::MAX` (repair keeps any
/// unique non-zero id), and highest + 1 would overflow. Fewer than `n` only when nearly
/// every id is taken.
pub fn fresh_ids(taken: &std::collections::HashSet<u32>, n: usize) -> Vec<u32> {
    let top = taken.iter().copied().max().unwrap_or(0);
    let above = top.checked_add(1).into_iter().flat_map(|a| a..=u32::MAX);
    above.chain(1..=top).filter(|id| !taken.contains(id)).take(n).collect()
}

/// Checks the strip order a preset or session must have: tracks and groups, then returns,
/// then exactly one master as the last strip.
pub fn valid_layout(strips: &[Strip]) -> bool {
    let Some(last) = strips.last() else { return false };
    if last.kind != Kind::Master {
        return false;
    }
    let first_fixed = strips
        .iter()
        .position(|s| matches!(s.kind, Kind::Return | Kind::Master))
        .unwrap_or(strips.len() - 1);
    strips[first_fixed..strips.len() - 1]
        .iter()
        .all(|s| s.kind == Kind::Return)
}

/// Lower-case hex, two digits per byte.
pub fn hex_encode(bytes: &[u8]) -> String {
    const D: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(D[(b >> 4) as usize] as char);
        s.push(D[(b & 15) as usize] as char);
    }
    s
}

/// Decode each byte pair independently. Ignore malformed pairs and an odd final byte.
/// Splitting bytes first keeps damaged non-ASCII states safe to read.
pub fn hex_decode(s: &str) -> Vec<u8> {
    s.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .filter_map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changelog_compares_numeric_components() {
        assert!(version_newer(" 0.3.10 ", "0.3.9\n"));
        assert!(version_newer("0.3.0", "0.3"));
        assert!(version_newer("0.0", ""));
        assert!(!version_newer("0", ""));
        assert!(!version_newer("0.3", "0.3.0"));
        assert!(!version_newer("0.3.10", "0.3.10"));
        for invalid in [" ", "0..3", "0.3.4-beta", "v0.3", "4294967296"] {
            assert!(!version_newer(invalid, "0"));
            assert!(!version_newer("1", invalid));
        }
    }

    #[test]
    fn plugin_fields_are_optional_and_ordered() {
        let old = r#"{"path":"builtin:utility","cid":"","name":"Utility","enabled":true,"state":""}"#;
        let plugin: PluginDesc = serde_json::from_str(old).unwrap();
        assert_eq!(plugin, PluginDesc::builtin(BUILTIN_UTILITY, "Utility"));
        assert_eq!(serde_json::to_string(&plugin).unwrap(), old);

        let mut rack = PluginDesc::rack();
        assert_eq!(rack.sidechain, None);
        assert!(!rack.folded);
        rack.chains = Some(vec![]);
        rack.sidechain = Some(0);
        rack.folded = true;
        assert_eq!(
            serde_json::to_string(&rack).unwrap(),
            concat!(
                r#"{"path":"","cid":"","name":"Audio Effect Rack","enabled":true,"state":"","#,
                r#""chains":[],"sidechain":0,"folded":true}"#
            )
        );
    }

    #[test]
    fn themes_default_to_classic_dark_without_scanlines() {
        assert_eq!(Theme::DEFAULT, Theme::CLASSIC_DARK);
        assert_eq!(Theme::default(), Theme::CLASSIC_DARK);
        assert_eq!(serde_json::from_str::<Theme>("{}").unwrap(), Theme::CLASSIC_DARK);
        for theme in [
            Theme::NIGHT,
            Theme::PEARL,
            Theme::CLASSIC_DARK,
            Theme::CLASSIC_LIGHT,
            Theme::COOL_DARK,
            Theme::WARM_DARK,
        ] {
            assert_eq!(theme.scanlines, 0);
            assert!(serde_json::to_string(&theme).unwrap().ends_with(r#","scanlines":0}"#));
        }
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(hex_encode(&[1, 0xab, 0]), "01ab00");
        assert_eq!(hex_decode("01AB00"), vec![1, 0xab, 0]);
        assert_eq!(hex_decode("01a"), vec![1]);
        assert_eq!(hex_decode("0Fzz+d€x01b"), vec![15, 13, 1]);
    }

    #[test]
    fn default_session_layout() {
        let mut s = Session::default();
        assert!(valid_layout(&s.strips));
        repair(&mut s.strips);
        let ids: Vec<u32> = s.strips.iter().map(|x| x.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn repair_ids_parents_and_sends() {
        // Duplicate id: renumbered 1..n, every parent cleared, short sends padded, long trimmed.
        let mut g = Strip::new(Kind::Group, "G", 0, 2);
        g.id = 7;
        let mut t = Strip::new(Kind::Track, "T", 0, 0);
        t.id = 7;
        t.parent = 7;
        t.sends = vec![-3.0];
        let mut u = Strip::new(Kind::Track, "U", 0, 0);
        u.id = 9;
        u.sends = vec![-1.0, -2.0, -3.0];
        let mut v = vec![
            g,
            t,
            u,
            Strip::new(Kind::Return, "R", 0, 0),
            Strip::new(Kind::Return, "R", 0, 0),
        ];
        v.push(Strip::new(Kind::Master, "M", 0, 0));
        v[3].id = 1;
        v[4].id = 2;
        v[5].id = 3;
        repair(&mut v);
        assert_eq!(v.iter().map(|s| s.id).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5, 6]);
        assert!(v.iter().all(|s| s.parent == 0));
        assert_eq!(v[1].sends, vec![-3.0, -70.0]);
        assert_eq!(v[2].sends, vec![-1.0, -2.0]);
        assert!(v[3].sends.is_empty());
        // Unique ids: nothing renumbered, links to a group kept, a link to no group cleared.
        let mut w = v.clone();
        w[2].parent = 1;
        w[1].parent = 99;
        repair(&mut w);
        assert_eq!((w[1].parent, w[2].parent), (0, 1));
    }

    #[test]
    fn repair_clears_parents_the_ui_never_makes() {
        let mut v = Session::default().strips;
        v.insert(0, Strip::new(Kind::Group, "G", 0, 2));
        repair(&mut v);
        // Ids 1..=6: G, two tracks, two returns, master.
        let valid = {
            let mut v = v.clone();
            v[1].parent = 1;
            v[2].parent = 1;
            v
        };
        let mut w = valid.clone();
        assert!(!repair(&mut w));
        assert_eq!(w, valid, "links to a group are kept");
        w[3].parent = 1;
        w[5].parent = 1;
        w[2].parent = 4;
        w[0].parent = 77;
        assert!(!repair(&mut w));
        assert_eq!(w.iter().map(|s| s.parent).collect::<Vec<_>>(), vec![0, 1, 0, 0, 0, 0]);
        let once = w.clone();
        repair(&mut w);
        assert_eq!(w, once, "idempotent");
    }

    #[test]
    fn repair_leaves_one_send_per_return() {
        let mut v = Session::default().strips;
        repair(&mut v);
        let valid = v.clone();
        v[0].sends = vec![-1.0, -2.0, -6.0, 0.0];
        v[2].sends = vec![-6.0];
        v[4].sends = vec![-6.0, -6.0];
        assert!(!repair(&mut v));
        assert_eq!(v[0].sends, vec![-1.0, -2.0]);
        assert!(v[2].sends.is_empty() && v[4].sends.is_empty());
        let once = v.clone();
        repair(&mut v);
        assert_eq!(v, once, "idempotent");
        let mut w = valid.clone();
        repair(&mut w);
        assert_eq!(w, valid, "a valid session is left alone");
    }

    #[test]
    fn repair_clamps_values_from_files() {
        let mut s = Strip::new(Kind::Track, "T", 0, 2);
        s.id = 1;
        s.vol = 400.0;
        s.pan = -3.0;
        s.sends = vec![12.0, -200.0];
        s.midi = Some(200);
        let mut rack = PluginDesc::rack();
        if let Some(c) = rack.chains.as_mut() {
            c[0].vol = 50.0;
            c[0].pan = 2.0;
        }
        s.plugins.push(rack);
        let mut v = vec![
            s,
            Strip::new(Kind::Return, "R", 0, 0),
            Strip::new(Kind::Return, "R", 0, 0),
        ];
        v.push(Strip::new(Kind::Master, "M", 0, 0));
        repair(&mut v);
        assert_eq!((v[0].vol, v[0].pan), (6.0, -1.0));
        assert_eq!(v[0].sends, vec![0.0, -200.0]);
        assert_eq!(v[0].midi, Some(0));
        let c = &v[0].plugins[0].chains.as_ref().unwrap()[0];
        assert_eq!((c.vol, c.pan), (6.0, 1.0));
        // A Master switched off in a file is on again; other strips keep their state.
        v[0].active = false;
        v[3].active = false;
        repair(&mut v);
        assert!(!v[0].active && v[3].active);
        // Values inside the ranges are left exactly as they are.
        let mut d = Session::default().strips;
        d[0].vol = -12.670585;
        d[0].pan = 0.35999966;
        d[0].midi = Some(16);
        let before = d.clone();
        repair(&mut d);
        for (a, b) in d.iter().zip(&before) {
            assert_eq!((a.vol, a.pan, &a.sends, a.midi), (b.vol, b.pan, &b.sends, b.midi));
        }
    }

    #[test]
    fn repair_leaves_no_float_non_finite() {
        // What a number beyond f32's range in a file becomes; NaN for good measure.
        let (inf, nan) = (f32::INFINITY, f32::NAN);
        let mut s = Strip::new(Kind::Track, "T", 0, 3);
        s.id = 1;
        s.vol = -inf;
        s.pan = nan;
        s.sends = vec![-inf, inf, nan];
        let mut rack = PluginDesc::rack();
        let mut inner = PluginDesc::rack();
        if let Some(c) = inner.chains.as_mut() {
            (c[0].vol, c[0].pan) = (nan, -inf);
        }
        if let Some(c) = rack.chains.as_mut() {
            (c[0].vol, c[0].pan) = (inf, inf);
            c[0].plugins.push(inner);
        }
        s.plugins.push(rack);
        let mut m = Strip::new(Kind::Master, "M", 0, 0);
        m.id = 5;
        m.vol = nan;
        let mut v = vec![
            s,
            Strip::new(Kind::Return, "R", 0, 0),
            Strip::new(Kind::Return, "R", 0, 0),
        ];
        v[1].id = 2;
        v[2].id = 3;
        v[1].sends = vec![];
        v.push(Strip::new(Kind::Return, "R", 0, 0));
        v[3].id = 4;
        v.push(m);
        assert!(!repair(&mut v));
        assert_eq!((v[0].vol, v[0].pan), (DB_OFF, 0.0));
        assert_eq!(v[0].sends, vec![DB_OFF, SEND_MAX, DB_OFF]);
        let c = &v[0].plugins[0].chains.as_ref().unwrap()[0];
        assert_eq!((c.vol, c.pan), (VOL_MAX, 1.0));
        let c = &c.plugins[0].chains.as_ref().unwrap()[0];
        assert_eq!((c.vol, c.pan), (DB_OFF, -1.0));
        assert_eq!(v[4].vol, DB_OFF);
        // Finite low values still mean silence and are kept.
        v[0].vol = -1e30;
        repair(&mut v);
        assert_eq!(v[0].vol, -1e30);
    }

    #[test]
    fn map_ranges_are_clamped_to_unit() {
        let map = |min, max| Map {
            msg: [0xB0, 7],
            target: Target::Vol(1),
            min,
            max,
        };
        let (inf, nan) = (f32::INFINITY, f32::NAN);
        let mut v = vec![
            map(-0.5, 100.0),
            map(-inf, inf),
            map(nan, nan),
            map(inf, -inf),
            map(0.75, 0.25),
        ];
        clamp_maps(&mut v);
        let got: Vec<_> = v.iter().map(|m| (m.min, m.max)).collect();
        // In-range values, an inverted range included, are kept as they are.
        assert_eq!(got, vec![(0.0, 1.0), (0.0, 1.0), (0.0, 1.0), (0.0, 1.0), (0.75, 0.25)]);
    }

    #[test]
    fn windows_paths() {
        assert!(is_windows_path(r"C:\Program Files\Common Files\VST3"));
        assert!(is_windows_path("d:/x.dll"));
        assert!(is_windows_path(r"\\server\share\a.vst3"));
        assert!(!is_windows_path("/usr/lib/vst3"));
        assert!(!is_windows_path("builtin:limiter"));
        assert!(!is_windows_path(""));
    }

    #[test]
    fn enum_forms() {
        assert_eq!(
            serde_json::to_string(&Out::Ext(Input::Stereo(1))).unwrap(),
            r#"{"Ext":{"Stereo":1}}"#
        );
        assert_eq!(serde_json::to_string(&Target::Send(3, 1)).unwrap(), r#"{"Send":[3,1]}"#);
        assert_eq!(serde_json::to_string(&Input::None).unwrap(), r#""None""#);
    }

    #[test]
    fn new_id_after_the_largest_id_is_fresh() {
        let mut m = Strip::new(Kind::Master, "M", 0, 0);
        m.id = u32::MAX;
        let mut v = vec![m];
        assert!(!repair(&mut v), "a unique non-zero id is kept");
        let taken = v.iter().map(|s| s.id).collect();
        let id = std::panic::catch_unwind(|| fresh_ids(&taken, 1));
        assert!(matches!(id.as_deref(), Ok(&[n]) if n != 0 && n != u32::MAX), "{id:?}");
    }

    #[test]
    fn fresh_ids_fill_gaps_when_the_largest_is_taken() {
        let fresh = |ids: &[u32], n| fresh_ids(&ids.iter().copied().collect(), n);
        assert_eq!(fresh(&[], 1), [1]);
        assert_eq!(fresh(&[1, 2, 5], 2), [6, 7]);
        assert_eq!(fresh(&[u32::MAX], 1), [1]);
        assert_eq!(fresh(&[2, u32::MAX, 1, 4], 3), [3, 5, 6]);
        assert_eq!(fresh(&[3, 1, u32::MAX - 1, 2], 3), [u32::MAX, 4, 5]);
        assert_eq!(fresh(&[7], 0), [0u32; 0]);
    }
}
