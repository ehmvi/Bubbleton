//! Integration tests of the real one-shot and streaming probe children.
use bubbleton::plugin::scan::{self, PROBE_ARG, PROBE_DEADLINE, ProbeCommand};
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(target_os = "linux")]
use std::time::Instant;

/// `fixtures/plugins` of the repository, or `None` (with a note) when it is not there, as in the
/// Nix build sandbox.
#[cfg(target_os = "linux")]
fn fixtures() -> Option<PathBuf> {
    let fx = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/plugins");
    if fx.is_dir() {
        Some(fx)
    } else {
        eprintln!("skipped: {} is missing", fx.display());
        None
    }
}

fn tmp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bubbleton-scan-probe-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn bubbleton() -> ProbeCommand {
    ProbeCommand {
        program: env!("CARGO_BIN_EXE_bubbleton").into(),
        args: vec![scan::SCAN_ARG.into()],
        deadline: PROBE_DEADLINE,
    }
}

#[test]
#[cfg(target_os = "linux")]
fn probe_child_prints_one_json_line() {
    let Some(fx) = fixtures() else { return };
    let zam = fx.join("zam-plugins/lib/vst3/ZamComp.vst3");
    let out = Command::new(env!("CARGO_BIN_EXE_bubbleton"))
        .arg(PROBE_ARG)
        .arg(&zam)
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.starts_with("[{\"name\":\"ZamComp\",\"cid\":\"") && text.ends_with("\"}]\n"),
        "{text:?}"
    );
}

#[test]
fn invalid_probe_arguments() {
    // No bundle argument: failure. A bundle that does not load: an empty list.
    assert!(
        !Command::new(env!("CARGO_BIN_EXE_bubbleton"))
            .arg(PROBE_ARG)
            .output()
            .unwrap()
            .status
            .success()
    );
    let none = Command::new(env!("CARGO_BIN_EXE_bubbleton"))
        .arg(PROBE_ARG)
        .arg("/no/such.vst3")
        .output()
        .unwrap();
    assert!(none.status.success());
    assert_eq!(none.stdout, b"[]\n");
}

#[test]
#[cfg(target_os = "linux")]
fn fixtures_scan_through_children_equals_in_process() {
    let Some(fx) = fixtures() else { return };
    let s = |p: PathBuf| p.to_string_lossy().into_owned();
    let dirs = vec![
        s(fx.join("zam-plugins/lib")),
        s(fx.join("dexed/lib/vst3")),
        s(fx.join("dragonfly-reverb/lib/vst3")),
        s(fx.join("wolf-shaper/lib/vst")),
    ];
    let d = tmp_dir("fixtures");
    let t0 = Instant::now();
    let children = scan::scan_using(&dirs, Some(&bubbleton()), &d.join("a.json"));
    let took = t0.elapsed();
    let in_process = scan::scan_using(&dirs, None, &d.join("b.json"));
    assert_eq!(children, in_process);
    // 24 bundles in the fixtures, each with at least one class.
    assert!(children.iter().filter(|e| e.vst3).count() >= 24, "{children:#?}");
    eprintln!("scan of {} entries through children: {took:?}", children.len());
    assert!(d.join("a.json").is_file());
    let _ = std::fs::remove_dir_all(&d);
}

