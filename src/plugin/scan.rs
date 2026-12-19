//! Plugin scan and scan cache. Spec: `plugins-vst2-scan` section 2.9 and 3.1.
//! Linux rules: VST2 candidates are `*.so` files that `vst2::looks_like_vst2` accepts (they are
//! not loaded); `*.vst3` entries (folders or regular files) are probed unless the cache has
//! them. On macOS, VST2 and VST3 are both bundles (`.vst` and `.vst3`).
//!
//! A probe loads foreign code, which may hang or crash. The original probes on its scan worker,
//! so a bad plugin stalls only the scan. Here the probe runs in a child process (this program
//! started again with [`PROBE_ARG`]): a crash, a hang past [`PROBE_DEADLINE`] or bad output
//! reads as "no plugin in this bundle" and is cached like any empty result, and the plugin
//! thread of the app is never involved. The in-process probe is the fallback when the program
//! cannot start itself (no path to its own executable, or the spawn fails, e.g. the file was
//! replaced or deleted by an upgrade).
use crate::model::Entry;
use crate::persist::{self, ScanCache};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Hidden first argument: `bubbleton --probe-vst3 <bundle>` probes one bundle and exits. Handled
/// at the very top of `main`, before anything of the app starts.
pub const PROBE_ARG: &str = "--probe-vst3";

/// Time a probe child gets for one bundle. Choice: loading a module and reading its factory
/// takes well under a second for the fixture plugins (JUCE and DPF), and a few seconds for a
/// large plugin read from a cold disk; 10 s leaves a wide margin for a loaded machine while a
/// hung bundle costs at most 10 s of one of the parallel slots (a result that timed out is
/// cached as empty until the module file changes, so a too-short deadline would hide a plugin).
pub const PROBE_DEADLINE: Duration = Duration::from_secs(10);

/// Probe children running at once.
const MAX_CHILDREN: usize = 4;

/// Largest answer read from a probe child; more is bad output.
const MAX_ANSWER: usize = 1 << 20;

/// How the scan starts a probe child: `program args... <bundle>`.
#[derive(Clone, Debug)]
pub struct ProbeCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub deadline: Duration,
}

impl ProbeCommand {
    /// This program with [`PROBE_ARG`]: `current_exe()`, else `argv[0]`. `None` when neither is
    /// known; the scan then probes in-process.
    pub fn this_program() -> Option<ProbeCommand> {
        let program = std::env::current_exe()
            .ok()
            .or_else(|| std::env::args_os().next().filter(|a| !a.is_empty()).map(PathBuf::from))?;
        Some(ProbeCommand {
            program,
            args: vec![PROBE_ARG.into()],
            deadline: PROBE_DEADLINE,
        })
    }
}

/// Blocking; called on a worker thread. Walks `dirs` in order, recursively, builds the
/// catalogue sorted by lower-cased name (stable), and rewrites the scan cache with the
/// bundles seen in this scan.
pub fn scan(dirs: &[String]) -> Vec<Entry> {
    scan_using(
        dirs,
        ProbeCommand::this_program().as_ref(),
        &crate::paths::scan_cache_file(),
    )
}

/// [`scan`] with the probe command and the cache file given; `probe = None` probes in-process.
/// The cache is rewritten even when the scan found nothing; a write error is ignored (the
/// cache can be rebuilt).
pub fn scan_using(dirs: &[String], probe: Option<&ProbeCommand>, cache_file: &Path) -> Vec<Entry> {
    let in_child = |path: &str| match probe {
        Some(cmd) => probe_in_child(cmd, path).unwrap_or_else(|_| super::vst3::probe(path)),
        None => super::vst3::probe(path),
    };
    let probes = Probes {
        is_vst2: &super::vst2::looks_like_vst2,
        probe_vst3: &in_child,
        module: &super::vst3::module_path,
    };
    scan_to(dirs, &probes, cache_file)
}

fn scan_to(dirs: &[String], probes: &Probes, cache_file: &Path) -> Vec<Entry> {
    let mut cache = persist::load_scan_cache_from(cache_file);
    let list = scan_with(dirs, probes, &mut cache);
    let _ = persist::save_scan_cache_to(cache_file, &cache);
    list
}

/// The plugin-specific checks, passed in so the walk and the cache logic can be tested with
/// fakes.
struct Probes<'a> {
    /// `vst2::looks_like_vst2`.
    is_vst2: &'a dyn Fn(&Path) -> bool,
    /// One bundle's classes; called from up to [`MAX_CHILDREN`] threads at once.
    probe_vst3: &'a (dyn Fn(&str) -> Vec<Entry> + Sync),
    /// `vst3::module_path`: the file whose mtime and size key the cache.
    module: &'a dyn Fn(&Path) -> PathBuf,
}

