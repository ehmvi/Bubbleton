//! Tray icon (StatusNotifierItem via `ksni`). Spec: `app-shell` section 2.5.
//! Tooltip/title "Bubbleton"; left click shows the window; menu "Show Bubbleton", "Quit Bubbleton".
//!
//! The item lives as long as the process and follows the `org.kde.StatusNotifierWatcher`:
//! it registers when a watcher appears later or is restarted (ksni watches the name), and
//! `online` says whether a watcher holds the item right now, so the window is never hidden
//! with no icon to bring it back.
use ksni::blocking::TrayMethods;
use ksni::menu::StandardItem;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A watcher has accepted the item and has not gone away since.
static ONLINE: AtomicBool = AtomicBool::new(false);
/// When the watcher went away (None while online, or before the service started).
static OFFLINE_SINCE: Mutex<Option<Instant>> = Mutex::new(None);

/// True while a tray host shows the item.
pub fn online() -> bool {
    ONLINE.load(Ordering::SeqCst)
}

/// How long the watcher has been away, if it is (None while online, and when no tray service
/// ever ran).
pub fn offline_for() -> Option<Duration> {
    if online() {
        return None;
    }
    OFFLINE_SINCE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|t| t.elapsed())
}

fn set_online(on: bool) {
    let mut since = OFFLINE_SINCE.lock().unwrap_or_else(|e| e.into_inner());
    ONLINE.store(on, Ordering::SeqCst);
    *since = if on {
        None
    } else {
        Some(since.unwrap_or_else(Instant::now))
    };
    drop(since);
    super::wake();
}

struct BubbletonTray;

/// The icon in the SNI pixmap format: ARGB32, network byte order.
fn pixmap(size: u32) -> ksni::Icon {
    let rgba = super::icon::rgba(size);
    let mut data = Vec::with_capacity(rgba.len());
    for p in rgba.as_chunks::<4>().0 {
        data.extend_from_slice(&[p[3], p[0], p[1], p[2]]);
    }
    ksni::Icon {
        width: size as i32,
        height: size as i32,
        data,
    }
}

impl ksni::Tray for BubbletonTray {
    fn id(&self) -> String {
        "bubbleton".into()
    }

    fn title(&self) -> String {
        "Bubbleton".into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "Bubbleton".into(),
            ..Default::default()
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        // Several sizes so hosts need not scale the 32 px one.
        super::icon::SIZES.into_iter().map(pixmap).collect()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        super::request_show();
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        vec![
            StandardItem {
                label: "Show Bubbleton".into(),
                activate: Box::new(|_: &mut Self| super::request_show()),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Quit Bubbleton".into(),
                activate: Box::new(|_: &mut Self| super::request_quit()),
                ..Default::default()
            }
            .into(),
        ]
    }

    fn watcher_online(&self) {
        set_online(true);
    }

    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        set_online(false);
        // Keep the service: the item registers again when a watcher appears.
        true
    }
}

/// Starts the tray service on its own thread. Returns false if there is no session bus to
/// serve the item on; the program then runs without a tray. A missing watcher is not an error:
/// the item waits for one (see `online`).
pub fn start() -> bool {
    // The registration runs inside `spawn`; it calls `watcher_offline` if no watcher answers.
    set_online(true);
    match BubbletonTray.assume_sni_available(true).spawn() {
        Ok(handle) => {
            // The service lives as long as the process; the handle is only needed to update or
            // stop it, which we never do.
            std::mem::forget(handle);
            if !online() {
                eprintln!("bubbleton: no tray host yet (no StatusNotifierWatcher); waiting for one");
            }
            true
        }
        Err(e) => {
            ONLINE.store(false, Ordering::SeqCst);
            *OFFLINE_SINCE.lock().unwrap_or_else(|e| e.into_inner()) = None;
            eprintln!("bubbleton: no tray icon ({e})");
            false
        }
    }
}
