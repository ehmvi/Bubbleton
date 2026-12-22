//! The plugin scan through probe children of the real program (`bubbleton --probe-vst3`), which
//! cargo builds for integration tests.
use bubbleton::plugin::scan::{self, PROBE_ARG, PROBE_DEADLINE, ProbeCommand};
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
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
