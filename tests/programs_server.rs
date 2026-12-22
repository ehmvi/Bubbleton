#![cfg(target_os = "linux")]
//! Run serially on tools/private-pipewire.sh with PW_SESSION=1, a private
//! HOME, and PW_DIR set to the directory passed to the script.
use bubbleton::audio::programs::{Dir, OWN_DEVICE, node_name};
use bubbleton::dsp::wav;
use bubbleton::model::{Input, Out, Session};
use bubbleton::ui::App;
use std::env::var;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::thread::sleep;
use std::time::{Duration, Instant};

fn guard() -> PathBuf {
    let dir = PathBuf::from(var("PW_DIR").expect("private server directory"));
    let rt = dir.join("rt");
    assert!(dir.starts_with("/tmp") && dir.join("session").is_file() && dir.join("pw.pid").is_file());
    assert_eq!(dir.canonicalize().unwrap(), dir);
    assert_eq!(rt.canonicalize().unwrap(), rt);
    assert_eq!(PathBuf::from(var("PIPEWIRE_REMOTE").unwrap()), rt.join("pipewire-0"));
    assert_eq!(PathBuf::from(var("XDG_RUNTIME_DIR").unwrap()), rt);
    assert_eq!(
        var("PULSE_SERVER").unwrap(),
        format!("unix:{}/pulse/native", rt.display())
    );
    assert!(var("PIPEWIRE_RUNTIME_DIR").is_err());
    let home = PathBuf::from(var("HOME").unwrap());
    assert!(home.starts_with("/tmp") && home.canonicalize().unwrap() == home);
    for path in [
        bubbleton::paths::config_dir(),
        bubbleton::paths::scan_cache_file(),
        bubbleton::paths::ir_dir(),
        bubbleton::paths::presets_dir(),
    ] {
        assert!(
            path.starts_with(&home),
            "{} is outside the private home",
            path.display()
        );
    }
    dir
}

fn output(cmd: &str, args: &[&str]) -> String {
    guard();
    let tool = if cmd == "pactl" {
        var("PACTL").unwrap_or_else(|_| cmd.into())
    } else {
        cmd.into()
    };
    let out = Command::new(tool).env("LC_ALL", "C").args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{cmd} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn wait_for(seconds: u64, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(seconds),
            "timed out after {seconds}s"
        );
        sleep(Duration::from_millis(12));
    }
}

fn until(a: &mut App, ok: impl Fn(&App) -> bool) {
    wait_for(2, || {
        a.tick();
        ok(a)
    });
}

fn start() -> App {
    guard();
    let mut a = App::blank(Session::default());
    a.sess.audio.sr = 48000;
    a.sess.audio.block = 256;
    a.sess.audio.wasapi_out = "Test Sink".into();
    a.restart_audio();
    assert!(a.audio.is_some(), "{}", a.status);
    a
}

fn devices() -> App {
    let mut a = start();
    let track = &mut a.chans[0].s;
    track.name = "Drums".into();
    track.in_dev = OWN_DEVICE.into();
    track.win = 1;
    let ret = &mut a.chans[2].s;
    ret.name = "Drums".into();
    ret.out = Out::Ext(Input::Stereo(0));
    ret.out_dev = OWN_DEVICE.into();
    ret.win = 2;
    a.touch_structure();
    until(&mut a, |a| {
        let b = a.audio.as_ref().unwrap();
        b.ports(&node_name(1, Dir::Play), true).n == 2 && b.ports(&node_name(2, Dir::Rec), false).n == 2
    });
    a
}

fn pulse(what: &str) -> String {
    output("pactl", &["list", what])
}

