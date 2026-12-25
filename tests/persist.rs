//! Persistence format, paths, racks, themes, presets, and round-trip integration checks.
use bubbleton::model::{self, ChainDesc, Kind, Map, PluginDesc, Preset, Session, Strip, Target, Theme};
use bubbleton::paths;
use bubbleton::persist::{self, ScanCache};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Serialises the tests that set environment variables.
static ENV: Mutex<()> = Mutex::new(());

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn tmp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bubbleton-persist-it-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A rich synthetic session covering audio tracks, MIDI track, group, returns, master,
/// plugins, racks, and MIDI mappings.
fn sample_session_value() -> serde_json::Value {
    let mut s = Session::default();
    let mut grp = Strip::new(Kind::Group, "Drums", 2, 2);
    grp.id = 10;
    let mut midi = Strip::new(Kind::Track, "Synth", 4, 2);
    midi.id = 11;
    midi.midi = Some(0);
    s.strips.insert(1, grp);
    s.strips.insert(3, midi);
    for (i, strip) in s.strips.iter_mut().enumerate().filter(|(_, strip)| strip.id == 0) {
        strip.id = i as u32 + 1;
    }
    s.maps.push(Map {
        msg: [0xB0, 7],
        target: Target::Vol(1),
        min: 0.0,
        max: 1.0,
    });
    serde_json::to_value(&s).unwrap()
}

/// Writes `v` as `session.json` in a fresh folder and loads it.
fn load_value(tag: &str, v: &serde_json::Value) -> (Session, bool, PathBuf) {
    let d = tmp_dir(tag);
    let f = d.join("session.json");
    std::fs::write(&f, serde_json::to_vec(v).unwrap()).unwrap();
    let (s, existed) = persist::load_session_from(&f);
    (s, existed, d)
}

