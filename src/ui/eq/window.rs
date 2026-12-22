use super::undo::{History, without_solo};
use crate::{
    builtin::eq::Eq,
    device::DeviceRef,
    dsp::eq::{Analyzer, Settings, load_pro_q},
    model::EqAnalyzer,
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

/// Status messages replace the hint for this long, or until the next edit.
const STATUS_SECONDS: f64 = 4.;

/// One editor window's state. It is dropped with the window, and with it the EQ's history.
pub(in crate::ui) struct Editor {
    /// Display range of the gain axis in dB.
    pub(super) range: i32,
    pub(super) mouse: super::interaction::Mouse,
    pub(super) entry: super::numeric::Entry,
    pub(super) selection: Vec<usize>,
    pub(super) status: Option<(String, f64)>,
    /// Undo (false) or Redo (true), asked for by a button or shortcut this frame.
    pub(super) history_request: Option<bool>,
    pub(super) history: History,
    pub(super) analyzer: Analyzer,
    /// The band shown in the band box, with the box's rect.
    pub(super) band_box: Option<(usize, Rect)>,
    /// Last frame's band bar, so the graph does not pick handles hidden under it.
    pub(super) bar: Option<Rect>,
    /// The band whose Listen is held this frame.
    pub(super) listen: Option<usize>,
    /// Bands were deleted this frame, so positions taken earlier in it name other bands.
    pub(super) removed: bool,
    /// Band count when the last frame ended, to notice changes from outside the editor.
    shown: Option<usize>,
    last_frame: Option<f64>,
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
            history: Default::default(),
            analyzer: Default::default(),
            band_box: None,
            bar: None,
            listen: None,
            removed: false,
            shown: None,
            last_frame: None,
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
    let prefs = &mut app.sess.eq_analyzer;
    let before = *prefs;
    let mut edited = Vec::new();
    app.panel_ui
        .eqs
        .show(ctx, &app.chans, "RL-EQ".into(), builder, |ui, dev, editor| {
            if let Some(eq) = dev.imp.as_any().downcast_ref::<Eq>()
                && editor.frame(ui, eq, prefs)
            {
                edited.push(dev.clone());
            }
            false
        });
    if app.sess.eq_analyzer != before {
        app.dirty = true;
    }
    for dev in edited {
        device_edited(app, &dev);
    }
}

/// An editor changed this device's settings. Built-in parameter edits all end
/// here: the engine picks up new latency and the session is saved.
pub(in crate::ui) fn device_edited(app: &mut App, _dev: &DeviceRef) {
    app.touch();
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

    /// Draw and handle one frame. Returns whether the user edited the settings.
    pub(super) fn frame(&mut self, ui: &mut Ui, eq: &Eq, prefs: &mut EqAnalyzer) -> bool {
        ui.ctx().request_repaint_after(Duration::from_millis(16));
        let now = ui.input(|i| i.time);
        let dt = self.last_frame.map_or(0., |last| (now - last) as f32);
        self.last_frame = Some(now);
        let before = eq.settings();
        let mut settings = before.clone();
        if self.shown.is_some_and(|n| n != settings.bands.len()) {
            // An undo (here or in the main window) or a preset replaced the bands:
            // positions kept from earlier frames may now name other bands.
            self.forget_positions();
        }
        self.selection.retain(|&i| i < settings.bands.len());
        self.poll(&mut settings, now);
        self.listen = None;
        self.removed = false;
        self.entry.begin_frame();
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
            self.graph(ui, graph, &mut settings, eq, prefs, dt);
        }
        self.bottom(ui, bottom, &mut settings, prefs);
        self.shortcuts(ui, &mut settings);
        self.entry.end_frame();
        for (i, b) in settings.bands.iter_mut().enumerate() {
            b.solo = self.listen == Some(i);
        }
        let stepped = self
            .history_request
            .take()
            .is_some_and(|redo| self.history.step(&mut settings, redo));
        let edited = without_solo(&settings) != without_solo(&before);
        if self
            .status
            .as_ref()
            .is_some_and(|(_, time)| now - *time >= STATUS_SECONDS || (*time != now && edited))
        {
            self.status = None;
        }
        // The device sanitises the edit; only a change that survives it is a step.
        self.shown = Some(settings.bands.len());
        let changed = eq.set_settings(settings);
        if changed && edited && !stepped {
            self.history.record(&before, now);
        }
        changed && edited
    }
}

#[cfg(test)]
mod tests;