#[test]
#[ignore]
fn device_lifecycle() {
    let mut a = devices();
    assert!(pulse("sinks").contains("Description: Drums\n"));
    assert!(pulse("sources").contains("Description: Drums 2\n"));
    for input in [true, false] {
        assert!(!a.strip_sources(input).iter().any(|d| d.name.starts_with("Drums")));
    }
    let (jack, _) = jack::Client::new("Names", jack::ClientOptions::NO_START_SERVER).unwrap();
    let names = a.programs().ports[&(1, Dir::Play)]
        .iter()
        .map(|&serial| jack.port_by_id(serial).unwrap().name().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["Drums:monitor_FL", "Drums:monitor_FR"]);
    drop(jack);
    let snapshot = output("pw-dump", &[]);
    let graph: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
    for (win, dir, class) in [(1, Dir::Play, "Audio/Sink"), (2, Dir::Rec, "Audio/Source/Virtual")] {
        let p = graph
            .as_array()
            .unwrap()
            .iter()
            .map(|n| &n["info"]["props"])
            .find(|p| p["node.name"] == node_name(win, dir))
            .unwrap();
        assert_eq!(p["media.class"], class);
        assert_eq!(p["node.nick"], p["node.description"]);
        assert_eq!(p["priority.session"], -100000);
        assert_eq!(p["monitor.channel-volumes"], true);
        assert_eq!(p["device.icon-name"], "audio-card");
    }
    a.chans[0].s.in_dev.clear();
    a.chans[2].s.out_dev.clear();
    a.touch_structure();
    until(&mut a, |a| a.programs().ports.is_empty());
    wait_for(1, || !pulse("sources").contains("bubbleton."));
}

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore]
fn sigkill_leaves_nothing() {
    guard();
    if var("DEVICE_CHILD").is_ok() {
        let _a = devices();
        sleep(Duration::from_secs(10));
        return;
    }
    let mut child = Running(
        Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "sigkill_leaves_nothing"])
            .env("DEVICE_CHILD", "1")
            .spawn()
            .unwrap(),
    );
    wait_for(3, || {
        pulse("sources").contains(&node_name(2, Dir::Rec)) && pulse("sinks").contains(&node_name(1, Dir::Play))
    });
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    wait_for(1, || {
        !output("pw-cli", &["ls", "Node"]).contains("bubbleton.") && !pulse("sources").contains("bubbleton.")
    });
}

#[test]
#[ignore]
fn no_session_manager() {
    let mut a = devices();
    let dir = guard();
    let wp = |action: &str| output("tools/private-pipewire.sh", &[action, dir.to_str().unwrap()]);
    wp("wp-stop");
    wait_for(1, || {
        a.tick();
        !a.programs().available
    });
    assert!(a.audio.is_some());
    drop(a);
    let mut a = start();
    check_fallback(&mut a);
    wp("wp-start");
    until(&mut a, |a| {
        a.programs().supports(Dir::Play) && a.programs().supports(Dir::Rec)
    });
}

fn stream(name: &str, record: bool, extra: &str) -> Running {
    let file = guard().join(format!("{name}.wav"));
    if !record && !file.exists() {
        let tone: Vec<f32> = (0..48000 * 15)
            .map(|i| 0.125 * (i as f64 * std::f64::consts::TAU * 997. / 48000.).sin() as f32)
            .collect();
        wav::write(&file, 48000, &[&tone, &tone], wav::Format::Float32).unwrap();
    }
    let mut cmd = Command::new(if record { "pw-record" } else { "pw-play" });
    if record {
        cmd.args(["--format", "f32", "--channels", "2", "--rate", "48000"]);
    }
    Running(
        cmd.arg("-P")
            .arg(format!(
                r#"{{ application.name="{name}" application.process.binary="{name}" {extra} }}"#
            ))
            .arg(file)
            .spawn()
            .unwrap(),
    )
}

fn on(a: &App, name: &str, dir: Dir, win: u64) -> bool {
    a.programs()
        .rows
        .iter()
        .any(|r| r.name == name && r.dir == dir && r.on.contains(&win))
}

