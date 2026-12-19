//! Files and folders. Spec: `data-model` section 2.1 and `linux-platform`
//! section 7. Every function only builds a path; nothing is created here.
use std::path::PathBuf;

/// The home folder: `$HOME`, else the account's home folder from the user database, else
/// the current directory.
fn home() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(h) if !h.is_empty() => PathBuf::from(h),
        _ => passwd_home().unwrap_or_else(|| PathBuf::from(".")),
    }
}

/// The home folder the user database gives for this process's user.
fn passwd_home() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0u8; 16384];
    // SAFETY: `pw` and `buf` live for the whole call and `buf`'s length is passed with it;
    // getpwuid_r writes only into them and sets `res` to null or to `&pw`. The string read
    // afterwards points into `buf`, which is still alive, and is NUL-terminated by libc.
    unsafe {
        let mut pw: libc::passwd = std::mem::zeroed();
        let mut res: *mut libc::passwd = std::ptr::null_mut();
        let rc = libc::getpwuid_r(libc::getuid(), &mut pw, buf.as_mut_ptr().cast(), buf.len(), &mut res);
        if rc != 0 || res.is_null() || pw.pw_dir.is_null() {
            return None;
        }
        let dir = std::ffi::CStr::from_ptr(pw.pw_dir).to_bytes();
        (!dir.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(dir)))
    }
}

/// An XDG base variable, or `$HOME/<fallback>`. Relative values are ignored, as the XDG base
/// directory specification requires.
fn xdg(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var).map(PathBuf::from) {
        Some(p) if p.is_absolute() => p,
        _ => home().join(fallback),
    }
}

/// An explicit XDG override also works for isolated runs on macOS.
fn config_home() -> PathBuf {
    let default = if cfg!(target_os = "macos") {
        "Library/Application Support"
    } else {
        ".config"
    };
    xdg("XDG_CONFIG_HOME", default)
}

/// Bubbleton settings under the platform configuration directory.
pub fn config_dir() -> PathBuf {
    // Built by hand: `directories::ProjectDirs` would lower-case the name to `bubbleton`.
    config_home().join("Bubbleton")
}

pub fn session_file() -> PathBuf {
    config_dir().join("session.json")
}

pub fn theme_file() -> PathBuf {
    config_dir().join("theme.json")
}

/// Plugin catalogue under the platform cache directory.
pub fn scan_cache_file() -> PathBuf {
    let default = if cfg!(target_os = "macos") {
        "Library/Caches"
    } else {
        ".cache"
    };
    xdg("XDG_CACHE_HOME", default).join("Bubbleton").join("scan_cache.json")
}

/// The user's Documents folder: XDG user dir `DOCUMENTS` when configured, else `$HOME/Documents`.
#[cfg(target_os = "linux")]
pub fn documents_dir() -> PathBuf {
    // `directories` returns None when user-dirs.dirs has no DOCUMENTS entry.
    directories::UserDirs::new()
        .and_then(|u| u.document_dir().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| home().join("Documents"))
}

/// User documents, including when HOME has been redirected for isolated tests.
#[cfg(target_os = "macos")]
pub fn documents_dir() -> PathBuf {
    home().join("Documents")
}

/// `<Documents>/Bubbleton/Presets`.
pub fn presets_dir() -> PathBuf {
    documents_dir().join("Bubbleton").join("Presets")
}

/// Saved racks in the user's Documents folder.
pub fn racks_dir() -> PathBuf {
    documents_dir().join("Bubbleton").join("Racks")
}

/// Imported themes in the user's Documents folder.
pub fn themes_dir() -> PathBuf {
    documents_dir().join("Bubbleton").join("Themes")
}

/// `<Documents>/Bubbleton/Impulse Responses`.
pub fn ir_dir() -> PathBuf {
    documents_dir().join("Bubbleton").join("Impulse Responses")
}

/// `$XDG_CONFIG_HOME/autostart/bubbleton.desktop`.
#[cfg(target_os = "linux")]
pub fn autostart_file() -> PathBuf {
    config_home().join("autostart").join("bubbleton.desktop")
}
