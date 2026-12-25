//! Session, presets and scan cache use compact JSON. Racks and themes use pretty JSON (2 spaces).
use crate::model::{self, Entry, PluginDesc, Preset, Session, Theme};
use crate::paths;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

mod ask;
pub(crate) mod salvage;

/// Opens the session at start-up. Returns `(session, existed, notice)`: see
/// [`load_session_from`] for the first two. `notice` tells the user what was lost and where the
/// original is; without one the file was sound, and a copy of it is kept (at most one a day).
pub fn open_session(path: &Path) -> (Session, bool, Option<String>) {
    let opened = read_session(path);
    if let (_, true, None) = opened
        && let Ok(bytes) = std::fs::read(path)
    {
        keep_good_copy(path, &bytes);
    }
    opened
}

/// Reads a session file. Returns `(session, existed)`: a missing or unreadable file gives the
/// default session, and `existed` says whether the file was there (used for "What's new").
/// Parts that cannot be read are left out or take their defaults, the rest is kept.
/// The strips are passed through `model::repair` and the maps through `model::clamp_maps`.
pub fn load_session_from(path: &Path) -> (Session, bool) {
    let (s, existed, _) = read_session(path);
    (s, existed)
}

const LOST: &str = "The session could not be read, so a new one was started.";
const LOST_PART: &str = "Part of the session could not be read.";

fn read_session(path: &Path) -> (Session, bool, Option<String>) {
    let mut moved = None;
    let (mut s, existed, mut lost, bytes) = match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Session>(&bytes) {
            Ok(s) => (s, true, None, bytes),
            Err(_) => match salvage::session(&bytes) {
                Some(s) => (s, true, Some(LOST_PART), bytes),
                None => (Session::default(), true, Some(LOST), bytes),
            },
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Session::default(), false, None, Vec::new()),
        Err(_) => {
            // It exists but cannot be read (permissions, I/O error): move it aside so the
            // next save does not replace it with the defaults.
            let bad = bad_copy_path(path);
            moved = std::fs::rename(path, &bad).is_ok().then_some(bad);
            (Session::default(), true, Some(LOST), Vec::new())
        }
    };
    from_windows(&mut s);
    // An overflowing JSON number would otherwise turn into null on save.
    let defaults = model::EqAnalyzer::default();
    if !s.eq_analyzer.range.is_finite() {
        s.eq_analyzer.range = defaults.range;
    }
    if !s.eq_analyzer.tilt.is_finite() {
        s.eq_analyzer.tilt = defaults.tilt;
    }
    if !s.clap_dirs_added {
        if model::version_newer("0.4.6", &s.seen_version) {
            model::add_clap_dirs(&mut s.plugin_dirs);
        }
        s.clap_dirs_added = true;
    }
    // Choice: a session whose strip order is broken (the preset check fails) gets the default
    // strips, so the mixer always has its Master last; everything else in the file but the
    // maps is kept.
    let own_strips = model::valid_layout(&s.strips);
    if !own_strips {
        s.strips = Session::default().strips;
    }
    // Maps name strip ids: when the file's strips were replaced, or their ids had to be
    // renumbered, the maps would drive whichever strip now has each id, so they are dropped.
    let renumbered = model::repair(&mut s.strips);
    if !own_strips || (renumbered && !s.maps.is_empty()) {
        s.maps.clear();
        lost = lost.or(Some(LOST_PART));
    }
    model::clamp_maps(&mut s.maps);
    let notice = lost.map(|what| notice(what, moved.or_else(|| keep_bad_copy(path, &bytes))));
    (s, existed, notice)
}

/// Status text for a file that lost something on loading.
fn notice(what: &str, copy: Option<PathBuf>) -> String {
    match copy {
        Some(copy) => format!("{what} The original is kept as {}", copy.display()),
        None => what.to_string(),
    }
}

