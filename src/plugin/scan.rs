//! Scan VST2 candidates without loading them. VST3 and CLAP modules
//! share a bounded-lifetime probe child. A crash or timeout loses only
//! the current module, and the next scan retries all failures.
use crate::model::Entry;
use crate::persist::{self, ScanCache};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{BufRead, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Hidden first argument: `bubbleton --probe-vst3 <bundle>` probes one bundle and exits. Handled
/// at the very top of `main`, before anything of the app starts.
pub const PROBE_ARG: &str = "--probe-vst3";

/// Multi-module probe protocol, one request and one reply per line.
pub const SCAN_ARG: &str = "--scan-modules";
/// Per-module deadline, independent of previous modules in this child.
pub const PROBE_DEADLINE: Duration = Duration::from_secs(60);
const MODULES_PER_CHILD: usize = 40;

/// Largest answer read from a probe child; more is bad output.
const MAX_ANSWER: usize = 1 << 20;

/// Probe executable and arguments. Only --scan-modules uses the streaming protocol.
#[derive(Clone, Debug)]
pub struct ProbeCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub deadline: Duration,
}

impl ProbeCommand {
    /// Re-enter this program in multi-module child mode.
    pub fn this_program() -> Option<ProbeCommand> {
        let program = std::env::current_exe()
            .ok()
            .or_else(|| std::env::args_os().next().filter(|a| !a.is_empty()).map(PathBuf::from))?;
        Some(ProbeCommand {
            program,
            args: vec![SCAN_ARG.into()],
            deadline: PROBE_DEADLINE,
        })
    }
}

/// Catalogue and failed module paths in scan order.
#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub entries: Vec<Entry>,
    pub failed: Vec<String>,
}

impl Report {
    /// Status bar text after replacing the catalogue.
    pub fn status(&self) -> String {
        let mut status = format!("Found {} plugins", self.entries.len());
        if !self.failed.is_empty() {
            status.push_str(". Could not open: ");
            status.push_str(&self.failed.join(", "));
        }
        status
    }
}

/// Blocking scan for the worker. Never load a third-party module in the
/// application, even when the probe executable cannot be started.
pub fn scan(dirs: &[String]) -> Report {
    scan_report(
        dirs,
        ProbeCommand::this_program().as_ref(),
        &crate::paths::scan_cache_file(),
    )
}

/// Scan with an explicit command and cache. No command means that uncached
/// modules fail closed.
pub fn scan_report(dirs: &[String], cmd: Option<&ProbeCommand>, cache_file: &Path) -> Report {
    let mut child = None;
    let mut probe = |path: &str| {
        let Some(cmd) = cmd else { return vec![] };
        if !module_path(Path::new(path)).is_file() {
            return vec![];
        }
        if cmd.args.last().is_some_and(|arg| arg == SCAN_ARG) {
            probe_next(&mut child, cmd, path)
        } else {
            probe_in_child(cmd, path).unwrap_or_default()
        }
    };
    scan_to(
        dirs,
        &mut Probes {
            is_vst2: &super::vst2::looks_like_vst2,
            probe: &mut probe,
            module: &module_path,
        },
        cache_file,
    )
}

/// Catalogue-only helper. An explicit None selects in-process enumeration
/// for comparison tests with trusted fixtures.
pub fn scan_using(dirs: &[String], probe: Option<&ProbeCommand>, cache_file: &Path) -> Vec<Entry> {
    if probe.is_some() {
        return scan_report(dirs, probe, cache_file).entries;
    }
    scan_to(
        dirs,
        &mut Probes {
            is_vst2: &super::vst2::looks_like_vst2,
            probe: &mut enumerate,
            module: &module_path,
        },
        cache_file,
    )
    .entries
}

fn module_path(path: &Path) -> PathBuf {
    #[cfg(target_os = "linux")]
    if crate::device::is_clap_path(&path.to_string_lossy()) {
        return path.to_owned();
    }
    super::vst3::module_path(path)
}