/// The scan itself. `cache` holds the previous cache on entry and the new one (only the
/// bundles seen now) on return.
fn scan_with(dirs: &[String], probes: &Probes, cache: &mut ScanCache) -> Vec<Entry> {
    let mut walk = Walk {
        vst2: Vec::new(),
        vst3: Vec::new(),
        visited: HashSet::new(),
    };
    for d in dirs {
        walk.dir(Path::new(d), probes);
    }

    let old = std::mem::take(cache);
    let bundles: Vec<(String, (u64, u64))> = walk
        .vst3
        .iter()
        .map(|p| (p.to_string_lossy().into_owned(), stamp(&(probes.module)(p))))
        .collect();
    let hit = |key: &str, st: (u64, u64)| match old.get(key) {
        Some((m, s, e)) if st != (0, 0) && (*m, *s) == st => Some(e),
        _ => None,
    };
    // A key seen twice in one scan (only possible through two distinct paths, see
    // `Walk::visited`) is probed once.
    let mut seen = HashSet::new();
    let todo: Vec<&str> = bundles
        .iter()
        .filter(|(k, st)| hit(k, *st).is_none() && seen.insert(k.as_str()))
        .map(|(k, _)| k.as_str())
        .collect();
    let probed: HashMap<&str, Vec<Entry>> = todo.iter().copied().zip(probe_all(&todo, probes.probe_vst3)).collect();

    let mut list = walk.vst2;
    for (key, st) in &bundles {
        let entries = hit(key, *st)
            .or_else(|| probed.get(key.as_str()))
            .cloned()
            .unwrap_or_default();
        list.extend(entries.iter().cloned());
        cache.insert(key.clone(), (st.0, st.1, entries));
    }
    // `sort_by_cached_key` is stable, as the original's `sort_by` is.
    list.sort_by_cached_key(|e| e.name.to_lowercase());
    list
}

/// `probe` on every key, [`MAX_CHILDREN`] at a time; results in the order of `keys`.
fn probe_all(keys: &[&str], probe: &(dyn Fn(&str) -> Vec<Entry> + Sync)) -> Vec<Vec<Entry>> {
    let next = AtomicUsize::new(0);
    let results: Vec<parking_lot::Mutex<Vec<Entry>>> = keys.iter().map(|_| Default::default()).collect();
    std::thread::scope(|s| {
        for _ in 0..MAX_CHILDREN.min(keys.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(key) = keys.get(i) else { break };
                    *results[i].lock() = probe(key);
                }
            });
        }
    });
    results.into_iter().map(|m| m.into_inner()).collect()
}

struct Walk {
    vst2: Vec<Entry>,
    vst3: Vec<PathBuf>,
    /// Canonical paths of the folders already walked in this scan. Guards against symlink
    /// loops. Choice: it also means a folder reached twice (listed twice, nested in another
    /// listed folder, or through a symlink) is walked once, where the original would list its
    /// plugins twice; Nix profiles make such overlaps common.
    visited: HashSet<PathBuf>,
}

impl Walk {
    fn dir(&mut self, dir: &Path, probes: &Probes) {
        let Ok(canon) = std::fs::canonicalize(dir) else { return };
        if !self.visited.insert(canon) {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        // Choice: entries are taken in file-name order, not in the file system's order, so a
        // scan is reproducible (ties in the final sort keep this order).
        let mut paths: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            // `metadata` follows symlinks: Nix profiles are symlinks into the store.
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            let ext = path.extension().map(|x| x.to_string_lossy().to_ascii_lowercase());
            #[cfg(target_os = "linux")]
            let vst2 = ext.as_deref() == Some("so") && meta.is_file();
            #[cfg(target_os = "macos")]
            let vst2 = ext.as_deref() == Some("vst") && meta.is_dir();
            match ext.as_deref() {
                // Folders and regular files only: opening a FIFO or a device would block.
                Some("vst3") if meta.is_dir() || (cfg!(target_os = "linux") && meta.is_file()) => self.vst3.push(path),
                Some("vst3") => {}
                _ if vst2 && (probes.is_vst2)(&path) => self.vst2.push(Entry {
                    name: path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    path: path.to_string_lossy().into_owned(),
                    cid: String::new(),
                    vst3: false,
                }),
                // Even an incompatible VST2 bundle is opaque to the walk.
                _ if !vst2 && meta.is_dir() => self.dir(&path, probes),
                _ => {}
            }
        }
    }
}

/// `(mtime in ns since 1970, size in bytes)` of a file, following symlinks; `(0, 0)` when the
/// metadata cannot be read, and mtime 0 when it is before 1970.
fn stamp(path: &Path) -> (u64, u64) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (0, 0);
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    (mtime, meta.len())
}

// ---------------------------------------------------------------------------------------------
// Probe child

/// One class in the child's answer: `[{"name":..,"cid":..},..]` on one line.
#[derive(serde::Serialize, serde::Deserialize)]
struct Class {
    name: String,
    cid: String,
}

