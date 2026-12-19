//! Harness for the mixer: a blank app (no audio) made from a preset or session file, drawn by
//! `mixer::show` alone in a 28..620 band as in the original window. Run it under a private X
//! server only (`DISPLAY=:NN`, `WAYLAND_DISPLAY` unset). Argument: path of a preset or
//! session JSON (default: the default session).
use bubbleton::model::Session;
use bubbleton::ui::{App, mixer, strip, style};
use eframe::egui;

struct Harness {
    app: App,
}

impl eframe::App for Harness {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let bg = style::col(style::theme().win_bg);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(bg))
            .show(ui, |ui| {
                let r = egui::Rect::from_min_max(egui::pos2(0.0, 28.0), egui::pos2(ui.max_rect().max.x, 620.0));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r));
                self.app.map_ctrls.clear();
                mixer::show(&mut self.app, &mut child);
                strip::map_overlay(&mut self.app, &mut child);
                self.app.cmds.clear();
            });
    }
}

fn main() -> eframe::Result {
    let mut sess = Session::default();
    if let Some(p) = std::env::args().nth(1) {
        let text = std::fs::read_to_string(&p).unwrap_or_default();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        if let Some(s) = v.get("strips").and_then(|s| serde_json::from_value(s.clone()).ok()) {
            sess.strips = s;
        }
    }
    let mut app = App::blank(sess);
    app.map_mode = std::env::var("MAP_MODE").is_ok();
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 760.0]),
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