fn enumerate(path: &str) -> Vec<Entry> {
    if crate::device::is_clap_path(path) {
        super::clap::probe(path)
    } else {
        super::vst3::probe(path)
    }
}

fn scan_to(dirs: &[String], probes: &mut Probes, cache_file: &Path) -> Report {
    let mut cache = persist::load_scan_cache_from(cache_file);
    let report = scan_with(dirs, probes, &mut cache);
    let _ = persist::save_scan_cache_to(cache_file, &cache);
    report
}

struct Probes<'a> {
    is_vst2: &'a dyn Fn(&Path) -> bool,
    probe: &'a mut dyn FnMut(&str) -> Vec<Entry>,
    module: &'a dyn Fn(&Path) -> PathBuf,
}

fn scan_with(dirs: &[String], probes: &mut Probes, cache: &mut ScanCache) -> Report {
    let mut walk = Walk {
        vst2: Vec::new(),
        modules: Vec::new(),
        visited: HashSet::new(),
    };
    for d in dirs {
        walk.dir(Path::new(d), probes);
    }
    let mut old = std::mem::take(cache);
    let mut report = Report {
        entries: walk.vst2,
        failed: vec![],
    };
    for path in walk.modules {
        // Plugin paths are text in the session and in the probe protocol. A
        // name that is not UTF-8 cannot be opened under its lossy spelling.
        let Some(key) = path.to_str().map(str::to_owned) else {
            report
                .failed
                .push(format!("{} (the name is not valid UTF-8)", path.display()));
            continue;
        };
        let stamp = stamp(&(probes.module)(&path));
        let entries = match old.remove(&key) {
            Some((m, s, entries)) if stamp != (0, 0) && (m, s) == stamp && !entries.is_empty() => entries,
            _ => (probes.probe)(&key),
        };
        if entries.is_empty() {
            report.failed.push(key);
        } else {
            report.entries.extend(entries.iter().cloned());
            cache.insert(key, (stamp.0, stamp.1, entries));
        }
    }
    report.entries.sort_by_cached_key(|e| e.name.to_lowercase());
    report
}

struct Walk {
    vst2: Vec<Entry>,
    modules: Vec<PathBuf>,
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
                Some("vst3") if meta.is_dir() || (cfg!(target_os = "linux") && meta.is_file()) => {
                    self.modules.push(path)
                }
                Some("clap")
                    if cfg!(target_os = "macos") && meta.is_dir() || cfg!(target_os = "linux") && meta.is_file() =>
                {
                    self.modules.push(path)
                }
                Some("vst3" | "clap") => {}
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

fn spawn(cmd: &ProbeCommand, bundle: Option<&str>) -> std::io::Result<Child> {
    let mut c = Command::new(&cmd.program);
    c.args(&cmd.args);
    if let Some(path) = bundle {
        c.arg(path).stdin(Stdio::null());
    } else {
        c.stdin(Stdio::piped());
    }
    c.env_clear();
    for (k, v) in std::env::vars_os() {
        let k_str = k.to_string_lossy();
        if KEPT_ENV.contains(&&*k_str) || k_str.starts_with("LC_") {
            c.env(&k, &v);
        }
    }
    c.stdout(Stdio::piped()).stderr(Stdio::null());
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
    c.spawn()
}

struct ProbeChild {
    child: Child,
    remaining: usize,
}

impl Drop for ProbeChild {
    fn drop(&mut self) {
        // Kill descendants too, before wait can release the process group id.
        unsafe { libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL) };
        let _ = self.child.wait();
    }
}

impl ProbeChild {
    fn request(&mut self, path: &str, deadline: Duration) -> Option<Vec<Entry>> {
        self.remaining -= 1;
        let end = Instant::now() + deadline;
        writeln!(self.child.stdin.as_mut()?, "{path}").ok()?;
        let answer = read_until(self.child.stdout.as_mut()?, end, true)?;
        let entries = serde_json::from_slice::<Option<Vec<Entry>>>(&answer)
            .ok()?
            .unwrap_or_default();
        let clap = crate::device::is_clap_path(path);
        if entries
            .iter()
            .any(|e| e.path != path || e.vst3 == clap || (!clap && !good_cid(&e.cid)))
        {
            return None;
        }
        Some(entries)
    }
}