#[test]
fn presets_list_save_load_errors() {
    let d = tmp_dir("presets");
    let dir = d.join("Presets");
    assert!(persist::list_presets_in(&dir).is_empty());
    let mut p = Preset {
        strips: Session::default().strips,
        maps: vec![Map {
            msg: [0xB0, 7],
            target: Target::Vol(1),
            min: 0.0,
            max: 1.0,
        }],
    };
    model::repair(&mut p.strips);
    for n in ["zeta", "Alpha", "beta"] {
        persist::save_preset_in(&dir, n, &p).unwrap();
    }
    std::fs::write(dir.join("notes.txt"), "x").unwrap();
    std::fs::write(dir.join("noext"), "x").unwrap();
    std::fs::create_dir_all(dir.join("folder.json")).unwrap();
    assert_eq!(persist::list_presets_in(&dir), vec!["Alpha", "beta", "zeta"]);

    assert_eq!(persist::load_preset(&dir.join("beta.json")).unwrap(), p);
    assert_eq!(persist::clean_preset_name("a/b:c?"), "abc");

    let e = persist::load_preset(&dir.join("missing.json")).unwrap_err();
    assert!(e.starts_with("Could not load preset: "), "{e}");
    std::fs::write(dir.join("bad.json"), "{}").unwrap();
    assert_eq!(
        persist::load_preset(&dir.join("bad.json")).unwrap_err(),
        "Could not load preset: missing field `strips` at line 1 column 2"
    );
    let mut wrong = p.clone();
    wrong.strips.reverse();
    persist::save_preset_in(&dir, "wrong", &wrong).unwrap();
    assert_eq!(
        persist::load_preset(&dir.join("wrong.json")).unwrap_err(),
        "Not a valid Bubbleton preset"
    );
    std::fs::write(dir.join("empty.json"), r#"{"strips":[]}"#).unwrap();
    assert_eq!(
        persist::load_preset(&dir.join("empty.json")).unwrap_err(),
        "Not a valid Bubbleton preset"
    );

    // Ids repaired on load: duplicate ids are renumbered and group links cleared.
    let mut dup = p.clone();
    dup.strips[1].id = dup.strips[0].id;
    dup.strips[2].parent = 5;
    persist::save_preset_in(&dir, "dup", &dup).unwrap();
    let l = persist::load_preset(&dir.join("dup.json")).unwrap();
    assert_eq!(
        l.strips.iter().map(|s| s.id).collect::<Vec<_>>(),
        (1..=l.strips.len() as u32).collect::<Vec<_>>()
    );
    assert!(l.strips.iter().all(|s| s.parent == 0));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn legacy_and_current_session_fields_round_trip() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let mut legacy = serde_json::json!({
        "seen_version": "0.1.0",
        "strips": [{
            "id": 3, "kind": "Master", "name": "Main", "color": 3, "input": "None", "out": {"Ext":{"Stereo":0}},
            "vol": 0.0, "pan": 0.0, "sends": [], "active": true, "solo": false, "pre": false,
            "plugins": [{"path":"builtin:utility", "cid":"", "name":"Utility", "enabled":true, "state":""}]
        }]
    });
    let (old, existed, d) = load_value("legacy", &legacy);
    assert!(existed && !old.expanded && old.theme.is_empty());
    assert!(old.favs.is_empty() && old.hidden_racks.is_empty());
    assert!(old.park);
    let plugin = &old.strips[0].plugins[0];
    assert_eq!(plugin.sidechain, None);
    assert!(!plugin.folded);
    let file = d.join("session.json");
    persist::save_session_to(&file, &old).unwrap();
    assert!(
        read(&file)
            .contains(r#""seen_version":"0.1.0","count_me":true,"setup_asked":false,"expanded":false,"theme":"""#)
    );

    legacy["seen_version"] = "0.3.10".into();
    legacy["expanded"] = true.into();
    legacy["theme"] = "Warm Dark".into();
    legacy["strips"][0]["plugins"] = serde_json::json!([
        {"path":"builtin:gate","cid":"","name":"Adaptive Gate","enabled":true,"state":"01","sidechain":0},
        {"path":"Comp.vst3","cid":"AA","name":"Comp","enabled":true,"state":"02","sidechain":3,"folded":true},
        {"path":"builtin:tuner","cid":"","name":"Strobe Tuner","enabled":false,"state":"","sidechain":null,"folded":false}
    ]);
    std::fs::write(&file, legacy.to_string()).unwrap();
    let (session, existed) = persist::load_session_from(&file);
    assert!(existed && session.expanded);
    assert_eq!(session.theme, "Warm Dark");
    let plugins = &session.strips[0].plugins;
    assert_eq!(plugins[0].sidechain, Some(0));
    assert_eq!(plugins[1].sidechain, Some(3));
    assert!(plugins[1].folded);
    assert_eq!(plugins[2].sidechain, None);
    assert!(!plugins[2].folded);
    persist::save_session_to(&file, &session).unwrap();
    let text = read(&file);
    assert!(session.count_me && !session.setup_asked && session.park);
    assert_eq!((session.nag_at, session.strips[0].win), (0, 0));
    assert!(!text.contains(r#""win":"#));
    assert!(text.ends_with(
        r#""expanded":true,"theme":"Warm Dark","eq_analyzer":{"range":90.0,"res":2,"speed":2,"tilt":4.5},"park":true,"favs":[],"hidden_racks":[],"nag_at":0}"#
    ));
    assert!(text.contains(r#""state":"02","sidechain":3,"folded":true"#));
    assert!(text.contains(r#""name":"Strobe Tuner","enabled":false,"state":""}"#));
    assert_eq!(persist::load_session_from(&file), (session, true));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn session_053_round_trip() {
    use bubbleton::audio::programs::OWN_DEVICE;
    // Check the wire format independently of platform-specific plugin path migration.
    let json = r#"{"strips":[{"id":1,"kind":"Track","name":"1 Audio","color":1,"input":{"Stereo":0},"out":"Master","vol":0.0,"pan":0.0,"sends":[-70.0,-70.0],"active":true,"solo":false,"pre":false,"plugins":[{"path":"builtin:tuner","cid":"","name":"Strobe Tuner","enabled":true,"state":"0000dc43"}],"parent":0,"folded":false},
{"id":2,"kind":"Track","name":"Discord","color":8,"input":{"Stereo":0},"out":"Master","in_dev":"@own@","win":9182736451029384756,"vol":0.0,"pan":0.0,"sends":[-70.0,-70.0],"active":true,"solo":false,"pre":false,"plugins":[],"parent":0,"folded":false},
{"id":3,"kind":"Return","name":"Return","color":7,"input":"None","out":"Master","vol":0.0,"pan":0.0,"sends":[],"active":true,"solo":false,"pre":false,"plugins":[],"parent":0,"folded":false},
{"id":4,"kind":"Return","name":"Return","color":10,"input":"None","out":"Master","vol":0.0,"pan":0.0,"sends":[],"active":true,"solo":false,"pre":false,"plugins":[],"parent":0,"folded":false},
{"id":5,"kind":"Master","name":"Main","color":3,"input":"None","out":{"Ext":{"Stereo":0}},"vol":0.0,"pan":0.0,"sends":[],"active":true,"solo":false,"pre":false,"plugins":[],"parent":0,"folded":false}],
"audio":{"asio":true,"asio_driver":"Focusrite USB ASIO","wasapi_in":"","wasapi_out":"","sr":48000,"block":128},"plugin_dirs":["C:\\Program Files\\Common Files\\VST3","C:\\Program Files\\VSTPlugins","C:\\Program Files\\Steinberg\\VSTPlugins","C:\\Program Files\\Common Files\\VST2","C:\\Program Files\\Common Files\\CLAP"],
"plugins":[{"name":"Surge XT","path":"C:\\Program Files\\Common Files\\CLAP\\Surge XT.clap","cid":"org.surge-synth-team.surge-xt","vst3":false}],
"autostart_set":false,"midi_in":[],"maps":[{"msg":[176,7],"target":{"Vol":1},"min":0.0,"max":1.0}],
"preset":"","seen_version":"0.5.3","count_me":false,"setup_asked":true,"expanded":false,"theme":"Default",
"eq_analyzer":{"range":60.0,"res":1,"speed":3,"tilt":2.5},"park":false,"favs":["builtin:eq|"],"hidden_racks":["Old"],"nag_at":123456789}"#;
    let json = json.replace("@own@", OWN_DEVICE);
    let json = json.as_str();
    let s: Session = serde_json::from_str(json).unwrap();
    let encoded = serde_json::to_string(&s).unwrap();
    assert!(encoded.contains(&format!(
        r#""in_dev":"{OWN_DEVICE}","win":9182736451029384756,"vol":0.0"#
    )));
    assert!(encoded.ends_with(r#""nag_at":123456789}"#));
    let expected: serde_json::Value = serde_json::from_str(json).unwrap();
    let actual = serde_json::to_value(&s).unwrap();
    for (key, value) in expected.as_object().unwrap() {
        // The browser owns its two optional lists.
        if matches!(key.as_str(), "favs" | "hidden_racks") && actual.get(key).is_none() {
            continue;
        }
        assert_eq!(&actual[key], value, "{key}");
    }
    let (loaded, _, dir) = load_value("session-053", &expected);
    assert_eq!(loaded.strips, s.strips);
    assert_eq!(loaded.eq_analyzer, s.eq_analyzer);
    assert!(!loaded.count_me && loaded.setup_asked && !loaded.park);
    assert_eq!(loaded.nag_at, s.nag_at);
    let _ = std::fs::remove_dir_all(dir);
}

fn saved_racks() {
    let dir = paths::racks_dir();
    assert!(persist::list_racks().is_empty() && dir.is_dir());
    let mut rack = PluginDesc::rack();
    rack.folded = true;
    let chains = rack.chains.as_mut().unwrap();
    chains.push(ChainDesc::new("Chain 2"));
    let mut gate = PluginDesc::builtin(model::BUILTIN_GATE, "Adaptive Gate");
    gate.sidechain = Some(0);
    gate.folded = true;
    chains[0].plugins.push(gate.clone());
    gate.sidechain = Some(7);
    chains[1].plugins.push(gate);

    let path = persist::save_rack(r#"  a\b/c:d*e?f"g<h>i|j  "#, &rack).unwrap();
    assert_eq!(path, dir.join("abcdefghij.bubbletonrack"));
    assert_eq!(read(&path), serde_json::to_string_pretty(&rack).unwrap());
    assert!(!dir.join("abcdefghij.bubbletonrack.tmp").exists());
    assert!(persist::save_rack(" / ", &rack).is_err());
    let other = persist::save_rack("Z", &rack).unwrap();
    std::fs::write(dir.join("skip.BUBBLETONRACK"), "{}").unwrap();
    std::fs::create_dir(dir.join("folder.bubbletonrack")).unwrap();
    assert_eq!(
        persist::list_racks(),
        vec![("Z".into(), other), ("abcdefghij".into(), path.clone())]
    );

    rack.name = "abcdefghij".into();
    rack.chains.as_mut().unwrap()[1].plugins[0].sidechain = None;
    assert_eq!(persist::load_rack_desc(&path).unwrap(), rack);
}

fn imported_themes(d: &Path) {
    let dir = paths::themes_dir();
    assert!(persist::list_themes().is_empty() && dir.is_dir());
    let src = d.join("Studio.2.JSON");
    let contents = r#"{"panel":[1,2,3],"scanlines":46,"future":true}"#;
    std::fs::write(&src, contents).unwrap();
    let theme = Theme {
        panel: [1, 2, 3],
        scanlines: 46,
        ..Theme::CLASSIC_DARK
    };
    assert_eq!(persist::import_theme_file(&src).unwrap(), ("Studio.2".into(), theme));
    // Copied as it is, under its own file name.
    let dest = dir.join("Studio.2.JSON");
    assert_eq!(read(&dest), contents);
    assert_eq!(persist::load_theme_file(&dest), Some(theme));
    assert_eq!(persist::import_theme_file(&dest).unwrap().1, theme);
    assert_eq!(read(&dest), contents);
    persist::save_theme(&theme).unwrap();
    assert!(read(&paths::theme_file()).ends_with("  \"scanlines\": 46\n}"));
    assert_eq!(persist::load_theme(), Some(theme));

    let old = dir.join("Legacy.json");
    std::fs::write(&old, r#"{"panel":[1,2,3]}"#).unwrap();
    assert_eq!(persist::load_theme_file(&old), Some(Theme { scanlines: 0, ..theme }));
    std::fs::write(dir.join(".json"), "{}").unwrap();
    let upper = dir.join("skip.JSON");
    std::fs::write(&upper, "{}").unwrap();
    let live = dir.join("Live.ask");
    std::fs::write(&live, "").unwrap();
    std::fs::write(dir.join("other.txt"), "{}").unwrap();
    std::fs::create_dir(dir.join("folder.json")).unwrap();
    assert_eq!(
        persist::list_themes(),
        vec![
            ("Legacy".into(), old),
            ("Live".into(), live.clone()),
            ("Studio.2".into(), dest.clone()),
            ("skip".into(), upper)
        ]
    );
    std::fs::write(&src, r#"{"scanlines":256}"#).unwrap();
    assert_eq!(persist::import_theme_file(&src).unwrap_err(), "Not a valid theme file");
    assert_eq!(read(&dest), contents);
    std::fs::remove_file(&src).unwrap();
    assert_eq!(persist::import_theme_file(&src).unwrap_err(), "Not a valid theme file");
    assert_eq!(persist::import_theme_file(&live).unwrap_err(), persist::ASK_INVALID);
    assert_eq!(persist::read_theme_file(&live), Err(persist::ASK_INVALID));
    std::fs::write(&live, b"<SurfaceBackground Value=\"#20\xff\"/>").unwrap();
    assert_eq!(persist::read_theme_file(&live), Err(persist::ASK_INVALID));

    // A Live theme is converted, and the file is copied as it is.
    let night = src.with_file_name("Night.ask");
    let ask = "<Ableton><Theme>\n<SurfaceBackground Value=\"#303030\" />\n\
               <ControlForeground Value=\"#c0c0c0\" />\n</Theme></Ableton>\n";
    std::fs::write(&night, ask).unwrap();
    let (name, converted) = persist::import_theme_file(&night).unwrap();
    assert_eq!(name, "Night");
    assert_eq!(converted.strip_bg, [48, 48, 48]);
    assert_eq!(converted.text, [192, 192, 192]);
    assert_eq!(converted.scanlines, 0);
    assert_eq!(read(&dir.join("Night.ask")), ask);
    assert_eq!(persist::read_theme_file(&dir.join("Night.ask")), Ok(converted));

    // A different theme with a name already taken goes to the first free name; the user's
    // own file stays. Dropping either file again reuses its copy.
    std::fs::write(dir.join("Night 2.ask"), "<Ableton></Ableton>").unwrap();
    let download = d.join("Downloads");
    std::fs::create_dir_all(&download).unwrap();
    let other = download.join("Night.ask");
    let other_ask = ask.replace("#303030", "#203040");
    std::fs::write(&other, &other_ask).unwrap();
    let (name, theme) = persist::import_theme_file(&other).unwrap();
    assert_eq!((name.as_str(), theme.strip_bg), ("Night 3", [32, 48, 64]));
    assert_eq!(read(&dir.join("Night.ask")), ask);
    assert_eq!(read(&dir.join("Night 2.ask")), "<Ableton></Ableton>");
    assert_eq!(read(&dir.join("Night 3.ask")), other_ask);
    assert_eq!(persist::import_theme_file(&other).unwrap().0, "Night 3");
    assert_eq!(persist::import_theme_file(&night).unwrap(), ("Night".into(), converted));
    assert!(!dir.join("Night 4.ask").exists());
    let none = d.join("Plain");
    std::fs::write(&none, r#"{"panel":[9,9,9]}"#).unwrap();
    std::fs::write(dir.join("Plain"), "{}").unwrap();
    assert_eq!(persist::import_theme_file(&none).unwrap().0, "Plain 2");
    assert_eq!(read(&dir.join("Plain 2")), r#"{"panel":[9,9,9]}"#);
}

/// Everything that depends on environment variables, in one function under a lock.
#[test]
fn paths_and_env_based_io() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let d = tmp_dir("env");
    let (home, cfg, cache) = (d.join("home"), d.join("cfg"), d.join("cache"));
    // SAFETY: only this test function in this binary touches the environment, under `ENV`.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_CONFIG_HOME", &cfg);
        std::env::set_var("XDG_CACHE_HOME", &cache);
    }
    assert_eq!(paths::config_dir(), cfg.join("Bubbleton"));
    assert_eq!(paths::session_file(), cfg.join("Bubbleton/session.json"));
    assert_eq!(paths::theme_file(), cfg.join("Bubbleton/theme.json"));
    assert_eq!(paths::scan_cache_file(), cache.join("Bubbleton/scan_cache.json"));
    #[cfg(target_os = "linux")]
    assert_eq!(paths::autostart_file(), cfg.join("autostart/bubbleton.desktop"));
    // No user-dirs.dirs in the temp config home: falls back to $HOME/Documents.
    assert_eq!(paths::documents_dir(), home.join("Documents"));
    assert_eq!(paths::presets_dir(), home.join("Documents/Bubbleton/Presets"));
    assert_eq!(paths::racks_dir(), home.join("Documents/Bubbleton/Racks"));
    assert_eq!(paths::themes_dir(), home.join("Documents/Bubbleton/Themes"));
    assert_eq!(paths::ir_dir(), home.join("Documents/Bubbleton/Impulse Responses"));

    #[cfg(target_os = "linux")]
    {
        // A configured XDG documents dir wins.
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(cfg.join("user-dirs.dirs"), "XDG_DOCUMENTS_DIR=\"$HOME/Docs\"\n").unwrap();
        assert_eq!(paths::documents_dir(), home.join("Docs"));
        std::fs::remove_file(cfg.join("user-dirs.dirs")).unwrap();
    }

    // Session through the real paths.
    let (s, existed, _) = persist::open_session(&paths::session_file());
    assert!(!existed);
    assert!(model::valid_layout(&s.strips));
    let mut s2 = s.clone();
    s2.preset = "Live".into();
    s2.seen_version = model::VERSION.into();
    persist::save_session(&s2).unwrap();
    assert!(!cfg.join("Bubbleton/session.tmp").exists());
    assert_eq!(persist::open_session(&paths::session_file()), (s2, true, None));

    // Theme save and load.
    assert_eq!(persist::load_theme(), None);
    persist::save_theme(&Theme::default()).unwrap();
    assert_eq!(persist::load_theme(), Some(Theme::default()));

    // Scan cache and presets through the real paths.
    assert!(persist::load_scan_cache().is_empty());
    let mut c = ScanCache::new();
    c.insert("/p/x.so".into(), (5, 6, vec![]));
    persist::save_scan_cache(&c);
    assert_eq!(persist::load_scan_cache(), c);
    assert!(persist::list_presets().is_empty());
    let p = Preset {
        strips: Session::default().strips,
        maps: vec![],
    };
    persist::save_preset("One", &p).unwrap();
    assert_eq!(persist::list_presets(), vec!["One"]);

    saved_racks();
    imported_themes(&d);

    // Relative XDG values are ignored.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", "relative");
        std::env::remove_var("XDG_CACHE_HOME");
    }
    #[cfg(target_os = "linux")]
    {
        assert_eq!(paths::config_dir(), home.join(".config/Bubbleton"));
        assert_eq!(paths::scan_cache_file(), home.join(".cache/Bubbleton/scan_cache.json"));
    }
    #[cfg(target_os = "macos")]
    {
        assert_eq!(paths::config_dir(), home.join("Library/Application Support/Bubbleton"));
        assert_eq!(
            paths::scan_cache_file(),
            home.join("Library/Caches/Bubbleton/scan_cache.json")
        );
        let dirs = model::default_plugin_dirs();
        for kind in ["VST", "VST3"] {
            let path = format!("Library/Audio/Plug-Ins/{kind}");
            assert!(dirs.contains(&home.join(&path).display().to_string()));
            assert!(dirs.contains(&format!("/{path}")));
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A session imported from Windows: Windows plugin paths, device names, and future fields.
/// Nothing panics; strip plugins stay in place, unknown fields are dropped on rewrite.
#[test]
fn windows_session_on_unix() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let mut v = sample_session_value();
    v["plugin_dirs"] = serde_json::json!([r"C:\Program Files\Common Files\VST3"]);
    v["audio"] = serde_json::json!({"asio":true,"asio_driver":"ASIO Link Pro","wasapi_in":"Microphone (Realtek(R) Audio)",
        "wasapi_out":"Speakers (Realtek(R) Audio)","sr":44100,"block":256,"future":1});
    v["plugins"] = serde_json::json!([
        {"name":"Win EQ","path":"C:\\Program Files\\Common Files\\VST3\\EQ.vst3","cid":"ABC","vst3":true},
        {"name":"Lin EQ","path":"/usr/lib/vst3/EQ.vst3","cid":"DEF","vst3":true}]);
    v["midi_in"] = serde_json::json!(["Virtual MIDI Port"]);
    v["new_top_level"] = serde_json::json!({"x": [1, 2]});
    let win_plugin = serde_json::json!({"path":"C:\\Program Files\\Common Files\\VST3\\EQ.vst3",
        "cid":"72C4DB717A4D459AB97E51745D84B39D","name":"EQ","enabled":true,"state":"0a0b0c","later":true});
    v["strips"][0]["plugins"] = serde_json::json!([win_plugin]);
    v["strips"][0]["in_dev"] = serde_json::json!("Line In (USB)");
    v["strips"][0]["out_dev"] = serde_json::json!("Headphones");
    v["strips"][0]["new_strip_field"] = serde_json::json!(3);
    let (s, existed, d) = load_value("windows", &v);
    assert!(existed);
    assert_eq!(s.strips.len(), v["strips"].as_array().unwrap().len());
    assert!(s.audio.asio);
    assert_eq!(s.audio.asio_driver, "ASIO Link Pro");
    assert_eq!(s.audio.wasapi_out, "Speakers (Realtek(R) Audio)");
    assert_eq!(s.audio.wasapi_in, "Microphone (Realtek(R) Audio)");
    assert_eq!(s.audio.sr, 44100);
    assert_eq!(s.midi_in, vec!["Virtual MIDI Port"]);
    assert_eq!(s.plugin_dirs, model::default_plugin_dirs());
    assert_eq!(
        s.plugins.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        vec!["Lin EQ"]
    );
    let p = &s.strips[0].plugins[0];
    assert_eq!(p.path, r"C:\Program Files\Common Files\VST3\EQ.vst3");
    assert_eq!(
        (p.state.as_str(), p.cid.as_str()),
        ("0a0b0c", "72C4DB717A4D459AB97E51745D84B39D")
    );
    assert_eq!(s.strips[0].in_dev, "Line In (USB)");
    assert_eq!(s.strips[0].out_dev, "Headphones");
    let f = d.join("again.json");
    persist::save_session_to(&f, &s).unwrap();
    let text = read(&f);
    assert!(!text.contains("new_top_level") && !text.contains("new_strip_field") && !text.contains("later"));
    assert!(text.contains(r#""path":"C:\\Program Files\\Common Files\\VST3\\EQ.vst3""#));
    assert_eq!(persist::load_session_from(&f).0, s);
    let _ = std::fs::remove_dir_all(&d);
}

/// Files that are not JSON: defaults are returned, and a copy is kept as `session.json.bad`.
#[test]
fn damaged_sessions_give_defaults_and_keep_a_copy() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let mut def = Session::default();
    model::repair(&mut def.strips);
    for (tag, bytes) in [("garbage", &b"\x00\xffnot json"[..]), ("empty", &b""[..])] {
        let d = tmp_dir(tag);
        let f = d.join("session.json");
        std::fs::write(&f, bytes).unwrap();
        let notice = match bytes {
            b"" => "The session could not be read, so a new one was started.".to_string(),
            _ => format!(
                "The session could not be read, so a new one was started. The original is kept as {}",
                d.join("session.json.bad").display()
            ),
        };
        assert_eq!(persist::open_session(&f), (def.clone(), true, Some(notice)), "{tag}");
        assert!(!d.join("session.json.1").exists(), "{tag}");
        assert_eq!(d.join("session.json.bad").is_file(), !bytes.is_empty(), "{tag}");
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Readable files with odd contents: everything is loaded, then normalised and clamped.
#[test]
fn odd_but_readable_sessions() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let base = sample_session_value();
    let n_ret = base["strips"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["kind"] == "Return")
        .count();

    let mut v = base.clone();
    v["strips"][0]["sends"] = serde_json::json!([0.0]);
    v["strips"][2]["sends"] = serde_json::json!([0.0, 0.0, 0.0, 0.0, 0.0, -6.0, -6.0]);
    let (s, _, d) = load_value("sends", &v);
    assert_eq!(s.strips[0].sends.len(), n_ret);
    assert_eq!(s.strips[0].sends[1..], vec![-70.0; n_ret - 1][..]);
    assert_eq!(s.strips[2].sends, vec![0.0; n_ret]);
    assert!(!d.join("session.json.bad").exists());
    let _ = std::fs::remove_dir_all(&d);

    let mut v = base.clone();
    v["strips"][3]["id"] = v["strips"][0]["id"].clone();
    let (s, _, d) = load_value("dup", &v);
    assert_eq!(
        s.strips.iter().map(|x| x.id).collect::<Vec<_>>(),
        (1..=s.strips.len() as u32).collect::<Vec<_>>()
    );
    assert!(s.strips.iter().all(|x| x.parent == 0));
    let _ = std::fs::remove_dir_all(&d);

    let mut v = base.clone();
    v["strips"][0]["vol"] = serde_json::json!(1.0e30);
    v["strips"][0]["pan"] = serde_json::json!(-7.5);
    v["strips"][0]["color"] = serde_json::json!(1u64 << 40);
    v["strips"][0]["input"] = serde_json::json!({"Mono": 65535});
    v["strips"][0]["out"] = serde_json::json!({"Ext": {"Stereo": 400}});
    v["strips"][3]["midi"] = serde_json::json!(99);
    v["strips"][0]["sends"][0] = serde_json::json!(40.0);
    let (s, _, d) = load_value("ranges", &v);
    assert_eq!(
        (s.strips[0].vol, s.strips[0].pan, s.strips[0].sends[0]),
        (6.0, -1.0, 0.0)
    );
    assert_eq!(s.strips[0].color, 1 << 40);
    assert_eq!(s.strips[0].input, model::Input::Mono(65535));
    assert_eq!(s.strips[3].midi, Some(0));
    let _ = std::fs::remove_dir_all(&d);

    for (tag, strips) in [
        ("no-strips", serde_json::json!([])),
        ("master-first", {
            let mut a = base["strips"].as_array().unwrap().clone();
            a.rotate_right(1);
            serde_json::Value::Array(a)
        }),
    ] {
        let mut v = base.clone();
        v["strips"] = strips;
        let (s, _, d) = load_value(tag, &v);
        assert_eq!(s.strips.len(), 5, "{tag}");
        assert!(model::valid_layout(&s.strips), "{tag}");
        assert!(!base["maps"].as_array().unwrap().is_empty());
        assert!(s.maps.is_empty(), "{tag}: the maps would drive the default strips");
        assert_eq!(
            std::fs::read(d.join("session.json.bad")).unwrap(),
            serde_json::to_vec(&v).unwrap(),
            "{tag}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    let (s, existed, d) = load_value("partial", &serde_json::json!({"midi_in": ["X"], "maps": []}));
    assert!(existed);
    assert_eq!(s.midi_in, vec!["X"]);
    assert_eq!(s.audio, model::AudioCfg::default());
    assert_eq!(s.plugin_dirs, model::default_plugin_dirs());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn odd_presets() {
    let d = tmp_dir("odd-presets");
    let base = serde_json::to_value(Preset {
        strips: Session::default().strips,
        maps: vec![],
    })
    .unwrap();
    let write = |name: &str, v: &serde_json::Value| {
        let f = d.join(format!("{name}.json"));
        std::fs::write(&f, serde_json::to_vec(v).unwrap()).unwrap();
        f
    };
    let mut v = base.clone();
    v["extra"] = serde_json::json!(1);
    v["strips"][0]["plugins"] =
        serde_json::json!([{"path":"C:\\VST\\x.dll","cid":"","name":"X","enabled":false,"state":"00"}]);
    let p = persist::load_preset(&write("win", &v)).unwrap();
    assert_eq!(p.strips[0].plugins[0].path, r"C:\VST\x.dll");

    let mut v = base.clone();
    for (i, s) in v["strips"].as_array_mut().unwrap().iter_mut().enumerate() {
        s["id"] = serde_json::json!(i + 1);
    }
    v["strips"][0]["name"] = serde_json::json!("Voice");
    v["strips"][0]["solo"] = serde_json::json!(1);
    v["maps"] = serde_json::json!([
        {"msg": [176, 7], "target": {"Macro": 1}}, {"msg": [176, 8], "target": {"Vol": 1}}]);
    let f = write("type", &v);
    let (p, notice) = persist::open_preset(&f).unwrap();
    assert_eq!((p.strips[0].name.as_str(), p.strips[0].solo), ("Voice", false));
    assert_eq!(p.maps.iter().map(|m| m.target).collect::<Vec<_>>(), [Target::Vol(1)]);
    let bad = d.join("type.json.bad");
    assert_eq!(
        notice.unwrap(),
        format!(
            "Part of the preset could not be read. The original is kept as {}",
            bad.display()
        )
    );
    assert_eq!(std::fs::read(&bad).unwrap(), std::fs::read(&f).unwrap());
    persist::save_preset_in(&d, "type", &p).unwrap();
    assert_eq!(persist::open_preset(&f).unwrap(), (p, None));

    let mut v = base.clone();
    v.as_object_mut().unwrap().remove("maps");
    assert!(persist::load_preset(&write("nomaps", &v)).unwrap().maps.is_empty());

    let mut v = base.clone();
    v["strips"][0]["sends"] = serde_json::json!([]);
    v["strips"][0]["id"] = serde_json::json!(0);
    let p = persist::load_preset(&write("pad", &v)).unwrap();
    let n_ret = p.strips.iter().filter(|s| s.kind == model::Kind::Return).count();
    assert_eq!(p.strips[0].sends, vec![-70.0; n_ret]);
    assert_eq!(p.strips[0].id, 1);
    let _ = std::fs::remove_dir_all(&d);
}

/// Session, preset, theme and scan cache are written through a temp file and a rename: a write
/// that fails leaves the old file as it was and no temp file behind.
#[test]
fn failed_writes_keep_the_old_file() {
    let d = tmp_dir("atomic");
    let p = Preset {
        strips: Session::default().strips,
        maps: vec![],
    };
    persist::save_preset_in(&d, "Keep", &p).unwrap();
    let before = std::fs::read(d.join("Keep.json")).unwrap();
    std::fs::create_dir_all(d.join("Keep.json.tmp")).unwrap();
    let mut other = p.clone();
    other.strips[0].name = "Other".into();
    assert!(persist::save_preset_in(&d, "Keep", &other).is_err());
    assert_eq!(std::fs::read(d.join("Keep.json")).unwrap(), before);
    std::fs::remove_dir(d.join("Keep.json.tmp")).unwrap();
    persist::save_preset_in(&d, "Keep", &other).unwrap();
    assert_eq!(
        persist::load_preset(&d.join("Keep.json")).unwrap().strips[0].name,
        "Other"
    );
    assert!(!d.join("Keep.json.tmp").exists());
    assert_eq!(persist::list_presets_in(&d), vec!["Keep"]);

    let f = d.join("session.json");
    let s = Session::default();
    persist::save_session_to(&f, &s).unwrap();
    let before = std::fs::read(&f).unwrap();
    std::fs::create_dir_all(d.join("session.tmp")).unwrap();
    assert!(
        persist::save_session_to(
            &f,
            &Session {
                preset: "X".into(),
                ..s.clone()
            }
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&f).unwrap(), before);

    let t = d.join("theme.json");
    persist::save_theme_to(&t, &Theme::default()).unwrap();
    let before = std::fs::read(&t).unwrap();
    std::fs::create_dir_all(d.join("theme.json.tmp")).unwrap();
    assert!(
        persist::save_theme_to(
            &t,
            &Theme {
                win_bg: [1, 2, 3],
                ..Theme::default()
            }
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&t).unwrap(), before);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn out_of_range_floats_survive_a_save_and_reload() {
    let mut s = Session::default();
    model::repair(&mut s.strips);
    let mut v = serde_json::to_value(&s).unwrap();
    v["strips"][0]["vol"] = serde_json::json!(-1e39);
    v["strips"][0]["sends"][0] = serde_json::json!(-1e39);
    v["preset"] = serde_json::json!("Keep");
    let (loaded, _, d) = load_value("inf-floats", &v);
    assert_eq!(loaded.preset, "Keep");
    let f = d.join("session.json");
    persist::save_session_to(&f, &loaded).unwrap();
    let (again, _) = persist::load_session_from(&f);
    let bad = d.join("session.json.bad").exists();
    let _ = std::fs::remove_dir_all(&d);
    assert!(!bad, "the saved session could not be read back");
    assert_eq!(again.preset, "Keep");
}

#[test]
fn map_ranges_from_files_are_clamped() {
    let mut s = Session::default();
    model::repair(&mut s.strips);
    s.maps = vec![
        Map {
            msg: [0xB0, 7],
            target: Target::Vol(1),
            min: 0.0,
            max: 1.0,
        },
        Map {
            msg: [0xB0, 10],
            target: Target::Pan(1),
            min: 0.0,
            max: 1.0,
        },
    ];
    let mut v = serde_json::to_value(&s).unwrap();
    v["maps"][0]["max"] = serde_json::json!(100.0);
    v["maps"][1]["min"] = serde_json::json!(-1e39);
    v["maps"][1]["max"] = serde_json::json!(1e39);
    let (s, _, d) = load_value("map-ranges", &v);
    let _ = std::fs::remove_dir_all(&d);
    assert_eq!(s.maps.len(), 2);
    let mut strip = s.strips[0].clone();
    bubbleton::midi::apply_to_strip(&mut strip, &s.maps[0], 0xB0, 127);
    assert!(strip.vol <= model::VOL_MAX, "vol {} dB", strip.vol);
    bubbleton::midi::apply_to_strip(&mut strip, &s.maps[1], 0xB0, 64);
    assert!((-1.0..=1.0).contains(&strip.pan), "pan {}", strip.pan);

    // Presets carry maps too.
    let p = serde_json::json!({"strips": v["strips"].clone(), "maps": v["maps"].clone()});
    let d = tmp_dir("preset-map-ranges");
    let f = d.join("p.json");
    std::fs::write(&f, serde_json::to_vec(&p).unwrap()).unwrap();
    let p = persist::load_preset(&f).unwrap();
    let _ = std::fs::remove_dir_all(&d);
    assert_eq!(p.maps, s.maps);
    assert_eq!(
        (p.maps[0].min, p.maps[0].max, p.maps[1].min, p.maps[1].max),
        (0.0, 1.0, 0.0, 1.0)
    );
}

#[test]
fn maps_are_dropped_with_replaced_strips() {
    let mut master = Strip::new(Kind::Master, "Main", 3, 0);
    master.id = 1;
    let mut track = Strip::new(Kind::Track, "Vocals", 1, 0);
    track.id = 2;
    let s = Session {
        strips: vec![master, track],
        maps: vec![Map {
            msg: [0xB0, 7],
            target: Target::Vol(1),
            min: 0.0,
            max: 1.0,
        }],
        ..Session::default()
    };
    let (l, _, d) = load_value("replaced-strips", &serde_json::to_value(&s).unwrap());
    let _ = std::fs::remove_dir_all(&d);
    assert_eq!(l.strips[0].name, "1 Audio");
    assert!(l.maps.is_empty(), "{:?}", l.maps);
}

#[test]
fn clap_folders_are_added_once_to_older_sessions() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(target_os = "linux")]
    let system = "/usr/lib/clap";
    #[cfg(target_os = "macos")]
    let system = "/Library/Audio/Plug-Ins/CLAP";
    assert!(model::default_plugin_dirs().iter().any(|d| d == system));
    let legacy = serde_json::json!({"seen_version":"0.4.5","plugin_dirs":["/user",system]});
    let (mut session, _, dir) = load_value("clap", &legacy);
    assert_eq!(session.plugin_dirs[0], "/user");
    assert_eq!(session.plugin_dirs.iter().filter(|p| *p == system).count(), 1);
    #[cfg(target_os = "linux")]
    assert!(session.plugin_dirs.iter().any(|d| d == "/usr/local/lib/clap"));
    let file = dir.join("session.json");
    session.plugin_dirs.clear();
    session.seen_version = model::VERSION.into();
    persist::save_session_to(&file, &session).unwrap();
    assert!(persist::load_session_from(&file).0.plugin_dirs.is_empty());
    std::fs::write(&file, r#"{"seen_version":"0.4.6","plugin_dirs":[]}"#).unwrap();
    assert!(persist::load_session_from(&file).0.plugin_dirs.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn eq_analyzer_defaults_sequences_and_session_round_trip() {
    let mut session: bubbleton::model::Session = serde_json::from_str(r#"{"eq_analyzer":{"tilt":3}}"#).unwrap();
    assert_eq!(
        serde_json::to_string(&session.eq_analyzer).unwrap(),
        r#"{"range":90.0,"res":2,"speed":2,"tilt":3.0}"#
    );
    session.eq_analyzer = serde_json::from_str("[60,1,3,6]").unwrap();
    let saved = serde_json::to_vec(&session).unwrap();
    let loaded: bubbleton::model::Session = serde_json::from_slice(&saved).unwrap();
    assert_eq!(loaded.eq_analyzer, session.eq_analyzer);
}

#[test]
fn a_bad_part_does_not_cost_the_session() {
    let mut v = sample_session_value();
    let map = |target| serde_json::json!({"msg": [176, 9], "target": target});
    v["maps"] = serde_json::json!([map(serde_json::json!({"Vol": 10})), map(serde_json::json!({"Macro": [1, 2]})), 5,
        {"msg": [176, 300], "target": {"Pan": 1}}, map(serde_json::json!({"Pan": 11}))]);
    v["audio"] = serde_json::json!({"asio": "no", "wasapi_out": "Interface", "sr": -1, "block": 256});
    v["eq_analyzer"]["res"] = serde_json::json!("Fine");
    v["plugins"] = serde_json::json!([{"name": "Half"}, {"name": "A", "path": "/a.clap", "cid": "a", "vst3": false}]);
    v["favs"] = serde_json::json!(["a|", null]);
    v["preset"] = serde_json::json!(4);
    v["theme"] = serde_json::json!("Night");
    let strips = &mut v["strips"];
    strips[0]["vol"] = serde_json::Value::Null;
    strips[0]["name"] = serde_json::json!("Voice");
    strips[0]["input"] = serde_json::json!({"Surround": 2});
    strips[0]["out"] = serde_json::json!("Matrix");
    strips[0]["sends"] = serde_json::json!([-6.0, null]);
    strips[0]["plugins"] = serde_json::json!([
        {"path": "builtin:eq", "cid": "", "name": "EQ", "enabled": 1, "state": null, "sidechain": "x"},
        "gone",
        {"path": "", "cid": "", "name": "Rack", "enabled": false, "state": "", "chains": [
            {"name": "C", "vol": "loud", "pan": 0.5, "active": true, "plugins": [
                {"path": "/b.clap", "cid": "b", "name": "B", "enabled": true, "state": "01", "folded": 3}]}, 0]}
    ]);
    strips[1]["pan"] = serde_json::json!([]);
    strips[2]["id"] = serde_json::json!(-2);
    strips[3]["midi"] = serde_json::json!(256);
    // A kind follows from the place: before the returns, after one, last.
    for i in [2, 5, 6] {
        strips[i]["kind"] = serde_json::json!("Hub");
    }
    strips[6]["name"] = serde_json::Value::Null;

    let d = tmp_dir("salvage");
    let f = d.join("session.json");
    let bytes = serde_json::to_vec(&v).unwrap();
    std::fs::write(&f, &bytes).unwrap();
    let (s, existed, notice) = persist::open_session(&f);
    assert!(existed);
    let bad = d.join("session.json.bad");
    assert_eq!(
        notice.unwrap(),
        format!(
            "Part of the session could not be read. The original is kept as {}",
            bad.display()
        )
    );
    assert_eq!(std::fs::read(&bad).unwrap(), bytes);
    assert!(!d.join("session.json.1").exists(), "not a good copy");

    assert_eq!(
        s.maps.iter().map(|m| m.target).collect::<Vec<_>>(),
        [Target::Vol(10), Target::Pan(11)]
    );
    let audio = model::AudioCfg {
        wasapi_out: "Interface".into(),
        block: 256,
        ..Default::default()
    };
    assert_eq!(s.audio, audio);
    assert_eq!(s.eq_analyzer, model::EqAnalyzer::default());
    assert_eq!((s.plugins.len(), s.plugins[0].name.as_str()), (1, "A"));
    assert_eq!(
        (s.favs.join(","), s.preset.as_str(), s.theme.as_str()),
        ("a|".to_string(), "", "Night")
    );

    // What cannot be read is silent, never louder.
    let voice = &s.strips[0];
    assert_eq!((voice.name.as_str(), voice.id), ("Voice", 1));
    assert_eq!(
        (voice.vol, voice.input, voice.out),
        (-70.0, model::Input::None, model::Out::SendsOnly)
    );
    assert_eq!(voice.sends, [-6.0, -70.0]);
    let [eq, gone, rack] = voice.plugins.as_slice() else {
        panic!()
    };
    assert_eq!((eq.path.as_str(), eq.enabled, eq.sidechain), ("builtin:eq", true, None));
    assert_eq!((gone.name.as_str(), gone.path.as_str()), ("Unreadable device", ""));
    assert!(!rack.enabled);
    let chains = rack.chains.as_ref().unwrap();
    assert_eq!((chains.len(), chains[0].vol, chains[0].pan), (2, -70.0, 0.5));
    let inner = &chains[0].plugins[0];
    assert_eq!((inner.state.as_str(), inner.folded), ("01", false));

    assert_eq!((s.strips[1].id, s.strips[1].pan), (10, 0.0));
    assert!(s.strips.iter().filter(|x| x.id == s.strips[2].id).count() == 1);
    assert_eq!((s.strips[3].id, s.strips[3].midi), (11, Some(0)));
    let kinds: Vec<_> = s.strips.iter().map(|x| x.kind).collect();
    use Kind::*;
    assert_eq!(kinds, [Track, Group, Track, Track, Return, Return, Master][..]);

    // The next save is sound again.
    persist::save_session_to(&f, &s).unwrap();
    assert_eq!(persist::open_session(&f), (s, true, None));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_missing_audio_field_takes_its_default() {
    let mut v = sample_session_value();
    v["audio"] = serde_json::json!({"wasapi_in": "Mic", "sr": 44100});
    v["preset"] = serde_json::json!("Keep");
    let (s, _, d) = load_value("audio-field", &v);
    let audio = model::AudioCfg {
        wasapi_in: "Mic".into(),
        sr: 44100,
        ..Default::default()
    };
    assert_eq!((s.audio, s.preset.as_str(), s.strips.len()), (audio, "Keep", 7));
    // Nothing in the file was lost.
    assert!(!d.join("session.json.bad").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn good_copies_are_kept_one_a_day_up_to_five() {
    let d = tmp_dir("copies");
    let f = d.join("session.json");
    let copy = |n: usize| d.join(format!("session.json.{n}"));
    let mut s = Session::default();
    model::repair(&mut s.strips);
    let mut open = |name: &str| {
        s.preset = name.into();
        persist::save_session_to(&f, &s).unwrap();
        let bytes = read(&f);
        assert_eq!(persist::open_session(&f), (s.clone(), true, None));
        // Reading and saving a sound file changes nothing in it.
        persist::save_session_to(&f, &s).unwrap();
        assert_eq!(read(&f), bytes);
    };
    let age = |n: usize| {
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(86400);
        let file = std::fs::File::options().write(true).open(copy(n)).unwrap();
        file.set_modified(old).unwrap();
    };
    assert!(!persist::open_session(&f).1);
    assert!(!copy(1).exists());
    for day in 0..8 {
        open(&format!("day {day}"));
        let first = read(&copy(1));
        assert!(first.contains(&format!("day {day}")));
        // Later on the same day.
        open("again");
        assert_eq!(read(&copy(1)), first);
        age(1);
    }
    for n in 1..=5 {
        assert!(read(&copy(n)).contains(&format!("day {}", 8 - n)), "{n}");
    }
    // The next day without a change.
    open("day 7");
    assert!(read(&copy(2)).contains("day 6"));
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 6);

    // A copy that cannot be written stops neither the opening nor the older copies.
    std::fs::create_dir(d.join("session.json.0")).unwrap();
    std::fs::create_dir(d.join("session.json.0").join("inner")).unwrap();
    open("day 8");
    assert!(read(&copy(1)).contains("day 7"));
    let _ = std::fs::remove_dir_all(&d);
}