fn click(a: &mut App, i: usize, name: &str, dir: Dir) {
    until(a, |a| a.programs().rows.iter().any(|r| r.name == name && r.dir == dir));
    let key = a
        .programs()
        .rows
        .iter()
        .find(|r| r.name == name && r.dir == dir)
        .unwrap()
        .key
        .clone();
    a.toggle_program(i, dir, &key);
}

fn peak(a: &App) -> f32 {
    a.chans[0].meter.peak[0].swap(0.)
}

fn links(program: &str, device: &str) -> Vec<u64> {
    let data = output("pw-dump", &[]);
    let graph: Vec<serde_json::Value> = serde_json::from_str(&data).unwrap();
    let nodes = |key: &str, val: &str| {
        graph
            .iter()
            .filter(|n| n["type"] == "PipeWire:Interface:Node" && n["info"]["props"][key] == val)
            .filter_map(|n| n["id"].as_u64())
            .collect::<Vec<_>>()
    };
    let streams = nodes("application.name", program);
    let sinks = nodes("node.name", device);
    graph
        .iter()
        .filter(|n| n["type"] == "PipeWire:Interface:Link")
        .filter_map(|n| {
            let p = &n["info"];
            (streams.contains(&p["output-node-id"].as_u64()?) && sinks.contains(&p["input-node-id"].as_u64()?))
                .then_some(n["id"].as_u64()?)
        })
        .collect()
}