/// Environment variables a probe child keeps; everything else is dropped. Choice: no
/// `DISPLAY`, `WAYLAND_DISPLAY`, `XAUTHORITY`, `XDG_RUNTIME_DIR` or D-Bus address, so a probe
/// cannot open a window or reach the audio server or the desktop session; reading a factory
/// needs none of them (the fixtures, JUCE and DPF, probe fine without a display).
/// `LD_LIBRARY_PATH` stays because this program (in the dev shell) and plugins may need it to
/// load.
const KEPT_ENV: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "PATH",
    "LANG",
    "LANGUAGE",
    "TMPDIR",
    "TZ",
    "LD_LIBRARY_PATH",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_DIRS",
    "XDG_DATA_DIRS",
];

/// Probes `bundle` in a child process. `Err` only when the child could not be started; every
/// failure after that (crash, timeout, exit code other than 0, bad output) gives `Ok(empty)`.
fn probe_in_child(cmd: &ProbeCommand, bundle: &str) -> std::io::Result<Vec<Entry>> {
    // No module file, or one that is not a regular file (opening a FIFO blocks): nothing to
    // start a child for.
    if !super::vst3::module_path(Path::new(bundle)).is_file() {
        return Ok(Vec::new());
    }
    let mut c = Command::new(&cmd.program);
    c.args(&cmd.args).arg(bundle);
    c.env_clear();
    for (k, v) in std::env::vars_os() {
        let k_str = k.to_string_lossy();
        if KEPT_ENV.contains(&&*k_str) || k_str.starts_with("LC_") {
            c.env(&k, &v);
        }
    }
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    // Its own process group, so a timeout also kills whatever the plugin forked.
    c.process_group(0);
    #[cfg(target_os = "linux")]
    // SAFETY: only async-signal-safe syscalls between fork and exec.
    unsafe {
        c.pre_exec(|| {
            // Dies with the scan thread that waits for it.
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            // Every inherited descriptor above stderr closes at exec, even one some library
            // opened without O_CLOEXEC (Rust's own are CLOEXEC already). Linux 5.11+; on older
            // kernels this fails and only CLOEXEC applies.
            const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
            libc::syscall(
                libc::SYS_close_range,
                3 as libc::c_uint,
                libc::c_uint::MAX,
                CLOSE_RANGE_CLOEXEC,
            );
            Ok(())
        });
    }
    let mut child = c.spawn()?;
    let end = Instant::now() + cmd.deadline;
    let pid = child.id() as libc::pid_t;
    let answer = child.stdout.take().and_then(|out| read_until(out, end));
    let exited = answer.is_some() && exited_by(pid, end);
    // SAFETY: plain syscall; the child is not reaped yet, so its pid (= the group id) is not
    // reused.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    let ok = child.wait().is_ok_and(|s| s.success());
    if !(exited && ok) {
        return Ok(Vec::new());
    }
    Ok(parse_answer(&answer.unwrap_or_default(), bundle).unwrap_or_default())
}

/// Reads `out` to its end; `None` past `end` or beyond [`MAX_ANSWER`] bytes.
fn read_until(mut out: std::process::ChildStdout, end: Instant) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let left = end.checked_duration_since(Instant::now())?;
        let mut pfd = libc::pollfd {
            fd: out.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = left.as_millis().clamp(1, i32::MAX as u128) as i32;
        // SAFETY: one valid pollfd.
        let r = unsafe { libc::poll(&mut pfd, 1, ms) };
        if r < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return None;
        }
        if r <= 0 {
            continue;
        }
        match out.read(&mut chunk) {
            Ok(0) => return Some(buf),
            Ok(n) if buf.len() + n <= MAX_ANSWER => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            _ => return None,
        }
    }
}

/// Waits until the child `pid` has exited, without reaping it; false past `end`.
fn exited_by(pid: libc::pid_t, end: Instant) -> bool {
    loop {
        // SAFETY: zeroed siginfo is valid; WNOWAIT leaves the child to `Child::wait`.
        let done = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let r = libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            );
            r == 0 && info.si_pid() != 0
        };
        if done {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The child's stdout as catalogue entries of `bundle`; `None` unless it is exactly one JSON
/// line of classes with 32-digit upper-case hex class ids.
fn parse_answer(bytes: &[u8], bundle: &str) -> Option<Vec<Entry>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let line = text.strip_suffix('\n')?;
    if line.contains('\n') {
        return None;
    }
    let classes: Vec<Class> = serde_json::from_str(line).ok()?;
    let good_cid = |c: &str| c.len() == 32 && c.bytes().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b));
    if !classes.iter().all(|c| good_cid(&c.cid)) {
        return None;
    }
    Some(
        classes
            .into_iter()
            .map(|c| Entry {
                name: c.name,
                path: bundle.to_string(),
                cid: c.cid,
                vst3: true,
            })
            .collect(),
    )
}