/// `path` with `suffix` added to its file name.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Name of the copy kept of a file that could not be used as it is: `session.json.bad`.
pub fn bad_copy_path(path: &Path) -> PathBuf {
    beside(path, ".bad")
}

/// Choice: a file that cannot be used as it is would be replaced by what could be read of it at
/// the next save, so a copy of it is kept first (one copy, `session.json.bad`, replaced by the
/// next unusable file). An empty file holds nothing worth keeping and leaves an older copy alone.
/// Returns where the copy is.
fn keep_bad_copy(path: &Path, bytes: &[u8]) -> Option<PathBuf> {
    let bad = bad_copy_path(path);
    (!bytes.is_empty() && write_atomic(&bad, bytes).is_ok()).then_some(bad)
}

/// How many copies of sound sessions are kept.
const GOOD_COPIES: usize = 5;

/// Keeps `bytes`, a session that loaded properly, as `session.json.1` and moves the older copies
/// up to `session.json.5`. At most one a day and none without a change, so that starting often
/// does not push the older ones out. A failure only costs the copy.
fn keep_good_copy(path: &Path, bytes: &[u8]) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let copy = |n: usize| beside(path, &format!(".{n}"));
    let day = |t: SystemTime| t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() / 86400);
    let newest = copy(1);
    let taken = std::fs::metadata(&newest).and_then(|m| m.modified());
    if taken.is_ok_and(|t| day(t) == day(SystemTime::now()))
        || std::fs::read(&newest).is_ok_and(|old| old == bytes)
        // Written whole before the others move.
        || write_atomic(&copy(0), bytes).is_err()
    {
        return;
    }
    for n in (0..GOOD_COPIES).rev() {
        let _ = std::fs::rename(copy(n), copy(n + 1));
    }
}

/// Writes `bytes` to `path` without ever leaving a partly written `path`: they go to `tmp`
/// first (created or truncated), are flushed to the disk, and `tmp` is then renamed over
/// `path`. On an error `path` is untouched and `tmp` is removed.
fn write_via(path: &Path, tmp: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let res = (|| {
        let mut f = std::fs::File::create(tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    res
}

/// [`write_via`] with the temp file `<path>.tmp`.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_via(path, &beside(path, ".tmp"), bytes)
}

/// When loading a session imported from Windows, its plugin folders and plugin catalogue
/// name Windows paths that do not exist here. Those folders are dropped (the platform
/// default folders are used when none is left) and so are those catalogue entries (an empty
/// catalogue starts a scan). Strip plugins with Windows paths are kept as they are: they show
/// as not found and stay in the file. Device names (`wasapi_in`, `wasapi_out`, `in_dev`,
/// `out_dev`) are kept: a device that does not exist is simply not connected.
fn from_windows(s: &mut Session) {
    let n = s.plugin_dirs.len();
    s.plugin_dirs.retain(|d| !model::is_windows_path(d));
    if s.plugin_dirs.is_empty() && n > 0 {
        s.plugin_dirs = model::default_plugin_dirs();
    }
    s.plugins.retain(|e| !model::is_windows_path(&e.path));
}

/// Writes the session to `session.tmp` next to `session.json`, then renames it over
/// `session.json`. Creates the folder.
pub fn save_session(s: &Session) -> std::io::Result<()> {
    save_session_to(&paths::session_file(), s)
}

/// [`save_session`] for an explicit file; the temp file is `path` with the extension `tmp`.
pub fn save_session_to(path: &Path, s: &Session) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // `session.tmp`, as the original names it (data-model 2.1).
    write_via(path, &path.with_extension("tmp"), &serde_json::to_vec(s)?)
}

/// Preset names (file stems of `*.json` in the presets folder), sorted.
pub fn list_presets() -> Vec<String> {
    list_presets_in(&paths::presets_dir())
}

/// [`list_presets`] for an explicit folder. A missing folder gives an empty list.
pub fn list_presets_in(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| p.file_stem().and_then(|s| s.to_str()).map(str::to_string))
        .collect();
    names.sort();
    names
}