/// Minimal native factory with one class. The probe must find the executable by
/// Info.plist and enter it with a CFBundle on the process main thread.
#[cfg(target_os = "macos")]
#[test]
fn native_bundle_probe() {
    use std::fs;
    let dir = tmp_dir("native");
    let bundle = dir.join("Renamed.vst3");
    let contents = bundle.join("Contents");
    fs::create_dir_all(contents.join("MacOS")).unwrap();
    fs::write(
        contents.join("Info.plist"),
        r#"<plist version="1.0"><dict>
           <key>CFBundleExecutable</key><string>Probe</string>
           <key>CFBundleIdentifier</key><string>org.bubbleton.test.probe</string>
           </dict></plist>"#,
    )
    .unwrap();
    let src = dir.join("probe.c");
    fs::write(
        &src,
        r#"
        #include <CoreFoundation/CFBundle.h>
        #include <pthread.h>
        #include <stdbool.h>
        bool bundleEntry(CFBundleRef b) {
            return pthread_main_np() && b && CFBundleGetIdentifier(b) != NULL;
        }
        bool bundleExit(void) { return true; }
        typedef struct { char cid[16]; int count; char category[32], name[64]; } TestClass;
        static int query(void *p, const void *iid, void **out) { *out = NULL; return -1; }
        static unsigned ref(void *p) { return 1; }
        static int count(void *p) { return 1; }
        static int info(void *p, int i, TestClass *out) {
            *out = (TestClass){ { 1, 2, 3 }, 1, "Audio Module Class", "Test Effect" };
            return 0;
        }
        void *GetPluginFactory(void) {
            static void *methods[] = { query, ref, ref, NULL, count, info, NULL };
            static void **factory = methods;
            return &factory;
        }
    "#,
    )
    .unwrap();
    let compiled = Command::new(std::env::var_os("CC").unwrap_or_else(|| "cc".into()))
        .args(["-bundle", "-framework", "CoreFoundation", "-o"])
        .arg(contents.join("MacOS/Probe"))
        .arg(src)
        .status()
        .unwrap();
    assert!(compiled.success());
    let list = scan::scan_using(
        &[dir.to_string_lossy().into_owned()],
        Some(&bubbleton()),
        &dir.join("cache.json"),
    );
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "Test Effect");
    assert_eq!(list[0].cid, "01020300000000000000000000000000");
    assert_eq!(list[0].path, bundle.to_string_lossy());
    fs::remove_dir_all(dir).unwrap();
}

fn clap_executable(module: &Path) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        module.to_path_buf()
    }
    #[cfg(target_os = "macos")]
    {
        let contents = module.join("Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        std::fs::write(
            contents.join("Info.plist"),
            r#"<plist version="1.0"><dict>
                <key>CFBundleExecutable</key><string>Effect</string>
            </dict></plist>"#,
        )
        .unwrap();
        contents.join("MacOS/Effect")
    }
}

