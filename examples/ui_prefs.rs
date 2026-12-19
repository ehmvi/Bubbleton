//! Harness for the Preferences window: a blank app (no audio) with the window open and two
//! sample mappings. Run it under a private X server only (`DISPLAY=:NN`, `WAYLAND_DISPLAY`
//! unset). Needs `audio::devices` and `audio::midi_inputs` (the window lists them on open).
use bubbleton::model::{Map, Session, Target};
use bubbleton::ui::{App, prefs, style};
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
                self.app.show_prefs = true;
                prefs::show(&mut self.app, ui);
            });
    }
}

fn main() -> eframe::Result {
    let mut sess = Session::default();
    let id = sess.strips.first().map_or(1, |s| s.id);
    sess.maps.push(Map {
        msg: [0xB0, 7],
        target: Target::Vol(id),
        min: 0.0,
        max: 1.0,
    });
    sess.maps.push(Map {
        msg: [0x90, 60],
        target: Target::Active(id),
        min: 0.0,
        max: 1.0,
    });
    let app = App::blank(sess);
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