/// The child side of [`PROBE_ARG`]: probes `bundle` in-process, writes the answer as one JSON
/// line on stdout and exits with 0 (2 without a bundle argument). Whatever the plugin prints
/// on stdout goes to /dev/null, so it cannot spoil the answer. Exits with `_exit`, so the
/// plugin's static destructors do not run after the answer is out.
pub fn probe_child_main(bundle: Option<OsString>) -> ! {
    let Some(bundle) = bundle else {
        unsafe { libc::_exit(2) }
    };
    // SAFETY: plain descriptor juggling on fds this process owns.
    let answer_fd = unsafe {
        let fd = libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 3);
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if fd < 0 || null < 0 || libc::dup2(null, 1) < 0 {
            libc::_exit(1);
        }
        libc::close(null);
        fd
    };
    let classes: Vec<Class> = super::vst3::probe(&bundle.to_string_lossy())
        .into_iter()
        .map(|e| Class {
            name: e.name,
            cid: e.cid,
        })
        .collect();
    let mut line = serde_json::to_string(&classes).unwrap_or_else(|_| "[]".into());
    line.push('\n');
    // SAFETY: `answer_fd` is ours and used only here.
    let mut out = unsafe { std::fs::File::from_raw_fd(answer_fd) };
    let code = if out.write_all(line.as_bytes()).is_ok() { 0 } else { 1 };
    // SAFETY: ends the process at once, on purpose (see above).
    unsafe { libc::_exit(code) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::fs;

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
        let d = std::env::temp_dir().join(format!("bubbleton-scan-unit-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(p: &Path, bytes: &[u8]) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }

    /// A bundle with a native executable at the conventional location.
    fn bundle(dir: &Path, stem: &str, bytes: &[u8]) -> PathBuf {
        let b = dir.join(format!("{stem}.vst3"));
        fs::create_dir_all(&b).unwrap();
        touch(&fake_module(&b), bytes);
        b
    }

    fn fake_module(p: &Path) -> PathBuf {
        if p.is_dir() {
            let stem = p.file_stem().unwrap().to_string_lossy().into_owned();
            if cfg!(target_os = "macos") {
                p.join("Contents/MacOS").join(stem)
            } else {
                p.join("Contents")
                    .join(format!("{}-linux", std::env::consts::ARCH))
                    .join(format!("{stem}.so"))
            }
        } else {
            p.to_path_buf()
        }
    }

    /// VST2 when the file starts with "VST2".
    fn fake_vst2(p: &Path) -> bool {
        fs::read(fake_module(p)).is_ok_and(|b| b.starts_with(b"VST2"))
    }

    /// Fake VST3 probe: one class per line of `classes.txt` in the bundle (or none), and counts
    /// calls.
    struct Fake {
        calls: Mutex<Vec<String>>,
    }

    impl Fake {
        fn new() -> Self {
            Fake {
                calls: Mutex::new(Vec::new()),
            }
        }
        fn probe(&self, path: &str) -> Vec<Entry> {
            self.calls.lock().push(path.to_string());
            let text = fs::read_to_string(Path::new(path).join("classes.txt")).unwrap_or_default();
            text.lines()
                .map(|l| Entry {
                    name: l.into(),
                    path: path.into(),
                    cid: format!("CID-{l}"),
                    vst3: true,
                })
                .collect()
        }
        fn run(&self, dirs: &[&Path], cache: &mut ScanCache) -> Vec<Entry> {
            let probe = |p: &str| self.probe(p);
            let probes = Probes {
                is_vst2: &fake_vst2,
                probe_vst3: &probe,
                module: &fake_module,
            };
            let dirs: Vec<String> = dirs.iter().map(|d| d.to_string_lossy().into_owned()).collect();
            scan_with(&dirs, &probes, cache)
        }
        fn count(&self) -> usize {
            self.calls.lock().len()
        }
    }

    fn names(l: &[Entry]) -> Vec<(&str, bool)> {
        l.iter().map(|e| (e.name.as_str(), e.vst3)).collect()
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn order_nesting_and_filters() {
        let d = tmp_dir("order");
        let a = d.join("a");
        let b = d.join("b");
        touch(&a.join("zeta.so"), b"VST2");
        touch(&a.join("deep/er/Alpha.SO"), b"VST2");
        touch(&a.join("notvst.so"), b"ELF");
        touch(&a.join("readme.txt"), b"VST2");
        touch(&b.join("beta.so"), b"VST2");
        let bb = bundle(&b, "Bun", b"x");
        fs::write(bb.join("classes.txt"), "beta\nGamma\n").unwrap();
        // Something inside a bundle must not be walked into.
        touch(&bb.join("Contents/inner.so"), b"VST2");
        touch(&bb.join("Contents/Inner.vst3"), b"x");
        // A plain-file VST3 module, upper-case extension.
        touch(&a.join("Plain.VST3"), b"x");
        // A directory with the `so` extension is walked.
        touch(&a.join("dir.so/inside.so"), b"VST2");

        let f = Fake::new();
        let mut cache = ScanCache::new();
        let l = f.run(&[&a, &b, &d.join("missing")], &mut cache);
        assert_eq!(
            names(&l),
            vec![
                ("Alpha", false),
                ("beta", false),
                ("beta", true),
                ("Gamma", true),
                ("inside", false),
                ("zeta", false),
            ]
        );
        let alpha = &l[0];
        assert_eq!(alpha.path, a.join("deep/er/Alpha.SO").to_string_lossy());
        assert_eq!(alpha.cid, "");
        assert_eq!(l[2].path, bb.to_string_lossy());
        assert_eq!(l[2].cid, "CID-beta");
        assert_eq!(f.count(), 2);
        // The plain file gave nothing and is cached with an empty list; VST2 is never cached.
        assert_eq!(cache.len(), 2);
        let plain = cache.get(&*a.join("Plain.VST3").to_string_lossy()).unwrap();
        assert!(plain.2.is_empty());
        assert_eq!(plain.1, 1);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn symlink_loop_and_duplicates() {
        let d = tmp_dir("loop");
        let a = d.join("a");
        touch(&a.join("one.so"), b"VST2");
        std::os::unix::fs::symlink(&a, a.join("back")).unwrap();
        std::os::unix::fs::symlink(&d, a.join("up")).unwrap();
        let other = d.join("other");
        touch(&other.join("two.so"), b"VST2");
        let via = d.join("via");
        fs::create_dir_all(&via).unwrap();
        std::os::unix::fs::symlink(&other, via.join("link")).unwrap();
        let f = Fake::new();
        let mut cache = ScanCache::new();
        let l = f.run(&[&a, &a, &via], &mut cache);
        assert_eq!(names(&l), vec![("one", false), ("two", false)]);
        // `up` reaches `other` before `via` does.
        assert_eq!(l[1].path, a.join("up/other/two.so").to_string_lossy());
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_bundle_scan() {
        let d = tmp_dir("mac");
        let vst2 = d.join("subdir/Reverb.VST");
        touch(&vst2.join("Contents/MacOS/Reverb"), b"VST2");
        touch(&vst2.join("Contents/Nested.vst3/classes.txt"), b"Hidden");
        touch(&d.join("Broken.vst/Contents/Nested.vst3/classes.txt"), b"Hidden");
        touch(&d.join("NotNative.so"), b"VST2");
        touch(&d.join("Plain.vst3"), b"not a bundle");
        let vst3 = bundle(&d, "Compressor", b"x");
        touch(&vst3.join("classes.txt"), b"Compressor");
        std::os::unix::fs::symlink(&d, d.join("loop")).unwrap();
        let fake = Fake::new();
        let list = fake.run(&[&d, &d], &mut ScanCache::new());
        assert_eq!(names(&list), vec![("Compressor", true), ("Reverb", false)]);
        assert_eq!(list[1].path, vst2.to_string_lossy());
        assert_eq!(fake.count(), 1);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn cache_hits_misses_and_stale_keys() {
        let d = tmp_dir("cache");
        let b1 = bundle(&d, "One", b"1234");
        fs::write(b1.join("classes.txt"), "One").unwrap();
        let b2 = bundle(&d, "Two", b"12");
        fs::write(b2.join("classes.txt"), "Two").unwrap();
        let empty = bundle(&d, "Empty", b"0");
        let key = |p: &Path| p.to_string_lossy().into_owned();

        let mut cache = ScanCache::new();
        cache.insert("/gone/Old.vst3".into(), (5, 5, vec![]));
        let f = Fake::new();
        let first = f.run(&[&d], &mut cache);
        assert_eq!(f.count(), 3);
        assert_eq!(names(&first), vec![("One", true), ("Two", true)]);
        assert!(!cache.contains_key("/gone/Old.vst3"));
        assert_eq!(cache.len(), 3);
        assert_eq!(cache[&key(&empty)].2, vec![]);
        assert_eq!(cache[&key(&b1)].1, 4);
        assert!(cache[&key(&b1)].0 > 0);

        // Nothing changed: no probe at all, same result.
        let f = Fake::new();
        assert_eq!(f.run(&[&d], &mut cache), first);
        assert_eq!(f.count(), 0);

        // Size change on One; mtime change on Two (same size); Empty untouched.
        fs::write(fake_module(&b1), b"12345").unwrap();
        let m2 = fake_module(&b2);
        let t = fs::metadata(&m2).unwrap().modified().unwrap() + std::time::Duration::from_secs(7);
        fs::File::options()
            .write(true)
            .open(&m2)
            .unwrap()
            .set_modified(t)
            .unwrap();
        let f = Fake::new();
        f.run(&[&d], &mut cache);
        let mut calls = f.calls.lock().clone();
        calls.sort();
        assert_eq!(calls, vec![key(&b1), key(&b2)]);
        assert_eq!(cache[&key(&b1)].1, 5);

        // A cached (0, 0) stamp never hits: a bundle whose module is missing is probed each time.
        fs::remove_file(fake_module(&empty)).unwrap();
        let f = Fake::new();
        f.run(&[&d], &mut cache);
        assert_eq!(cache[&key(&empty)].0, 0);
        assert_eq!(cache[&key(&empty)].1, 0);
        let f = Fake::new();
        f.run(&[&d], &mut cache);
        assert_eq!(*f.calls.lock(), vec![key(&empty)]);

        // A folder that is gone removes its bundles from the cache.
        let f = Fake::new();
        f.run(&[&d.join("missing")], &mut cache);
        assert!(cache.is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    /// The real probes on the fixture plugins, plus broken and unreadable entries.
    #[test]
    #[cfg(target_os = "linux")]
    fn real_fixtures() {
        use std::os::unix::fs::PermissionsExt;
        let Some(fx) = fixtures() else { return };
        let zam = fx.join("zam-plugins/lib");
        let wolf = fx.join("wolf-shaper/lib/vst");
        let d = tmp_dir("real");
        let cache_file = d.join("cache/Bubbleton/scan_cache.json");
        let junk = d.join("junk");
        touch(&junk.join("broken.so"), b"just text");
        let broken = bundle(&junk, "Broken", b"not an ELF file");
        let locked = junk.join("locked");
        fs::create_dir_all(&locked).unwrap();
        fs::copy(wolf.join("wolf-shaper-vst.so"), locked.join("hidden.so")).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let locked_works = fs::read_dir(&locked).is_err();
        std::os::unix::fs::symlink(&junk, junk.join("cycle")).unwrap();
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let dirs = vec![
            s(&zam),
            // The same folder through its store path is not listed twice.
            s(&fs::canonicalize(&zam).unwrap()),
            s(&fx.join("dexed/lib/vst3")),
            s(&fx.join("dragonfly-reverb/lib/vst3")),
            s(&wolf),
            s(&d.join("missing")),
            s(&junk),
        ];

        let calls = Mutex::new(Vec::<String>::new());
        let probe = |p: &str| {
            calls.lock().push(p.to_string());
            super::super::vst3::probe(p)
        };
        let probes = Probes {
            is_vst2: &super::super::vst2::looks_like_vst2,
            probe_vst3: &probe,
            module: &super::super::vst3::module_path,
        };
        let l = scan_to(&dirs, &probes, &cache_file);

        let files = |dir: &Path, ext: &str| -> Vec<PathBuf> {
            let mut v: Vec<PathBuf> = fs::read_dir(dir)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == ext))
                .collect();
            v.sort();
            v
        };
        let vst2_files: Vec<PathBuf> = [files(&zam.join("vst"), "so"), files(&wolf, "so")].concat();
        let bundles: Vec<PathBuf> = [
            files(&zam.join("vst3"), "vst3"),
            files(&fx.join("dexed/lib/vst3"), "vst3"),
            files(&fx.join("dragonfly-reverb/lib/vst3"), "vst3"),
        ]
        .concat();
        assert_eq!(bundles.len(), 24);

        // Every VST2 file once, named by its stem, never loaded.
        let v2: Vec<&Entry> = l.iter().filter(|e| !e.vst3).collect();
        assert_eq!(v2.len(), vst2_files.len(), "{v2:#?}");
        for f in &vst2_files {
            let e = v2.iter().find(|e| e.path == s(f)).unwrap();
            assert_eq!(e.name, f.file_stem().unwrap().to_string_lossy());
            assert_eq!(e.cid, "");
        }
        // Every bundle probed once and listed with its classes; the broken one gives nothing.
        let mut probed = calls.lock().clone();
        probed.sort();
        let mut expect: Vec<String> = bundles.iter().map(|b| s(b)).chain([s(&broken)]).collect();
        expect.sort();
        assert_eq!(probed, expect);
        for b in &bundles {
            let es: Vec<&Entry> = l.iter().filter(|e| e.vst3 && e.path == s(b)).collect();
            assert!(!es.is_empty(), "no class in {b:?}");
            for e in es {
                assert!(!e.name.is_empty());
                assert_eq!(e.cid.len(), 32);
                assert!(e.cid.chars().all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c)));
            }
        }
        assert!(l.iter().all(|e| e.path != s(&broken)));
        assert!(l.iter().all(|e| !e.path.contains("/Contents/")));
        if locked_works {
            assert!(l.iter().all(|e| !e.path.ends_with("hidden.so")));
        }
        // Zam: each plugin twice (VST2 and VST3).
        for f in files(&zam.join("vst"), "so") {
            let stem = f.file_stem().unwrap().to_string_lossy().replace("-vst", "");
            let v3 = format!("/{stem}.vst3");
            assert_eq!(
                l.iter().filter(|e| e.vst3 && e.path.ends_with(&v3)).count(),
                1,
                "{stem}"
            );
        }
        let keys: Vec<String> = l.iter().map(|e| e.name.to_lowercase()).collect();
        assert!(keys.windows(2).all(|w| w[0] <= w[1]));

        // The cache holds every bundle, the broken one with no entry.
        let cache = persist::load_scan_cache_from(&cache_file);
        assert_eq!(cache.len(), bundles.len() + 1);
        assert_eq!(cache[&s(&broken)].2, vec![]);
        assert!(cache.values().all(|(m, z, _)| *m > 0 && *z > 0));

        // Second scan: nothing is loaded, same catalogue.
        calls.lock().clear();
        assert_eq!(scan_to(&dirs, &probes, &cache_file), l);
        assert!(calls.lock().is_empty(), "{:?}", calls.lock());

        // A changed key is probed again, alone.
        fs::write(fake_module(&broken), b"still not an ELF file").unwrap();
        assert_eq!(scan_to(&dirs, &probes, &cache_file), l);
        assert_eq!(*calls.lock(), vec![s(&broken)]);

        // Deleted plugins leave the catalogue and the cache.
        fs::remove_dir_all(&broken).unwrap();
        let only_dragonfly = vec![s(&fx.join("dragonfly-reverb/lib/vst3")), s(&junk)];
        calls.lock().clear();
        let l2 = scan_to(&only_dragonfly, &probes, &cache_file);
        assert!(calls.lock().is_empty());
        assert!(l2.iter().all(|e| e.vst3 && e.path.contains("Dragonfly")));
        let cache = persist::load_scan_cache_from(&cache_file);
        assert_eq!(cache.len(), 4);

        // The file round-trips through `persist`: equal value, and byte-identical for one key
        // (with several keys the order is hash-map order, as in the original).
        let first = d.join("one.json");
        let again = d.join("two.json");
        let one: ScanCache = cache.into_iter().take(1).collect();
        persist::save_scan_cache_to(&first, &one).unwrap();
        persist::save_scan_cache_to(&again, &persist::load_scan_cache_from(&first)).unwrap();
        assert_eq!(fs::read(&first).unwrap(), fs::read(&again).unwrap());

        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(&d);
    }

    fn mkfifo(p: &Path) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0, "mkfifo {}", p.display());
    }

    /// A fake probe command: `/bin/sh -c <script> sh <bundle>`.
    fn sh(script: &str, deadline: Duration) -> ProbeCommand {
        ProbeCommand {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into(), "sh".into()],
            deadline,
        }
    }

    const GOOD_CID: &str = "0123456789ABCDEF0123456789ABCDEF";

    #[test]
    fn answers_are_checked() {
        let good = format!("[{{\"name\":\"A b\",\"cid\":\"{GOOD_CID}\"}}]\n");
        let e = parse_answer(good.as_bytes(), "/x/B.vst3").unwrap();
        assert_eq!(
            e,
            vec![Entry {
                name: "A b".into(),
                path: "/x/B.vst3".into(),
                cid: GOOD_CID.into(),
                vst3: true
            }]
        );
        assert_eq!(parse_answer(b"[]\n", "/x").unwrap(), vec![]);
        for bad in [
            &b""[..],
            b"[]",
            b"hello\n",
            b"plugin says hi\n[]\n",
            b"[{\"name\":\"a\",\"cid\":\"0123\"}]\n",
            b"[{\"name\":\"a\",\"cid\":\"0123456789abcdef0123456789abcdef\"}]\n",
            b"[{\"name\":\"a\"}]\n",
            b"\xff\n",
        ] {
            assert!(parse_answer(bad, "/x").is_none(), "{:?}", String::from_utf8_lossy(bad));
        }
    }

    /// FIFOs named like plugins are skipped at once, by the walk (a `.vst3` FIFO) and before any
    /// probe (a bundle whose module is a FIFO), with the child probe and in-process alike.
    #[test]
    fn fifos_are_skipped() {
        let d = tmp_dir("fifo");
        let log = d.join("log");
        mkfifo(&d.join("plugins/x.vst3"));
        let pipe = d.join("plugins/Pipe.vst3");
        fs::create_dir_all(&pipe).unwrap();
        mkfifo(&fake_module(&pipe));
        mkfifo(&d.join("plugins/pipe.so"));
        let ok = bundle(&d.join("plugins"), "Good", b"x");
        let script = format!(
            "echo \"$1\" >> '{}'; echo '[{{\"name\":\"Good\",\"cid\":\"{GOOD_CID}\"}}]'",
            log.display()
        );
        let cmd = sh(&script, Duration::from_secs(10));
        let dirs = vec![d.join("plugins").to_string_lossy().into_owned()];
        let t0 = Instant::now();
        let l = scan_using(&dirs, Some(&cmd), &d.join("cache.json"));
        assert_eq!(l.len(), 1, "{l:?}");
        assert_eq!(l[0].path, ok.to_string_lossy());
        // One child only, for the good bundle.
        assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
        // The FIFO bundle is in the cache as a failed (empty) bundle; the FIFO file is not.
        let cache = persist::load_scan_cache_from(&d.join("cache.json"));
        assert_eq!(cache.len(), 2);
        assert!(cache[&*d.join("plugins/Pipe.vst3").to_string_lossy()].2.is_empty());
        // In-process: the module check refuses the FIFO instead of blocking in dlopen.
        fs::remove_file(d.join("cache.json")).unwrap();
        let l = scan_using(&dirs, None, &d.join("cache.json"));
        assert!(l.is_empty(), "{l:?}");
        assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
        let _ = fs::remove_dir_all(&d);
    }

    /// A process that is gone or a zombie.
    #[cfg(target_os = "linux")]
    fn gone(pid: &str) -> bool {
        let pid = pid.trim();
        assert!(!pid.is_empty());
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(5) {
            match fs::read_to_string(format!("/proc/{pid}/stat")) {
                Err(_) => return true,
                Ok(s) if s.rsplit(')').next().is_some_and(|r| r.trim_start().starts_with('Z')) => return true,
                Ok(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        false
    }

    /// Children that hang, crash, print rubbish or fail: each bundle reads as empty and is cached
    /// as failed, a hung child and what it forked are killed at the deadline, and the scan
    /// still returns the good bundles, in the usual order.
    #[test]
    #[cfg(target_os = "linux")]
    fn bad_children() {
        use std::os::fd::IntoRawFd;
        let d = tmp_dir("children");
        let p = d.join("plugins");
        let log = d.join("log");
        for stem in ["Hang", "Crash", "Rubbish", "Fail", "Zeta", "Fds", "Alpha"] {
            bundle(&p, stem, b"x");
        }
        let script = format!(
            r#"echo "$1" >> '{log}'
case "$1" in
*Hang.vst3) echo $$ > "$1/pid"; sleep 1000 & echo $! > "$1/gpid"; exec sleep 1000;;
*Crash.vst3) kill -SEGV $$;;
*Rubbish.vst3) echo hello;;
*Fail.vst3) echo '[]'; exit 3;;
*Fds.vst3)
  # Only stdin, stdout and stderr are inherited, and the environment is the cleaned one.
  for f in /proc/$$/fd/*; do n=${{f##*/}}; if [ "$n" -gt 2 ] && [ -e "$f" ]; then exit 4; fi; done
  if [ -n "${{PIPEWIRE_REMOTE+x}}${{DISPLAY+x}}" ] || [ -z "$HOME" ]; then exit 5; fi
  echo '[{{"name":"fds","cid":"{GOOD_CID}"}}]';;
