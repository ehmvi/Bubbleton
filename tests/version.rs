//! `bubbleton --version` answers in the terminal without starting the mixer.
use std::process::Command;

#[test]
fn version_flag_prints_the_version_and_exits() {
    // If the flag ever stops working the mixer starts: keep it away from the user's session.
    let home = std::env::temp_dir().join(format!("bubbleton-version-{}", std::process::id()));
    for flag in ["--version", "-V"] {
        let out = Command::new(env!("CARGO_BIN_EXE_bubbleton"))
            .arg(flag)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("BUBBLETON_INSTANCE", "version-test")
            .env("PIPEWIRE_REMOTE", "bubbleton-test-none")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .output()
            .unwrap();
        assert!(out.status.success(), "{flag}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            concat!("bubbleton ", env!("CARGO_PKG_VERSION"), "\n"),
            "{flag}"
        );
    }
    assert!(!home.exists(), "asking for the version wrote files");
}