#[test]
#[ignore]
fn move_signal_and_back() {
    let mut a = start();
    let _player = stream("Player", false, "");
    click(&mut a, 0, "Player", Dir::Play);
    until(&mut a, |a| {
        on(a, "Player", Dir::Play, a.chans[0].s.win)
            && a.status.starts_with("Player plays")
            && (0.12..0.13).contains(&peak(a))
    });
    assert_eq!(a.programs().collapsed(&a.chans[0].s, Dir::Play), "Player");
    assert_eq!(a.status, r#"Player plays into "1 Audio"."#);
    click(&mut a, 0, "Player", Dir::Play);
    until(&mut a, |a| {
        !on(a, "Player", Dir::Play, a.chans[0].s.win) && a.status == "Player uses the default device again."
    });
    assert_eq!(links("Player", "Test Sink").len(), 2);
    peak(&a);
    sleep(Duration::from_millis(100));
    assert_eq!(peak(&a), 0.);
}

#[test]
#[ignore]
fn next_stream_follows() {
    let mut a = devices();
    let _one = stream("Browser", false, "");
    click(&mut a, 0, "Browser", Dir::Play);
    until(&mut a, |a| on(a, "Browser", Dir::Play, 1));
    let sink = node_name(1, Dir::Play);
    wait_for(1, || links("Browser", &sink).len() == 2);
    let _two = stream("Browser", false, "");
    wait_for(2, || links("Browser", &sink).len() == 4);
    click(&mut a, 0, "Browser", Dir::Play);
    wait_for(2, || links("Browser", "Test Sink").len() == 4);
}

#[test]
#[ignore]
fn recording_program() {
    let mut a = devices();
    a.chans[0].s.sends[0] = 0.;
    a.chans[2].s.vol = -6.;
    a.touch();
    let _tone = stream("Synth", false, "");
    let mut rec = stream("Recorder", true, "");
    click(&mut a, 0, "Synth", Dir::Play);
    until(&mut a, |a| peak(a) > 0.12);
    click(&mut a, 2, "Recorder", Dir::Rec);
    until(&mut a, |a| {
        on(a, "Recorder", Dir::Rec, 2) && a.status == r#"Recorder records "Drums"."#
    });
    sleep(Duration::from_millis(480));
    click(&mut a, 2, "Recorder", Dir::Rec);
    until(&mut a, |a| !on(a, "Recorder", Dir::Rec, 2));
    sleep(Duration::from_millis(250));
    // Let pw-record finish its WAV header.
    unsafe {
        libc::kill(rec.0.id() as i32, libc::SIGINT);
    }
    wait_for(1, || rec.0.try_wait().unwrap().is_some());
    let wav = wav::read(&guard().join("Recorder.wav")).unwrap();
    let samples = &wav.channels[0];
    let level = samples
        .as_chunks::<4800>()
        .0
        .iter()
        .map(|chunk| (chunk.iter().map(|x| x * x).sum::<f32>() / 4800.).sqrt())
        .fold(0f32, f32::max);
    eprintln!("recorded RMS {level}");
    assert!((0.042..0.046).contains(&level));
    assert!(samples.iter().rev().take(2400).all(|x| x.abs() < 1e-5));
}

#[test]
#[ignore]
fn restart_audio_rechecks_jack() {
    let mut a = devices();
    let _player = stream("Organ", false, "");
    click(&mut a, 0, "Organ", Dir::Play);
    until(&mut a, |a| peak(a) > 0.12);
    let ports = a.programs().ports.clone();
    a.restart_audio();
    assert!(a.programs().ports.is_empty());
    peak(&a);
    until(&mut a, |a| {
        a.programs().ports == ports && on(a, "Organ", Dir::Play, 1) && peak(a) > 0.12
    });
}

#[test]
#[ignore]
fn reapply_after_restart() {
    let mut a = devices();
    let _player = stream("Radio", false, "");
    click(&mut a, 0, "Radio", Dir::Play);
    until(&mut a, |a| peak(a) > 0.12);
    let ports = a.programs().ports[&(1, Dir::Play)].clone();
    drop(a);
    wait_for(1, || links("Radio", "Test Sink").len() == 2);
    let mut a = devices();
    assert_ne!(a.programs().ports[&(1, Dir::Play)], ports);
    until(&mut a, |a| on(a, "Radio", Dir::Play, 1) && peak(a) > 0.12);
}

#[test]
#[ignore]
fn skips() {
    let mut a = start();
    let _meter = stream("Meter", true, "stream.monitor=true");
    let _note = stream("Note", false, "media.role=Notification");
    let _fixed = stream("Fixed", false, "node.dont-move=true");
    let _own = stream("Own", false, &format!("application.process.id={}", std::process::id()));
    let _player = stream("Visible", false, "");
    until(&mut a, |a| a.programs().rows.iter().any(|r| r.name == "Visible"));
    sleep(Duration::from_millis(150));
    a.tick();
    for row in &a.programs().rows {
        assert!(
            !["Meter", "Note", "Fixed", "Own"].contains(&row.name.as_str()),
            "{row:?}"
        );
    }
}

#[test]
#[ignore]
fn rename_keeps_stream() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    let mut a = devices();
    let _player = stream("Piano", false, "");
    click(&mut a, 0, "Piano", Dir::Play);
    until(&mut a, |a| peak(a) > 0.12);
    let name = node_name(1, Dir::Play);
    let before = links("Piano", &name);
    assert_eq!(before.len(), 2);
    let (client, _) = jack::Client::new("Monitor", jack::ClientOptions::NO_START_SERVER).unwrap();
    // Count consecutive silent samples at the mixer's actual main output.
    let port = client.register_port("in", jack::AudioIn::default()).unwrap();
    let dest = port.name().unwrap();
    let source = client
        .ports(Some("^Bubbleton.*:out_1$"), None, jack::PortFlags::IS_OUTPUT)
        .into_iter()
        .next()
        .unwrap();
    let longest = Arc::new(AtomicUsize::new(0));
    let observed = longest.clone();
    let mut silence = 0;
    let signal = Arc::new(AtomicBool::new(false));
    let detected = signal.clone();
    let mut started = false;
    let process = jack::contrib::ClosureProcessHandler::new(move |_: &jack::Client, ps: &jack::ProcessScope| {
        for &x in port.as_slice(ps) {
            if x.abs() > 0.0001 {
                if !started {
                    started = true;
                    detected.store(true, Ordering::Relaxed);
                }
                silence = 0;
            } else if started {
                silence += 1;
                observed.fetch_max(silence, Ordering::Relaxed);
            }
        }
        jack::Control::Continue
    });
    let probe = client.activate_async((), process).unwrap();
    probe.as_client().connect_ports_by_name(&source, &dest).unwrap();
    wait_for(1, || signal.load(Ordering::Relaxed));
    sleep(Duration::from_millis(120));
    let ports = a.programs().ports[&(1, Dir::Play)].clone();
    a.chans[0].s.name = "[Percussion]".into();
    until(&mut a, |_| pulse("sinks").contains("Description: [Percussion]"));
    sleep(Duration::from_millis(160));
    a.tick();
    assert_eq!(before, links("Piano", &name));
    assert_eq!(a.programs().ports[&(1, Dir::Play)], ports);
    eprintln!("longest silent stretch {} frames", longest.load(Ordering::Relaxed));
    assert!(longest.load(Ordering::Relaxed) <= a.audio.as_ref().unwrap().info().block);
    assert!(peak(&a) > 0.12);
}

