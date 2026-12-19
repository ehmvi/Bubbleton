//! XDG autostart entry. Spec: `app-shell` section 2.6, `linux-platform`
//! section 6.
use crate::paths;
use std::path::{Path, PathBuf};

/// XDG autostart entries can point directly at an executable.
pub fn available() -> bool {
    true
}

/// True if `~/.config/autostart/bubbleton.desktop` exists and is not marked `Hidden=true`.
pub fn enabled() -> bool {
    enabled_at(&paths::autostart_file())
}

/// Writes the entry (`Exec=<command> --tray`) or removes it. Errors are ignored.
pub fn set(on: bool) {
    set_at(&paths::autostart_file(), on);
}

fn enabled_at(path: &Path) -> bool {
    match std::fs::read_to_string(path) {
        Ok(text) => !text.lines().any(|l| {
            l.split_once('=')
                .is_some_and(|(k, v)| k.trim() == "Hidden" && v.trim() == "true")
        }),
        // Present but unreadable (or not UTF-8) still counts as present.
        Err(_) => path.exists(),
    }
}

fn set_at(path: &Path, on: bool) {
    if on {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, entry(&command()));
    } else {
        let _ = std::fs::remove_file(path);
    }
}

/// The desktop entry text for a given command (already quoted for `Exec`).
fn entry(command: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Bubbleton\nExec={command} --tray\nIcon=bubbleton\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

/// The `Exec` command of the entry, already quoted. See `choose_command`.
fn command() -> String {
    let exe = std::env::current_exe().unwrap_or_default();
    let candidates = profile_links();
    let this = |p: &Path| {
        let (a, b) = (std::fs::canonicalize(p), std::fs::canonicalize(&exe));
        a.is_ok() && a.ok() == b.ok()
    };
    choose_command(on_path("bubbleton").as_deref(), &exe, &candidates, is_executable, this)
}

/// Picks the command that starts this program at login, as an absolute path (the login
/// session's `PATH` need not be the one of the shell that started us, and another `bubbleton` may
/// come first there):
/// - the `bubbleton` found on `PATH` (`path_hit`, written as found, links not resolved, so a
///   profile link stays valid across updates), when `is_this` says it is this program;
/// - for a program under `/nix/store` (one build, which disappears after an update and garbage
///   collection), the first of the stable Nix profile links in `candidates` that `is_exec`
///   accepts; if none does, the store path itself (it works until the next update, and every
///   start rewrites the entry, so a later start repairs it);
/// - otherwise the absolute path of the running executable (also a development build's
///   `target/debug/bubbleton`: written as it is).
fn choose_command(
    path_hit: Option<&Path>,
    exe: &Path,
    candidates: &[PathBuf],
    is_exec: impl Fn(&Path) -> bool,
    is_this: impl Fn(&Path) -> bool,
) -> String {
    let chosen = if let Some(hit) = path_hit.filter(|h| h.is_absolute() && is_this(h)) {
        hit
    } else if exe.starts_with("/nix/store") {
        candidates.iter().find(|c| is_exec(c)).map_or(exe, |c| c.as_path())
    } else {
        exe
    };
    exec_quote(&chosen.to_string_lossy())
}

/// The profile links through which a Nix-installed `bubbleton` is reachable across updates, in
/// order of preference: system profile, per-user profile (NixOS `users.users.<name>.packages`
/// and home-manager), the classic user profile, the XDG user profile.
fn profile_links() -> Vec<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = env("HOME");
    let mut links = vec![PathBuf::from("/run/current-system/sw/bin/bubbleton")];
    if let Some(user) = env("USER") {
        links.push(Path::new("/etc/profiles/per-user").join(user).join("bin/bubbleton"));
    }
    if let Some(h) = &home {
        links.push(h.join(".nix-profile/bin/bubbleton"));
    }
    if let Some(state) = env("XDG_STATE_HOME").or_else(|| home.map(|h| h.join(".local/state"))) {
        links.push(state.join("nix/profile/bin/bubbleton"));
    }
    links
}

/// A regular file (after following links) with an execute bit.
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The first executable `name` in the absolute directories of `PATH`.
fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| is_executable(p))
}

