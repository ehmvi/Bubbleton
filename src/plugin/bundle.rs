//! Native macOS VST2 and VST3 bundles.
use core_foundation::base::TCFType;
use core_foundation::bundle::{CFBundle, CFBundlePreflightExecutable};
use core_foundation::url::CFURL;
use std::path::{Path, PathBuf};

pub(super) fn open(path: &Path) -> Option<CFBundle> {
    if !path.is_dir() {
        return None;
    }
    CFBundle::new(CFURL::from_path(path, true)?)
}

/// Resolve CFBundleExecutable, which may differ from the bundle's filename. Discovery
/// and loading must agree on which executable's timestamp invalidates the scan cache.
pub fn module_path(path: &Path) -> PathBuf {
    open(path)
        .and_then(|b| b.executable_url())
        .and_then(|url| url.to_path())
        .unwrap_or_else(|| path.join("Contents/MacOS").join(path.file_stem().unwrap_or_default()))
}

/// Reject incompatible architectures and broken bundles without running plugin code.
/// The actual VST2 entry point is checked when the plugin is loaded.
pub(super) fn preflight(path: &Path) -> bool {
    if !module_path(path).is_file() {
        return false;
    }
    open(path).is_some_and(|bundle| {
        // SAFETY: the bundle lives through the call and the error output is optional.
        unsafe { CFBundlePreflightExecutable(bundle.as_concrete_TypeRef(), std::ptr::null_mut()) != 0 }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn resolves_executable_in_renamed_bundle() {
        let path = std::env::temp_dir().join(format!("Renamed-{}.vst3", std::process::id()));
        let contents = path.join("Contents");
        fs::create_dir_all(contents.join("MacOS")).unwrap();
        fs::write(
            contents.join("Info.plist"),
            b"<plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>Effect</string></dict></plist>",
        )
        .unwrap();
        let executable = contents.join("MacOS/Effect");
        fs::write(&executable, b"not a plugin").unwrap();
        assert_eq!(
            module_path(&path).canonicalize().unwrap(),
            executable.canonicalize().unwrap()
        );
        assert!(!preflight(&path));
        fs::remove_dir_all(path).unwrap();
    }
}