#[test]
#[ignore]
fn defaults_without_hardware() {
    // Exercise removal on a second disposable server so other tests retain
    // their clock driver even when this test fails.
    let root = guard();
    if var("DISPOSABLE_SERVER").is_err() {
        let dir = root.join("disposable");
        let rt = dir.join("rt");
        let tool = |cmd: &str| {
            Command::new("tools/private-pipewire.sh")
                .arg(cmd)
                .arg(&dir)
                .env("PW_SESSION", "1")
                .env("PIPEWIRE_REMOTE", rt.join("pipewire-0"))
                .env("XDG_RUNTIME_DIR", &rt)
                .env("PULSE_SERVER", format!("unix:{}/pulse/native", rt.display()))
                .status()
                .unwrap()
        };
        assert!(tool("start").success());
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "defaults_without_hardware", "--nocapture"])
            .env("PW_DIR", &dir)
            .env("DISPOSABLE_SERVER", "1")
            .env("PIPEWIRE_REMOTE", rt.join("pipewire-0"))
            .env("XDG_RUNTIME_DIR", &rt)
            .env("PULSE_SERVER", format!("unix:{}/pulse/native", rt.display()))
            .status();
        assert!(tool("stop").success());
        assert!(child.unwrap().success());
        return;
    }
    assert!(root.ends_with("disposable"));
    let _app = devices();
    let defaults = || output("pw-metadata", &["-n", "default"]);
    assert!(!output("pactl", &["info"]).contains("bubbleton."));
    assert!(defaults().contains("Test Sink") && defaults().contains("Test Source"));
    let nodes: Vec<serde_json::Value> = serde_json::from_str(&output("pw-dump", &[])).unwrap();
    for kind in ["Test Source", "Test Sink"] {
        for n in &nodes {
            if n["type"] == "PipeWire:Interface:Node"
                && n["info"]["props"]["node.name"]
                    .as_str()
                    .is_some_and(|s| s.starts_with(kind))
            {
                output("pw-cli", &["destroy", &n["id"].to_string()]);
            }
        }
        if kind == "Test Source" {
            wait_for(1, || !pulse("sources").contains(&node_name(2, Dir::Rec)));
            assert!(pulse("sinks").contains(&node_name(1, Dir::Play)));
            assert!(!output("pactl", &["info"]).contains("bubbleton."));
        }
    }
    sleep(Duration::from_millis(400));
    let after = defaults();
    eprintln!("without hardware {after}");
    assert!(!after.contains("bubbleton."), "{after}");
    assert!(!pulse("sinks").contains(&node_name(1, Dir::Play)));
    assert!(!pulse("sources").contains(&node_name(2, Dir::Rec)));
    let info = output("pactl", &["info"]);
    assert!(!info.contains("bubbleton."), "{info}");
    for (name, class) in [("Speaker", "Audio/Sink"), ("Microphone", "Audio/Source/Virtual")] {
        output(
            "pw-cli",
            &[
                "create-node",
                "adapter",
                &format!(
                    "{{ factory.name=support.null-audio-sink node.name={name} object.linger=true media.class={class} audio.position=[ FL FR ] }}"
                ),
            ],
        );
    }
    wait_for(2, || {
        pulse("sinks").contains(&node_name(1, Dir::Play)) && pulse("sources").contains(&node_name(2, Dir::Rec))
    });
    let info = output("pactl", &["info"]);
    assert!(
        info.contains("Default Sink: Speaker") && info.contains("Default Source: Microphone"),
        "{info}"
    );
}