fn probe_next(slot: &mut Option<ProbeChild>, cmd: &ProbeCommand, path: &str) -> Vec<Entry> {
    if path.contains(['\n', '\r']) {
        return vec![];
    }
    if slot.is_none() {
        let Ok(child) = spawn(cmd, None) else { return vec![] };
        *slot = Some(ProbeChild {
            child,
            remaining: MODULES_PER_CHILD,
        });
    }
    let Some(child) = slot else { return vec![] };
    let answer = child.request(path, cmd.deadline);
    if answer.is_none() || child.remaining == 0 {
        *slot = None;
    }
    answer.unwrap_or_default()
}

/// Compatibility with one-shot probe commands.
fn probe_in_child(cmd: &ProbeCommand, bundle: &str) -> std::io::Result<Vec<Entry>> {
    let mut child = spawn(cmd, Some(bundle))?;
    let end = Instant::now() + cmd.deadline;
    let pid = child.id() as libc::pid_t;
    let answer = child.stdout.as_mut().and_then(|out| read_until(out, end, false));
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

/// Poll to a fixed deadline without a reader thread left behind after a crash.
fn read_until(out: &mut std::process::ChildStdout, end: Instant, one_line: bool) -> Option<Vec<u8>> {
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
            Ok(0) => return (!one_line).then_some(buf),
            Ok(n) if buf.len() + n <= MAX_ANSWER => {
                buf.extend_from_slice(&chunk[..n]);
                if one_line && chunk[..n].contains(&b'\n') {
                    return buf.ends_with(b"\n").then_some(buf);
                }
            }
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

fn good_cid(c: &str) -> bool {
    c.len() == 32 && c.bytes().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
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
    let vst3 = !crate::device::is_clap_path(bundle);
    if vst3 && !classes.iter().all(|c| good_cid(&c.cid)) {
        return None;
    }
    Some(
        classes
            .into_iter()
            .map(|c| Entry {
                name: c.name,
                path: bundle.to_string(),
                cid: c.cid,
                vst3,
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
    let mut out = answer_pipe();
    let classes: Vec<Class> = enumerate(&bundle.to_string_lossy())
        .into_iter()
        .map(|e| Class {
            name: e.name,
            cid: e.cid,
        })
        .collect();
    let mut line = serde_json::to_string(&classes).unwrap_or_else(|_| "[]".into());
    line.push('\n');
    let code = if out.write_all(line.as_bytes()).is_ok() { 0 } else { 1 };
    // SAFETY: ends the process at once, on purpose (see above).
    unsafe { libc::_exit(code) }
}

// Keep protocol replies separate from anything plugins write to stdout.
fn answer_pipe() -> std::fs::File {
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
    // SAFETY: answer_fd is ours and used only here.
    unsafe { std::fs::File::from_raw_fd(answer_fd) }
}

/// Multi-module child. Exit without running arbitrary plugin destructors.
pub fn scan_child_main() -> ! {
    let mut out = answer_pipe();
    for path in std::io::stdin().lock().lines().map_while(Result::ok) {
        let entries = enumerate(&path);
        let reply = (!entries.is_empty()).then_some(entries);
        if serde_json::to_writer(&mut out, &reply).is_err() || out.write_all(b"\n").is_err() || out.flush().is_err() {
            break;
        }
    }
    unsafe { libc::_exit(0) }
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
            let mut probe = |p: &str| self.probe(p);
            let mut probes = Probes {
                is_vst2: &fake_vst2,
                probe: &mut probe,
                module: &fake_module,
            };
            let dirs: Vec<String> = dirs.iter().map(|d| d.to_string_lossy().into_owned()).collect();
            scan_with(&dirs, &mut probes, cache).entries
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
        // Neither the failed plain module nor VST2 entries are cached.
        assert_eq!(cache.len(), 1);
        assert!(cache.contains_key(&*bb.to_string_lossy()));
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
    #[cfg(target_os = "linux")]
    fn non_utf8_paths_are_reported_not_probed() {
        use std::os::unix::ffi::OsStrExt;
        let d = tmp_dir("utf8");
        let bad = d.join(std::ffi::OsStr::from_bytes(b"Bad\xff"));
        fs::create_dir_all(&bad).unwrap();
        let one = bundle(&bad, "One", b"1234");
        fs::write(one.join("classes.txt"), "One").unwrap();
        let f = Fake::new();
        let mut probe = |p: &str| f.probe(p);
        let mut probes = Probes {
            is_vst2: &fake_vst2,
            probe: &mut probe,
            module: &fake_module,
        };
        let mut cache = ScanCache::new();
        let report = scan_with(&[d.to_string_lossy().into_owned()], &mut probes, &mut cache);
        assert_eq!(f.count(), 0);
        assert!(cache.is_empty());
        assert_eq!(
            report.status(),
            format!(
                "Found 0 plugins. Could not open: {} (the name is not valid UTF-8)",
                one.display()
            )
        );
        let _ = fs::remove_dir_all(&d);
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
        assert_eq!(cache.len(), 2);
        assert!(!cache.contains_key(&key(&empty)));
        assert_eq!(cache[&key(&b1)].1, 4);
        assert!(cache[&key(&b1)].0 > 0);

        // Even a matching legacy stamp cannot make an empty result a hit.
        let (m, size) = stamp(&fake_module(&empty));
        cache.insert(key(&empty), (m, size, vec![]));
        let f = Fake::new();
        assert_eq!(f.run(&[&d], &mut cache), first);
        assert_eq!(*f.calls.lock(), vec![key(&empty)]);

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
        assert_eq!(calls, vec![key(&empty), key(&b1), key(&b2)]);
        assert_eq!(cache[&key(&b1)].1, 5);

        // A cached (0, 0) stamp never hits: a bundle whose module is missing is probed each time.
        fs::remove_file(fake_module(&empty)).unwrap();
        let f = Fake::new();
        f.run(&[&d], &mut cache);
        assert!(!cache.contains_key(&key(&empty)));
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
        let mut probe = |p: &str| {
            calls.lock().push(p.to_string());
            if crate::device::is_clap_path(p) {
                super::super::clap::probe(p)
            } else {
                super::super::vst3::probe(p)
            }
        };
        let mut probes = Probes {
            is_vst2: &super::super::vst2::looks_like_vst2,
            probe: &mut probe,
            module: &super::super::vst3::module_path,
        };
        let l = scan_to(&dirs, &mut probes, &cache_file).entries;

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
        let clap_files = files(&zam.join("clap"), "clap");
        assert_eq!(clap_files.len(), 19);

        // Every VST2 file once, named by its stem, never loaded.
        let is_clap = |e: &Entry| crate::device::is_clap_path(&e.path);
        let v2: Vec<&Entry> = l.iter().filter(|e| !e.vst3 && !is_clap(e)).collect();
        assert_eq!(v2.len(), vst2_files.len(), "{v2:#?}");
        for f in &vst2_files {
            let e = v2.iter().find(|e| e.path == s(f)).unwrap();
            assert_eq!(e.name, f.file_stem().unwrap().to_string_lossy());
            assert_eq!(e.cid, "");
        }
        // Every bundle probed once and listed with its classes; the broken one gives nothing.
        let mut probed = calls.lock().clone();
        probed.sort();
        let mut expect: Vec<String> = bundles
            .iter()
            .chain(&clap_files)
            .map(|b| s(b))
            .chain([s(&broken)])
            .collect();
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
        // Every CLAP file probed once and listed with a named plugin and its descriptor id.
        for f in &clap_files {
            let es: Vec<&Entry> = l.iter().filter(|e| e.path == s(f)).collect();
            assert!(!es.is_empty(), "no plugin in {f:?}");
            assert!(es.iter().all(|e| !e.vst3 && !e.name.is_empty() && !e.cid.is_empty()));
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

        // The cache holds only successful probes.
        let cache = persist::load_scan_cache_from(&cache_file);
        assert_eq!(cache.len(), bundles.len() + clap_files.len());
        assert!(!cache.contains_key(&s(&broken)));
        assert!(cache.values().all(|(m, z, _)| *m > 0 && *z > 0));

        // Second scan retries just the failed module.
        calls.lock().clear();
        assert_eq!(scan_to(&dirs, &mut probes, &cache_file).entries, l);
        assert_eq!(*calls.lock(), vec![s(&broken)]);
        calls.lock().clear();

        // A changed key is probed again, alone.
        fs::write(fake_module(&broken), b"still not an ELF file").unwrap();
        assert_eq!(scan_to(&dirs, &mut probes, &cache_file).entries, l);
        assert_eq!(*calls.lock(), vec![s(&broken)]);

        // Deleted plugins leave the catalogue and the cache.
        fs::remove_dir_all(&broken).unwrap();
        let only_dragonfly = vec![s(&fx.join("dragonfly-reverb/lib/vst3")), s(&junk)];
        calls.lock().clear();
        let l2 = scan_to(&only_dragonfly, &mut probes, &cache_file).entries;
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
        // Neither FIFO is cached.
        let cache = persist::load_scan_cache_from(&d.join("cache.json"));
        assert_eq!(cache.len(), 1);
        assert!(cache.contains_key(&*ok.to_string_lossy()));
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

    /// Children that hang, crash, print rubbish or fail: each failed bundle is retried,
    /// a hung child and what it forked are killed at the deadline, and the scan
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
        assert_eq!(cache.len(), 3);
        for stem in ["Hang", "Crash", "Rubbish", "Fail"] {
            assert!(
                !cache.contains_key(&*p.join(format!("{stem}.vst3")).to_string_lossy()),
                "{stem}"
            );
        }
        // Only the four failures are retried.
        fs::remove_file(&log).unwrap();
        assert_eq!(scan_using(&dirs, Some(&cmd), &cache_file), l);
        assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 4);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn child_recycled_after_forty_requests_and_after_timeout() {
        assert_eq!(PROBE_DEADLINE, Duration::from_secs(60));
        let dir = tmp_dir("recycle");
        let log = dir.join("children");
        let mut cmd = sh(
            &format!(
                r#"
            echo started >> '{}'
            while IFS= read -r path; do
                case "$path" in
                    hang) exec sleep 60 ;;
                    *) echo ' null' ;;
                esac
            done"#,
                log.display()
            ),
            Duration::from_secs(2),
        );
        cmd.args.push(SCAN_ARG.into());
        let mut slot = None;
        for _ in 0..40 {
            assert!(probe_next(&mut slot, &cmd, "empty").is_empty());
        }
        assert!(slot.is_none());
        assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
        cmd.deadline = Duration::from_millis(300);
        let start = Instant::now();
        assert!(probe_next(&mut slot, &cmd, "hang").is_empty());
        assert!(start.elapsed() >= Duration::from_millis(285));
        assert!(slot.is_none());
        cmd.deadline = Duration::from_secs(2);
        probe_next(&mut slot, &cmd, "next");
        assert!(slot.is_some());
        assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 3);
        drop(slot);
        fs::remove_dir_all(dir).unwrap();
    }

    /// A command that cannot be started reports failure without loading code.
    #[test]
    fn unstartable_command_reports_failure() {
        let d = tmp_dir("nostart");
        let b = bundle(&d, "Broken", b"not an ELF file");
        let cmd = ProbeCommand {
            program: d.join("no-such-program"),
            args: vec![],
            deadline: PROBE_DEADLINE,
        };
        assert!(probe_in_child(&cmd, &b.to_string_lossy()).is_err());
        let report = scan_report(&[d.to_string_lossy().into_owned()], Some(&cmd), &d.join("c.json"));
        assert_eq!(
            report.status(),
            format!("Found 0 plugins. Could not open: {}", b.display())
        );
        let _ = fs::remove_dir_all(&d);
    }
}
