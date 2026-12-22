use crate::{
    builtin::eq::Eq,
    dsp::eq::{Settings, load_pro_q},
    ui::{
        App,
        style::{col, theme},
    },
};
use eframe::egui::{self, Rect, Ui, pos2, vec2};
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::Duration,
};

type Preset = Result<Option<(Settings, String)>, String>;

pub(in crate::ui) struct Editor {
    pub(super) range: i32,
    pub(super) mouse: super::interaction::Mouse,
    pub(super) entry: super::numeric::Entry,
    pub(super) selection: Vec<usize>,
    pub(super) status: Option<(String, f64)>,
    pub(super) history_request: Option<bool>,
    dialog: Option<Receiver<Preset>>,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            range: 12,
            mouse: Default::default(),
            entry: Default::default(),
            selection: vec![],
            status: None,
            history_request: None,
            dialog: None,
        }
    }
}

pub(in crate::ui) fn windows(app: &mut App, ctx: &egui::Context) {
    if app.panel_ui.eqs.is_empty() {
        return;
    }
    let builder = egui::ViewportBuilder::default()
        .with_inner_size([1000., 600.])
        .with_min_inner_size([760., 440.])
        .with_resizable(true);
    let changed = app
        .panel_ui
        .eqs
        .show(ctx, &app.chans, "RL-EQ".into(), builder, |ui, dev, editor| {
            let Some(eq) = dev.imp.as_any().downcast_ref::<Eq>() else {
                return false;
            };
            editor.frame(ui, eq)
        });
    if changed {
        app.touch();
    }
}

impl Editor {
    pub(super) fn load(&mut self, now: f64) {
        if self.dialog.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        match std::thread::Builder::new().name("eq-dialog".into()).spawn(move || {
            let folder = crate::paths::documents_dir().join("FabFilter/Presets");
            let mut dialog = rfd::FileDialog::new()
                .add_filter("Pro-Q presets (*.ffp)", &["ffp"])
                .add_filter("All files", &["*"]);
            if folder.is_dir() {
                dialog = dialog.set_directory(folder);
            }
            if let Some(path) = dialog.pick_file() {
                let _ = tx.send(load_pro_q(&path));
            }
        }) {
            Ok(_) => self.dialog = Some(rx),
            Err(error) => self.status = Some((error.to_string(), now)),
        }
    }

    fn poll(&mut self, settings: &mut Settings, now: f64) {
        let Some(rx) = &self.dialog else { return };
        match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(Ok(Some((preset, msg)))) => {
                *settings = preset;
                self.selection.clear();
                self.status = Some((msg, now));
            }
            Ok(Err(msg)) => self.status = Some((msg, now)),
            _ => {}
        }
        self.dialog = None;
    }

    fn frame(&mut self, ui: &mut Ui, eq: &Eq) -> bool {
        ui.ctx().request_repaint_after(Duration::from_millis(16));
        let now = ui.input(|i| i.time);
        let before = eq.settings();
        let mut settings = before.clone();
        self.selection.retain(|&i| i < settings.bands.len());
        self.poll(&mut settings, now);
        let rect = ui.max_rect();
        let t = theme();
        ui.painter().rect_filled(rect, 0., col(t.win_bg));
        let top = Rect::from_min_size(rect.min, vec2(rect.width(), 30.));
        let bottom = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 30.), rect.max);
        for r in [top, bottom] {
            ui.painter().rect_filled(r, 0., col(t.strip_bg));
        }
        self.top(ui, top, &mut settings, eq, now);
        let graph = rect.shrink2(vec2(6., 30.));
        if graph.width() > 0. && graph.height() >= 16. {
            self.graph(ui, graph, &mut settings, eq);
        }
        self.shortcuts(ui, &mut settings);
        self.history_request.take();
        if self
            .status
            .as_ref()
            .is_some_and(|(_, time)| now - *time >= 4. || (*time != now && settings != before))
        {
            self.status = None;
        }
        if let Some((msg, _)) = &self.status {
            ui.painter().text(
                bottom.left_center() + vec2(614., 0.),
                egui::Align2::LEFT_CENTER,
                msg,
                crate::ui::style::mono(10.5),
                col(t.dim),
            );
        }
        settings != before && eq.set_settings(settings)
    }
}