/// Removes the characters `\ / : * ? " < > |` from a preset name.
pub fn clean_preset_name(name: &str) -> String {
    name.chars().filter(|c| !r#"\/:*?"<>|"#.contains(*c)).collect()
}

/// Writes `<presets>/<name>.json` (creates the folder).
pub fn save_preset(name: &str, p: &Preset) -> std::io::Result<()> {
    save_preset_in(&paths::presets_dir(), name, p)
}

/// [`save_preset`] for an explicit folder. Written through `<name>.json.tmp` and a rename, so a
/// failed write (full disk) leaves an existing preset of that name intact.
pub fn save_preset_in(dir: &Path, name: &str, p: &Preset) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    write_atomic(&dir.join(format!("{name}.json")), &serde_json::to_vec(p)?)
}

/// Reads and checks a preset file. Errors, as shown in the status line:
/// "Could not load preset: {io or serde error}" or "Not a valid Bubbleton preset" (layout check
/// `model::valid_layout`). On success the strips are passed through `model::repair` and the
/// maps through `model::clamp_maps`. As in a session, parts that cannot be read are left out:
/// the notice then tells so, and a copy is kept as `<name>.json.bad`.
pub fn open_preset(path: &Path) -> Result<(Preset, Option<String>), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Could not load preset: {e}"))?;
    let (mut p, mut lost) = match serde_json::from_slice::<Preset>(&bytes) {
        Ok(p) => (p, false),
        Err(e) => match salvage::preset(&bytes) {
            Some(p) => (p, true),
            None => return Err(format!("Could not load preset: {e}")),
        },
    };
    if !model::valid_layout(&p.strips) {
        return Err("Not a valid Bubbleton preset".to_string());
    }
    if model::repair(&mut p.strips) && !p.maps.is_empty() {
        p.maps.clear();
        lost = true;
    }
    model::clamp_maps(&mut p.maps);
    let notice = lost.then(|| notice("Part of the preset could not be read.", keep_bad_copy(path, &bytes)));
    Ok((p, notice))
}

/// [`open_preset`] without the notice.
pub fn load_preset(path: &Path) -> Result<Preset, String> {
    open_preset(path).map(|(p, _)| p)
}

/// Trim before dropping forbidden filename characters, preserving any spaces they expose.
pub fn clean_rack_name(name: &str) -> String {
    clean_preset_name(name.trim())
}

/// Save a bare rack description, including its stored plugin states.
pub fn save_rack(name: &str, rack: &PluginDesc) -> Result<PathBuf, String> {
    let clean = clean_rack_name(name);
    if clean.is_empty() {
        return Err("Empty rack name".into());
    }
    let dir = paths::racks_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{clean}.bubbletonrack"));
    let bytes = serde_json::to_vec_pretty(rack).map_err(|e| e.to_string())?;
    write_atomic(&path, &bytes).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Load a rack for insertion into another session. Only track input (id 0)
/// is portable across sessions, so discard references to the sender's strips.
pub fn load_rack_desc(path: &Path) -> Result<PluginDesc, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("Could not load rack: {e}"))?;
    let mut rack: PluginDesc = serde_json::from_str(&text).map_err(|e| format!("Could not load rack: {e}"))?;
    if rack.chains.is_none() {
        return Err("Not a Bubbleton rack".into());
    }
    // The rack goes into a strip unchecked: its gains must be in range and finite, or the next
    // session save writes `null` and the session after it no longer loads.
    model::clamp_chains(std::slice::from_mut(&mut rack));
    for chain in rack.chains.iter_mut().flatten() {
        for plugin in &mut chain.plugins {
            if plugin.sidechain != Some(0) {
                plugin.sidechain = None;
            }
        }
    }
    if let Some(stem) = path.file_stem().filter(|s| !s.is_empty()) {
        rack.name = stem.to_string_lossy().into_owned();
    }
    Ok(rack)
}