#[test]
#[ignore]
fn plain_jack_and_missing_library() {
    let root = guard();
    let server = format!(
        "bubbleton_{}",
        root.parent().unwrap().file_name().unwrap().to_str().unwrap()
    );
    if let Ok(mode) = var("JACK_CASE") {
        assert_eq!(var("JACK_DEFAULT_SERVER").unwrap(), server);
        let mut a = start();
        assert_eq!(a.audio.as_ref().unwrap().info().out_name, "system");
        check_fallback(&mut a);
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        assert_eq!(maps.contains("libpipewire-0.3.so"), mode == "plain");
        assert!(!a.programs().available && a.programs().rows.is_empty());
        assert!(a.status.is_empty(), "{}", a.status);
        return;
    }
    // A named dummy JACK server alongside the private PipeWire server. Each
    // library search path needs a fresh process (both APIs are loaded once).
    let jack = PathBuf::from(var("JACK_TEST_ROOT").expect("JACK_TEST_ROOT must name a JACK2 installation"));
    let lib = jack.join("lib");
    assert!(lib.join("libjack.so.0").is_file());
    let mut daemon = Running(
        Command::new(jack.join("bin/jackd"))
            .env("JACK_DEFAULT_SERVER", &server)
            .env("LD_LIBRARY_PATH", &lib)
            .args(["-r", "-n", &server, "-d", "dummy", "-p", "256"])
            .spawn()
            .unwrap(),
    );
    sleep(Duration::from_millis(600));
    assert!(daemon.0.try_wait().unwrap().is_none());
    for mode in ["plain", "absent"] {
        let mut path = lib.display().to_string();
        if mode == "plain" {
            path.push_str(&format!(":{}", var("LD_LIBRARY_PATH").unwrap()));
        }
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "plain_jack_and_missing_library", "--nocapture"])
            .env("JACK_DEFAULT_SERVER", &server)
            .env("JACK_NO_START_SERVER", "1")
            .env("JACK_CASE", mode)
            .env("LD_LIBRARY_PATH", path)
            .status()
            .unwrap();
        assert!(status.success(), "{mode}");
    }
    unsafe {
        libc::kill(daemon.0.id() as i32, libc::SIGINT);
    }
    wait_for(2, || daemon.0.try_wait().unwrap().is_some());
}

fn check_fallback(a: &mut App) {
    guard();
    let (client, _) = jack::Client::new("FallbackProbe", jack::ClientOptions::NO_START_SERVER).unwrap();
    let mut port = client.register_port("tone", jack::AudioOut::default()).unwrap();
    a.chans[0].s.in_dev = client.name().to_owned();
    a.chans[0].s.input = Input::Mono(0);
    let callback = jack::contrib::ClosureProcessHandler::new(move |_: &jack::Client, ps: &jack::ProcessScope| {
        port.as_mut_slice(ps).fill(0.125);
        jack::Control::Continue
    });
    let _probe = client.activate_async((), callback).unwrap();
    a.touch_structure();
    for _ in 0..25 {
        a.tick();
        sleep(Duration::from_millis(12));
        assert!(!a.programs().available && a.programs().rows.is_empty());
    }
    assert!(a.status.is_empty(), "{}", a.status);
    let value = peak(a);
    eprintln!("fallback track peak {value}");
    assert!((value - 0.125).abs() < 0.001);
}
