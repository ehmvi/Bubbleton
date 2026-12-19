//! Native macOS Login Item for the main application (macOS 13 and later).
use objc2_service_management::{SMAppService, SMAppServiceStatus};
use std::path::Path;

/// Service Management needs an application bundle, which a bare development build lacks.
pub fn available() -> bool {
    static BUNDLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *BUNDLED.get_or_init(|| std::env::current_exe().is_ok_and(|exe| in_bundle(&exe)))
}

fn in_bundle(exe: &Path) -> bool {
    exe.parent().is_some_and(|p| p.ends_with("Contents/MacOS"))
        && exe
            .ancestors()
            .nth(3)
            .and_then(Path::extension)
            .is_some_and(|ext| ext == "app")
}

/// Whether the current user has allowed Bubbleton to launch at login.
pub fn enabled() -> bool {
    // SAFETY: Our minimum macOS version includes SMAppService. The returned service is retained for the query.
    available() && unsafe { SMAppService::mainAppService().status() == SMAppServiceStatus::Enabled }
}

/// Called by the Preferences checkbox. Only the user can restore a revoked approval.
pub fn set(on: bool) {
    if !available() {
        return;
    }
    // SAFETY: this runs in the main app on the UI thread, with a retained main app service.
    unsafe {
        let service = SMAppService::mainAppService();
        if on && service.status() == SMAppServiceStatus::RequiresApproval {
            SMAppService::openSystemSettingsLoginItems();
            return;
        }
        let result = if on {
            service.registerAndReturnError()
        } else {
            service.unregisterAndReturnError()
        };
        if let Err(error) = &result {
            eprintln!("bubbleton: cannot update Login Items: {error}");
        }
        // A signature that macOS will not register still allows manual setup in Settings.
        if result.is_err() || (on && service.status() == SMAppServiceStatus::RequiresApproval) {
            SMAppService::openSystemSettingsLoginItems();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_requires_an_app_bundle() {
        assert!(in_bundle(Path::new(
            "/Applications/Bubbleton.app/Contents/MacOS/Bubbleton"
        )));
        assert!(!in_bundle(Path::new("/tmp/target/debug/bubbleton")));
        assert!(!in_bundle(Path::new("/tmp/Contents/MacOS/Bubbleton")));
        assert!(!in_bundle(Path::new("/Applications/Bubbleton.app/Resources/Bubbleton")));
    }
}