/// Saved rack names and paths in browser order.
pub fn list_racks() -> Vec<(String, PathBuf)> {
    list_files(&paths::racks_dir(), "bubbletonrack")
}

/// User theme names and paths in menu order: Bubbleton themes (`.json`) and Ableton Live
/// themes (`.ask`), both in any letter case.
pub fn list_themes() -> Vec<(String, PathBuf)> {
    list_matching(&paths::themes_dir(), |p| {
        has_extension(p, "json") || has_extension(p, "ask")
    })
}

/// Files of `dir` whose extension is `extension` exactly, sorted by path.
fn list_files(dir: &Path, extension: &str) -> Vec<(String, PathBuf)> {
    list_matching(dir, |p| p.extension().is_some_and(|ext| ext == extension))
}

/// Files of `dir` (created if missing) whose path passes `keep`, with their stems, by path.
fn list_matching(dir: &Path, keep: impl Fn(&Path) -> bool) -> Vec<(String, PathBuf)> {
    let _ = std::fs::create_dir_all(dir);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| keep(p) && p.is_file())
        .filter_map(|path| {
            let name = path.file_stem()?.to_string_lossy().into_owned();
            Some((name, path))
        })
        .collect();
    files.sort_by(|a, b| a.1.cmp(&b.1));
    files
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .is_some_and(|ext| ext.as_encoded_bytes().eq_ignore_ascii_case(extension.as_bytes()))
}

/// Error text for a Live theme that cannot be read.
pub const ASK_INVALID: &str = "Bubbleton can't read this Ableton theme. Themes from Live 10 and newer work.";
/// Error text for any other theme file that cannot be read.
pub const THEME_INVALID: &str = "Not a valid theme file";

/// Reads a theme file by its extension: `.ask` is an Ableton Live theme, converted; anything
/// else is a Bubbleton theme (JSON, missing colours from Classic Dark).
pub fn read_theme_file(path: &Path) -> Result<Theme, &'static str> {
    if has_extension(path, "ask") {
        let text = std::fs::read_to_string(path).map_err(|_| ASK_INVALID)?;
        ask::convert(&text).ok_or(ASK_INVALID)
    } else {
        load_theme_file(path).ok_or(THEME_INVALID)
    }
}

/// A dropped theme: read it, then copy the file as it is into the Themes folder (a failed copy
/// does not stop the theme from being used). The copy keeps the file's own name unless a
/// different theme already has it: then it takes the first free name with a number ("Blue 2.json"),
/// so a theme the user made is never replaced. A file with the same bytes is reused as it is.
/// Returns the theme's name, the stem of the file in the Themes folder.
pub fn import_theme_file(src: &Path) -> Result<(String, Theme), String> {
    let theme = read_theme_file(src)?;
    let stem = src.file_stem().ok_or(THEME_INVALID)?.to_string_lossy().into_owned();
    let Ok(bytes) = std::fs::read(src) else {
        return Ok((stem, theme));
    };
    let dir = paths::themes_dir();
    let ext = src.extension().map(|e| e.to_string_lossy().into_owned());
    // Bounded so a folder that cannot be read or written ends the search.
    for n in 1..=1000 {
        let name = if n == 1 { stem.clone() } else { format!("{stem} {n}") };
        let dest = dir.join(match &ext {
            Some(ext) => format!("{name}.{ext}"),
            None => name.clone(),
        });
        match std::fs::read(&dest) {
            Ok(existing) if existing == bytes => return Ok((name, theme)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let _ = std::fs::create_dir_all(&dir).and_then(|()| write_atomic(&dest, &bytes));
                return Ok((name, theme));
            }
            // A different theme, or something that is not a readable file (a folder).
            _ => {}
        }
    }
    Ok((stem, theme))
}

/// Reads `theme.json`; `None` when it is missing or not a theme.
pub fn load_theme() -> Option<Theme> {
    load_theme_from(&crate::paths::theme_file())
}

