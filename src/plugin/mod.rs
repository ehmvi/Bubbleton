//! Plugin hosting. One plugin thread (`host_thread`) makes every non-realtime
//! plugin call: loading, initialising, state, editors, timers, unloading. The audio thread
//! only calls the plugins' process functions.
#[cfg(target_os = "macos")]
mod bundle;
pub mod clap;
mod clap_abi;
mod clap_host;
#[cfg_attr(target_os = "macos", path = "editor_macos.rs")]
pub mod editor;
#[cfg_attr(target_os = "macos", path = "host_thread_macos.rs")]
pub mod host_thread;
#[cfg(target_os = "linux")]
pub mod isolated;
pub mod scan;
pub mod vst2;
pub mod vst2_abi;
pub mod vst3;
pub mod vst3_host;

/// Takes the mark that a plugin of this process reported an edit.
#[cfg(target_os = "linux")]
fn take_edited() -> bool {
    use std::sync::atomic::Ordering::Acquire;
    [&vst2::PLUGIN_EDITED, &vst3::PLUGIN_EDITED, &clap::PLUGIN_EDITED]
        .map(|edited| edited.swap(false, Acquire))
        .contains(&true)
}