fn build_clap(module: &Path) -> bool {
    let compiler = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
    let mut cmd = Command::new(compiler);
    #[cfg(target_os = "linux")]
    cmd.args(["-shared", "-fPIC"]);
    #[cfg(target_os = "macos")]
    cmd.arg("-bundle");
    let result = cmd
        .arg(format!(r#"-DHOST_URL="{}""#, env!("CARGO_PKG_REPOSITORY")))
        .arg(format!(r#"-DHOST_VERSION="{}""#, env!("CARGO_PKG_VERSION")))
        .arg("-o")
        .arg(clap_executable(module))
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/clap_fixture.c"))
        .status();
    if result.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        eprintln!("skipped CLAP fixture, no C compiler available");
        return false;
    }
    assert!(result.unwrap().success());
    true
}

#[test]
fn clap_child_recovers_and_caches_all_descriptors() {
    use bubbleton::persist;
    let dir = tmp_dir("clap-scan");
    let module = dir.join("Gain.CLAP");
    if !build_clap(&module) {
        return;
    }
    let crash = dir.join("Crash.clap");
    #[cfg(target_os = "macos")]
    let executable = module.join("Contents/MacOS/Effect");
    #[cfg(target_os = "linux")]
    let executable = &module;
    std::fs::copy(executable, clap_executable(&crash)).unwrap();
    let dirs = [dir.display().to_string()];
    let cache_file = dir.join("cache.json");
    let report = scan::scan_report(&dirs, Some(&bubbleton()), &cache_file);
    assert_eq!(
        report.status(),
        format!("Found 2 plugins. Could not open: {}", crash.display())
    );
    assert_eq!(report.entries[0].name, "Gain");
    assert_eq!(report.entries[0].cid, "org.example.gain");
    assert_eq!(report.entries[1].cid, "org.example.mono");
    assert!(
        report
            .entries
            .iter()
            .all(|e| !e.vst3 && e.path == module.to_string_lossy())
    );
    let cache = persist::load_scan_cache_from(&cache_file);
    assert_eq!(cache.len(), 1);
    assert_eq!(cache[&*module.to_string_lossy()].2.len(), 2);
    // No executable available for this second pass. Only cache hits can succeed.
    assert_eq!(scan::scan_report(&dirs, None, &cache_file), report);
    let out = Command::new(env!("CARGO_BIN_EXE_bubbleton"))
        .arg(PROBE_ARG)
        .arg(&module)
        .output()
        .unwrap();
    assert!(out.status.success());
    let rows: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rows[0]["cid"], "org.example.mono");
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(target_os = "linux")]
mod realtime {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    struct Count;
    #[global_allocator]
    static ALLOCATOR: Count = Count;
    thread_local! {
        // Count only this test's simulated audio callback, excluding other
        // tests and the plugin thread servicing its timers.
        static ALLOCATIONS: Cell<Option<usize>> = const { Cell::new(None) };
    }

    // SAFETY: all operations forward the same pointers and layouts to System.
    unsafe impl GlobalAlloc for Count {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = ALLOCATIONS.try_with(|n| n.set(n.get().map(|count| count + 1)));
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    pub fn without_allocating(f: impl FnOnce()) {
        ALLOCATIONS.set(Some(0));
        f();
        assert_eq!(ALLOCATIONS.replace(None), Some(0));
    }
}

// A libtest worker cannot dispatch synchronously to AppKit's main thread.
#[cfg(target_os = "linux")]
#[test]
fn clap_audio_state_and_lifecycle() {
    use bubbleton::device::{self, DevKind, Live};
    use bubbleton::model::PluginDesc;
    use bubbleton::plugin::clap::{LATENCY_CHANGED, PLUGIN_EDITED};
    use std::sync::atomic::Ordering::Relaxed;
    use std::time::Duration;

    let dir = tmp_dir("clap-audio");
    let module = dir.join("Gain.CLAP");
    if !build_clap(&module) {
        return;
    }
    let mut desc = PluginDesc::builtin(&module.to_string_lossy(), "");
    desc.cid = "org.example.gain".into();
    desc.state = "02ab".into();
    let dev = device::load(&desc, 48000.0, 4).unwrap();
    assert_eq!(dev.kind, DevKind::Clap);
    assert_eq!(dev.name, "Gain");
    let wait_latency = |expected| {
        let until = Instant::now() + Duration::from_secs(5);
        while dev.imp.latency_samples() != expected {
            assert!(Instant::now() < until, "missing callback, timer, fd or restart");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait_latency(37);
    // Engine sync holds the mixer lock. Even queueing a plugin-thread job here is unsafe.
    realtime::without_allocating(|| assert_eq!(dev.imp.latency_samples(), 37));
    assert!(dev.imp.has_sidechain());
    assert_eq!(dev.imp.state(), [2, 0xab]);
    dev.imp.set_sidechain_active(true);
    let (mut l, mut r) = ([1.0; 7], [3.0; 7]);
    realtime::without_allocating(|| {
        dev.imp
            .midi(&[[0x93, 60, 127], [0x83, 60, 42], [0x93, 60, 0], [0xb3, 7, 99]]);
        dev.imp
            .process_with_sidechain(&mut l, &mut r, Some((&[0.25; 7], &[-0.5; 7])));
    });
    assert_eq!(l, [2.25; 7]);
    assert_eq!(r, [5.5; 7]);
    dev.imp.set_sidechain_active(false);
    dev.imp.set_state(&[3, 0xab]);
    dev.imp
        .process_with_sidechain(&mut l, &mut r, Some((&[1.0; 7], &[2.0; 7])));
    assert_eq!(l, [6.75; 7]);
    assert_eq!(r, [16.5; 7]);
    LATENCY_CHANGED.store(false, Relaxed);
    // Hold the restart open: the blocks in between pass dry and keep their events.
    let trace = dir.join("Gain.CLAP.events");
    std::fs::write(&trace, "restart").unwrap();
    dev.imp.midi(&[[0xb0, 1, 0]]);
    dev.imp.process(&mut l[..4], &mut r[..4]);
    let until = Instant::now() + Duration::from_secs(5);
    while std::fs::read_to_string(&trace).unwrap() != "busy" {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut held = [0.125; 4];
    realtime::without_allocating(|| {
        dev.imp.midi(&[[0x93, 60, 127], [0x83, 60, 42]]);
        dev.imp.process(&mut held, &mut r[..4]);
    });
    assert_eq!(held, [0.125; 4]);
    assert!(dev.imp.is_busy());
    std::fs::remove_file(&trace).unwrap();
    wait_latency(38);
    // The plugin restarted itself: the mixer must realign delay compensation.
    assert!(LATENCY_CHANGED.swap(false, Relaxed));
    // The fixture checks all four events in one block and records 'M'.
    dev.imp.midi(&[[0x93, 60, 0], [0xb3, 7, 99]]);
    dev.imp.process(&mut held, &mut r[..4]);
    assert_eq!(held, [0.375; 4]);
    dev.imp.midi(&[[0xb0, 2, 0]]);
    dev.imp.process(&mut l[..4], &mut r[..4]);
    assert_eq!(l[..4], [0.0; 4]);
    assert_eq!(r[..4], [0.0; 4]);
    // No audio for a while: the plugin thread flushes (the fixture sets 5).
    PLUGIN_EDITED.store(false, Relaxed);
    dev.imp.midi(&[[0xb0, 3, 0]]);
    dev.imp.process(&mut l[..4], &mut r[..4]);
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(dev.imp.state(), [5, 0xab]);
    assert!(PLUGIN_EDITED.load(Relaxed));
    // Audio running: the snapshot waits for the next block to carry the
    // change (the fixture sets 4), never taking the audio guard to flush.
    dev.imp.midi(&[[0xb0, 3, 0]]);
    dev.imp.process(&mut l[..4], &mut r[..4]);
    let snapshot = std::thread::scope(|scope| {
        let save = scope.spawn(|| dev.imp.state());
        while !save.is_finished() {
            dev.imp.process(&mut l[..4], &mut r[..4]);
            std::thread::sleep(Duration::from_millis(1));
        }
        save.join().unwrap()
    });
    assert_eq!(snapshot, [4, 0xab]);
    device::sync_states(std::slice::from_mut(&mut desc), &[Live::Dev(dev)]);
    assert_eq!(desc.state, "04ab");
    assert_eq!(std::fs::read_to_string(&trace).unwrap(), "IASMTDASMTDX\n");

    // Same resident module, unknown id falls back to the mono descriptor.
    desc.cid = "missing".into();
    let mono = device::load(&desc, 48000.0, 4).unwrap();
    assert_eq!(mono.cid, "org.example.mono");
    assert!(!mono.imp.has_sidechain());
    let (mut l, mut r) = ([1.0; 4], [2.0; 4]);
    mono.imp.process(&mut l, &mut r);
    assert_eq!(l, [6.0; 4]);
    assert_eq!(r, l);
    let mut invalid = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0];
    let mut silence = [0.0; 4];
    mono.imp.process(&mut invalid, &mut silence);
    assert_eq!(invalid, [0.0; 4]);
    assert_eq!(silence, invalid);
    mono.imp.prepare(48000.0, 4);
    mono.imp.prepare(48000.0, 0);
    assert_eq!(mono.imp.latency_samples(), 0);
    drop(mono);
    assert_eq!(std::fs::read_to_string(trace).unwrap(), "IASMTDASMTDX\nIASTDADX\n");
    // Another path to the same file reuses the resident module: the fixture
    // refuses a second init of its loaded library.
    let alias = dir.join("alias");
    std::os::unix::fs::symlink(&dir, &alias).unwrap();
    desc.path = alias.join("Gain.CLAP").to_string_lossy().into_owned();
    drop(device::load(&desc, 48000.0, 4).unwrap());
    std::fs::remove_dir_all(dir).unwrap();
}