/// Read a theme from an explicit path, using Classic Dark for missing colours.
pub fn load_theme_file(path: &Path) -> Option<Theme> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub use load_theme_file as load_theme_from;

/// Writes `theme.json` as pretty JSON with a 2-space indent and no trailing newline.
pub fn save_theme(t: &Theme) -> std::io::Result<()> {
    save_theme_to(&paths::theme_file(), t)
}

/// [`save_theme`] for an explicit file (creates its folder).
pub fn save_theme_to(path: &Path, t: &Theme) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // serde_json's pretty printer indents with two spaces and adds no final newline.
    write_atomic(path, &serde_json::to_vec_pretty(t)?)
}

/// `path -> (mtime in ns since 1970, size in bytes, entries)`.
pub type ScanCache = HashMap<String, (u64, u64, Vec<Entry>)>;

/// Empty when the file is missing or invalid.
pub fn load_scan_cache() -> ScanCache {
    load_scan_cache_from(&paths::scan_cache_file())
}

/// [`load_scan_cache`] for an explicit file.
pub fn load_scan_cache_from(path: &Path) -> ScanCache {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_scan_cache(c: &ScanCache) {
    let _ = save_scan_cache_to(&paths::scan_cache_file(), c);
}

/// Writes the cache compact, creating its folder. The cache can be rebuilt, so callers may
/// ignore the error.
pub fn save_scan_cache_to(path: &Path, c: &ScanCache) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_atomic(path, &serde_json::to_vec(c)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, Strip};
    use std::path::PathBuf;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bubbleton-persist-unit-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn unreadable_session_is_moved_aside() {
        // A folder where the file should be: reading fails with an error other than "not found".
        let d = tmp_dir("unreadable");
        let path = d.join("session.json");
        std::fs::create_dir_all(path.join("inner")).unwrap();
        let (s, existed) = load_session_from(&path);
        assert!(existed);
        assert_eq!(s.strips.len(), Session::default().strips.len());
        assert!(
            !path.exists(),
            "the unreadable entry is out of the way of the next save"
        );
        assert!(d.join("session.json.bad").join("inner").is_dir());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn clean_name_drops_forbidden_chars() {
        assert_eq!(clean_preset_name(r#"a\b/c:d*e?f"g<h>i|j k"#), "abcdefghij k");
        assert_eq!(clean_rack_name(r#"  a\b/c:d*e?f"g<h>i|j k  "#), "abcdefghij k");
        assert_eq!(clean_rack_name("  / Room |  "), " Room ");
    }

    #[test]
    fn rack_requires_chains_and_only_allows_trailing_whitespace() {
        let d = tmp_dir("rack");
        let path = d.join("Drums.bubbletonrack");
        let plugin = r#"{"path":"","cid":"","name":"Old","enabled":true,"state":"""#;
        for suffix in ["}", r#","chains":null}"#] {
            std::fs::write(&path, format!("{plugin}{suffix}")).unwrap();
            assert_eq!(load_rack_desc(&path).unwrap_err(), "Not a Bubbleton rack");
        }
        let rack = format!(r#"{plugin},"chains":[]}}"#);
        std::fs::write(&path, format!("{rack} \t\r\n")).unwrap();
        assert_eq!(load_rack_desc(&path).unwrap().name, "Drums");
        std::fs::write(&path, format!("{rack}x")).unwrap();
        assert!(load_rack_desc(&path).unwrap_err().contains("trailing characters"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rack_gains_from_files_are_finite_and_in_range() {
        // 1e39 is beyond f32: serde reads it as an infinity, which would be saved as `null`.
        let d = tmp_dir("rack-floats");
        let path = d.join("Wide.bubbletonrack");
        let inner = r#"{"path":"","cid":"","name":"In","enabled":true,"state":"","chains":[{"name":"C","vol":1e39,"pan":0.5,"active":true,"plugins":[]}]}"#;
        let rack = format!(
            r#"{{"path":"","cid":"","name":"Out","enabled":true,"state":"","chains":[{{"name":"C","vol":-1e39,"pan":-1e39,"active":true,"plugins":[{inner}]}}]}}"#
        );
        std::fs::write(&path, rack).unwrap();
        let r = load_rack_desc(&path).unwrap();
        let outer = &r.chains.as_ref().unwrap()[0];
        let inner = &outer.plugins[0].chains.as_ref().unwrap()[0];
        assert_eq!((outer.vol, outer.pan), (model::DB_OFF, -1.0));
        assert_eq!((inner.vol, inner.pan), (model::VOL_MAX, 0.5));
        let text = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<PluginDesc>(&text).unwrap(), r);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn missing_session_is_default() {
        let d = tmp_dir("missing");
        let (s, existed) = load_session_from(&d.join("session.json"));
        assert!(!existed);
        let mut def = Session::default();
        model::repair(&mut def.strips);
        assert_eq!(s, def);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn invalid_session_is_default_but_existed() {
        let d = tmp_dir("invalid");
        let f = d.join("session.json");
        std::fs::write(&f, b"{not json").unwrap();
        let (s, existed) = load_session_from(&f);
        assert!(existed);
        assert_eq!(s.strips.len(), 5);
        assert_eq!(s.strips.iter().map(|x| x.id).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5]);
        // The unusable file is kept before the defaults overwrite it.
        assert_eq!(std::fs::read(bad_copy_path(&f)).unwrap(), b"{not json");
        assert_eq!(bad_copy_path(&f), d.join("session.json.bad"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn bad_layout_gets_default_strips_and_keeps_rest() {
        let d = tmp_dir("layout");
        let f = d.join("session.json");
        let s = Session {
            strips: vec![
                Strip::new(Kind::Master, "Main", 3, 0),
                Strip::new(Kind::Track, "T", 1, 0),
            ],
            preset: "Keep".into(),
            ..Session::default()
        };
        save_session_to(&f, &s).unwrap();
        let (l, existed) = load_session_from(&f);
        assert!(existed);
        assert_eq!(l.preset, "Keep");
        assert_eq!(l.strips.len(), 5);
        assert!(model::valid_layout(&l.strips));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn partial_session_takes_defaults() {
        let d = tmp_dir("partial");
        let f = d.join("session.json");
        std::fs::write(&f, br#"{"preset":"P","unknown":1}"#).unwrap();
        let (s, _) = load_session_from(&f);
        assert_eq!(s.preset, "P");
        assert_eq!(s.audio.sr, 48000);
        assert_eq!(s.strips.len(), 5);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn theme_missing_fields_default() {
        let d = tmp_dir("theme");
        let f = d.join("theme.json");
        std::fs::write(&f, br#"{"text":[1,2,3]}"#).unwrap();
        let t = load_theme_from(&f).unwrap();
        assert_eq!(t.text, [1, 2, 3]);
        assert_eq!(t.win_bg, Theme::default().win_bg);
        std::fs::write(&f, b"[]x").unwrap();
        assert!(load_theme_from(&f).is_none());
        assert!(load_theme_from(&d.join("nope.json")).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn scan_cache_round_trip_and_invalid() {
        let d = tmp_dir("scan");
        let f = d.join("sub").join("scan_cache.json");
        assert!(load_scan_cache_from(&f).is_empty());
        let mut c = ScanCache::new();
        c.insert(
            "/x/a.so".into(),
            (
                123,
                456,
                vec![Entry {
                    name: "A".into(),
                    path: "/x/a.so".into(),
                    cid: String::new(),
                    vst3: false,
                }],
            ),
        );
        c.insert("/x/b.so".into(), (1, 2, vec![]));
        save_scan_cache_to(&f, &c).unwrap();
        assert_eq!(load_scan_cache_from(&f), c);
        std::fs::write(&f, b"garbage").unwrap();
        assert!(load_scan_cache_from(&f).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