/// Quotes an `Exec` argument per the Desktop Entry specification when it needs it: inside
/// double quotes `"`, `` ` ``, `$` and `\` take a backslash, then the string-value escape
/// doubles every backslash; `%` is always written `%%`.
fn exec_quote(arg: &str) -> String {
    const RESERVED: &[char] = &[
        ' ', '\t', '\n', '"', '\'', '\\', '>', '<', '~', '|', '&', ';', '$', '*', '?', '#', '(', ')', '`',
    ];
    let arg = arg.replace('%', "%%");
    if !arg.contains(RESERVED) {
        return arg;
    }
    let mut q = String::from("\"");
    for c in arg.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            q.push('\\');
        }
        q.push(c);
    }
    q.push('"');
    // String-value escapes: a control character must not end the line of the entry.
    q.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
        .replace('\r', "\\r")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file() -> PathBuf {
        std::env::temp_dir()
            .join(format!("bubbleton-autostart-test-{}", std::process::id()))
            .join("autostart")
            .join("bubbleton.desktop")
    }

    #[test]
    fn write_enable_remove() {
        let p = temp_file();
        let _ = std::fs::remove_file(&p);
        assert!(!enabled_at(&p));
        set_at(&p, true);
        assert!(enabled_at(&p));
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.starts_with("[Desktop Entry]\nType=Application\nName=Bubbleton\nExec="));
        assert!(text.contains(" --tray\nIcon=bubbleton\nX-GNOME-Autostart-enabled=true\n"));

        std::fs::write(&p, "[Desktop Entry]\nExec=bubbleton --tray\nHidden=true\n").unwrap();
        assert!(!enabled_at(&p));

        set_at(&p, false);
        assert!(!p.exists());
        assert!(!enabled_at(&p));
        let _ = std::fs::remove_dir_all(p.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn quoting() {
        assert_eq!(exec_quote("/usr/bin/bubbleton"), "/usr/bin/bubbleton");
        assert_eq!(exec_quote("/opt/My Apps/bubbleton"), "\"/opt/My Apps/bubbleton\"");
        assert_eq!(exec_quote("/a b/$x"), "\"/a b/\\\\$x\"");
        assert_eq!(exec_quote("/a%b"), "/a%%b");
        assert_eq!(entry("bubbleton").lines().nth(3), Some("Exec=bubbleton --tray"));
    }

    /// Reads one `Exec` argument back the way a desktop-entry launcher does: string-value
    /// unescape, then the double-quote rules, then `%%` -> `%`.
    fn exec_unquote(v: &str) -> String {
        let mut s = String::new();
        let mut it = v.chars();
        while let Some(c) = it.next() {
            if c == '\\' {
                match it.next() {
                    Some('s') => s.push(' '),
                    Some('n') => s.push('\n'),
                    Some('t') => s.push('\t'),
                    Some('r') => s.push('\r'),
                    Some(o) => s.push(o),
                    None => {}
                }
            } else {
                s.push(c);
            }
        }
        let arg = match s.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
            Some(inner) => {
                let mut out = String::new();
                let mut it = inner.chars();
                while let Some(c) = it.next() {
                    if c == '\\' {
                        out.extend(it.next());
                    } else {
                        out.push(c);
                    }
                }
                out
            }
            None => s,
        };
        arg.replace("%%", "%")
    }

    #[test]
    fn quoting_round_trips() {
        for p in [
            "/usr/bin/bubbleton",
            "/opt/My Apps/bubbleton",
            "/a\"b/bubbleton",
            "/a\\b/bubbleton",
            "/a$HOME/bubbleton",
            "/100% sure/bubbleton",
            "/x%y/bubbleton",
            "/it's/bubbleton",
            "/back`tick`/bubbleton",
            "/new\nline/tab\there",
            "/all \" ` $ \\ % ' ; & | * ? # ( ) < > ~/bubbleton",
        ] {
            let q = exec_quote(p);
            assert!(!q.contains('\n') && !q.contains('\t'), "{q:?}");
            assert_eq!(exec_unquote(&q), p, "quoted as {q:?}");
            if p.contains('%') {
                assert!(!q.replace("%%", "").contains('%'), "lone % in {q:?}");
            }
        }
        assert_eq!(exec_quote("/a\"b"), "\"/a\\\\\"b\"");
        assert_eq!(exec_quote("/a\\b"), "\"/a\\\\\\\\b\"");
        assert_eq!(exec_quote("/a b%"), "\"/a b%%\"");
    }

    #[test]
    fn command_choice() {
        let store = Path::new("/nix/store/abc-bubbleton-0.3.3/bin/bubbleton");
        let links: Vec<PathBuf> = [
            "/run/current-system/sw/bin/bubbleton",
            "/etc/profiles/per-user/me/bin/bubbleton",
            "/home/me/.nix-profile/bin/bubbleton",
            "/home/me/.local/state/nix/profile/bin/bubbleton",
        ]
        .map(PathBuf::from)
        .to_vec();
        let only = |ok: &'static [&'static str]| move |p: &Path| ok.iter().any(|o| Path::new(o) == p);
        let nothing = only(&[]);
        let profile = Path::new("/home/me/.nix-profile/bin/bubbleton");

        // On PATH and this program: the PATH hit as found (a link, not its store target).
        assert_eq!(
            choose_command(Some(profile), store, &links, nothing, |_| true),
            profile.to_str().unwrap()
        );
        // On PATH but another program: the rule for the running executable.
        assert_eq!(
            choose_command(
                Some(Path::new("/usr/bin/bubbleton")),
                store,
                &links,
                only(&["/run/current-system/sw/bin/bubbleton"]),
                |_| false
            ),
            "/run/current-system/sw/bin/bubbleton"
        );
        assert_eq!(
            choose_command(
                Some(Path::new("/usr/bin/bubbleton")),
                Path::new("/opt/r/bubbleton"),
                &links,
                nothing,
                |_| false
            ),
            "/opt/r/bubbleton"
        );
        // A relative PATH hit is never written.
        assert_eq!(
            choose_command(
                Some(Path::new("bin/bubbleton")),
                Path::new("/opt/r/bubbleton"),
                &links,
                nothing,
                |_| true
            ),
            "/opt/r/bubbleton"
        );
        // Store path: the first existing profile link, in order.
        assert_eq!(
            choose_command(
                None,
                store,
                &links,
                only(&["/home/me/.nix-profile/bin/bubbleton"]),
                |_| true
            ),
            "/home/me/.nix-profile/bin/bubbleton"
        );
        assert_eq!(
            choose_command(
                None,
                store,
                &links,
                only(&[
                    "/home/me/.local/state/nix/profile/bin/bubbleton",
                    "/etc/profiles/per-user/me/bin/bubbleton"
                ]),
                |_| true
            ),
            "/etc/profiles/per-user/me/bin/bubbleton"
        );
        // No profile link: the store path is kept.
        assert_eq!(
            choose_command(None, store, &links, nothing, |_| true),
            store.to_str().unwrap()
        );
        // Not a store path: the executable itself, quoted; profile links are not looked at.
        assert_eq!(
            choose_command(None, Path::new("/opt/My Apps/bubbleton"), &links, |_| true, |_| true),
            "\"/opt/My Apps/bubbleton\""
        );
        // A development build is written as it is.
        assert_eq!(
            choose_command(
                None,
                Path::new("/src/r/target/debug/bubbleton"),
                &links,
                |_| true,
                |_| true
            ),
            "/src/r/target/debug/bubbleton"
        );
        // A path that needs quoting is quoted; a newline cannot break the entry's line.
        let odd = vec![PathBuf::from("/home/a b/.nix-profile/bin/bubbleton")];
        assert_eq!(
            choose_command(None, store, &odd, |_| true, |_| true),
            "\"/home/a b/.nix-profile/bin/bubbleton\""
        );
        let nl = choose_command(None, Path::new("/opt/a\nb/bubbleton"), &links, nothing, |_| true);
        assert_eq!(nl, "\"/opt/a\\nb/bubbleton\"");
        assert_eq!(entry(&nl).lines().nth(3), Some("Exec=\"/opt/a\\nb/bubbleton\" --tray"));
    }
}
