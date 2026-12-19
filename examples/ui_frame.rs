//! Harness for a whole UI frame (`ui::frame::frame`) on a blank app (no audio) made from a
//! session file. Run it under a private X server only (`DISPLAY=:NN`, `WAYLAND_DISPLAY` unset).
//! Argument: path of a session JSON (default: the default session). Environment: `SAVE=1`
//! opens the Save Preset dialog, `WHATS_NEW=1` the What's new window, `MAP_MODE=1` Map Mode,
//! `STATUS=...` sets the status text.
use bubbleton::model::Session;
use bubbleton::ui::{App, dialogs, frame, style};
use eframe::egui;

struct Harness {
    app: App,
}

impl eframe::App for Harness {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        frame::frame(&mut self.app, ui);
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
    }
}

fn main() -> eframe::Result {
    let sess = match std::env::args().nth(1) {
        Some(p) => bubbleton::persist::load_session_from(std::path::Path::new(&p)).0,
        None => Session::default(),
    };
    let mut app = App::blank(sess);
    app.map_mode = std::env::var("MAP_MODE").is_ok();
    app.whats_new = std::env::var("WHATS_NEW").is_ok();
    app.status = std::env::var("STATUS").unwrap_or_default();
    if std::env::var("SAVE").is_ok() {
        dialogs::open_save(&mut app);
    }
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Bubbleton")
            .with_inner_size([1100.0, 760.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Bubbleton",
        opts,
        Box::new(|cc| {
            style::apply(&cc.egui_ctx);
            Ok(Box::new(Harness { app }))
        }),
    )
}