*) n=${{1##*/}}; echo "[{{\"name\":\"${{n%.vst3}}\",\"cid\":\"{GOOD_CID}\"}}]";;
esac"#,
            log = log.display()
        );
        // An inherited descriptor without O_CLOEXEC must not reach the child.
        let leak = fs::File::open("/dev/null").unwrap().into_raw_fd();
        unsafe { libc::fcntl(leak, libc::F_SETFD, 0) };
        let cmd = sh(&script, Duration::from_millis(1500));
        let dirs = vec![p.to_string_lossy().into_owned()];
        let cache_file = d.join("cache.json");
        let t0 = Instant::now();
        let l = scan_using(&dirs, Some(&cmd), &cache_file);
        let took = t0.elapsed();
        unsafe { libc::close(leak) };
        let names: Vec<&str> = l.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["Alpha", "fds", "Zeta"]);
        assert!(
            took >= Duration::from_millis(1400) && took < Duration::from_secs(6),
            "{took:?}"
        );
        for pid in ["pid", "gpid"] {
            let text = fs::read_to_string(p.join("Hang.vst3").join(pid)).unwrap();
            assert!(gone(&text), "{pid} {text} still running");
        }
        let cache = persist::load_scan_cache_from(&cache_file);
        assert_eq!(cache.len(), 7);
        for stem in ["Hang", "Crash", "Rubbish", "Fail"] {
            assert!(
                cache[&*p.join(format!("{stem}.vst3")).to_string_lossy()].2.is_empty(),
                "{stem}"
            );
        }
        // Failed bundles are not probed again at the next start.
        fs::remove_file(&log).unwrap();
        assert_eq!(scan_using(&dirs, Some(&cmd), &cache_file), l);
        assert!(!log.exists());
        let _ = fs::remove_dir_all(&d);
    }

    /// A command that cannot be started falls back to the in-process probe.
    #[test]
    fn unstartable_command_probes_in_process() {
        let d = tmp_dir("nostart");
        let b = bundle(&d, "Broken", b"not an ELF file");
        let cmd = ProbeCommand {
            program: d.join("no-such-program"),
            args: vec![],
            deadline: PROBE_DEADLINE,
        };
        assert!(probe_in_child(&cmd, &b.to_string_lossy()).is_err());
        assert!(scan_using(&[d.to_string_lossy().into_owned()], Some(&cmd), &d.join("c.json")).is_empty());
        let _ = fs::remove_dir_all(&d);
    }
}
