//! The CLAP test plugin and an allocation count, shared by the plugin tests.
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn clap_executable(module: &Path) -> PathBuf {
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

pub fn build_clap(module: &Path) -> bool {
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
        .args(["-lm", "-lpthread"])
        .status();
    if result.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        eprintln!("skipped CLAP fixture, no C compiler available");
        return false;
    }
    assert!(result.unwrap().success());
    true
}

#[cfg(target_os = "linux")]
pub mod realtime {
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
