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
        self.selection.retain(|&i| i < settings.bands.len());
        self.poll(&mut settings, now);
        self.listen = None;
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
        if let Some(redo) = self.history_request.take() {
            self.history.step(&mut settings, redo);
        }
        let edited = without_solo(&settings) != without_solo(&before);
        if self
            .status
            .as_ref()
            .is_some_and(|(_, time)| now - *time >= STATUS_SECONDS || (*time != now && edited))
        {
            self.status = None;
        }
        // The device sanitises the edit; only a change that survives it is a step.
        let changed = eq.set_settings(settings);
        if changed && edited {
            self.history.record(&before, now);
        }
        changed && edited
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        device::Processor,
        dsp::eq::{Band, Filter, MAX_BANDS, Shape},
    };
    use eframe::egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput};

    struct Rig {
        ctx: egui::Context,
        editor: Editor,
        eq: Eq,
        prefs: EqAnalyzer,
        time: f64,
    }

    impl Rig {
        fn new(settings: Settings) -> Self {
            let eq = Eq::new();
            eq.set_settings(settings);
            Self {
                ctx: egui::Context::default(),
                editor: Editor::default(),
                eq,
                prefs: EqAnalyzer::default(),
                time: 0.,
            }
        }

        /// One frame of a 1000 × 600 window, `dt` seconds after the last. Returns whether it edited.
        fn frame(&mut self, dt: f64, events: Vec<Event>) -> bool {
            self.time += dt;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000., 600.))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let mut edited = false;
            let Self {
                ctx, editor, eq, prefs, ..
            } = self;
            ctx.run_ui(input, |ui| edited = editor.frame(ui, eq, prefs))
                .textures_delta
                .clear();
            edited
        }

        fn click(&mut self, p: Pos2, modifiers: Modifiers) -> bool {
            let button = |pressed| Event::PointerButton {
                pos: p,
                button: PointerButton::Primary,
                pressed,
                modifiers,
            };
            self.frame(0.016, vec![Event::PointerMoved(p)]);
            self.frame(0.016, vec![button(true)]);
            let edited = self.frame(0.016, vec![button(false)]);
            self.frame(0.016, vec![]) || edited
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) -> bool {
            let event = |pressed| Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers,
            };
            self.frame(1., vec![event(true), event(false)])
        }
    }

    fn every_kind() -> Settings {
        let bands = (0..MAX_BANDS)
            .map(|i| Band {
                f: Filter {
                    shape: Shape::ALL[i % 10],
                    hz: 10. * 3000f64.powf(i as f64 / 99.),
                    gain: (i as f64 % 13.) - 6.,
                    ..Filter::default()
                },
                dynamic: i % 3 == 0,
                range: if i % 3 == 0 { -6. } else { 0. },
                spectral: i % 6 == 0,
                auto: i % 4 != 0,
                on: i % 7 != 0,
                ..Band::default()
            })
            .collect();
        Settings {
            bands,
            mode: crate::dsp::eq::Mode::LinearPhase,
            ..Settings::default()
        }
    }

    #[test]
    fn whole_window_draws_empty_full_and_every_band_kind() {
        let mut rig = Rig::new(Settings::default());
        rig.frame(0.016, vec![Event::PointerMoved(pos2(500., 300.))]);
        let mut rig = Rig::new(every_kind());
        // A spectrum to draw, and a frozen peak line over it.
        let mut l: Vec<f32> = (0..20000).map(|i| (i as f32 * 0.05).sin()).collect();
        rig.eq.process(&mut l, &mut vec![0.; 20000]);
        rig.editor.analyzer.freeze = true;
        for i in [0, 1, 3, 6, 50, 99] {
            // Hover a handle for its band box, and select it for the band bar.
            let a = super::super::Axes {
                rect: Rect::from_min_size(pos2(6., 30.), vec2(988., 540.)),
                range: 12.,
            };
            let s = rig.eq.settings();
            let p = a.handle(&s.bands[i], s.scale);
            rig.editor.selection = vec![i];
            rig.frame(0.016, vec![Event::PointerMoved(p)]);
            rig.frame(0.016, vec![]);
            assert!(rig.editor.band_box.is_some(), "{i} {p:?} {:?}", rig.editor.bar);
            assert!(rig.editor.bar.is_some());
        }
        assert!(!rig.editor.analyzer.peaks().is_empty());
    }

    #[test]
    fn click_adds_and_the_eq_history_undoes_and_redoes() {
        let mut rig = Rig::new(Settings::default());
        assert!(rig.click(pos2(500., 300.), Modifiers::NONE));
        let s = rig.eq.settings();
        assert_eq!(s.bands.len(), 1);
        assert_eq!(s.bands[0].f.shape, Shape::Bell);
        assert_eq!(rig.editor.selection, [0]);
        assert!(rig.key(Key::Z, Modifiers::COMMAND));
        assert!(rig.eq.settings().bands.is_empty());
        assert!(rig.key(Key::Y, Modifiers::COMMAND));
        assert_eq!(rig.eq.settings(), s);
        assert!(rig.key(Key::Z, Modifiers::COMMAND));
        assert!(rig.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT));
        assert_eq!(rig.eq.settings(), s);
        // Delete the selected band, then Ctrl+A on an empty EQ selects nothing.
        rig.editor.selection = vec![0];
        assert!(rig.key(Key::Delete, Modifiers::NONE));
        assert!(rig.eq.settings().bands.is_empty());
        rig.key(Key::A, Modifiers::COMMAND);
        assert!(rig.editor.selection.is_empty());
    }

    #[test]
    fn limit_message_shows_then_clears() {
        let mut rig = Rig::new(Settings {
            bands: vec![Band::default(); MAX_BANDS],
            ..Settings::default()
        });
        assert!(!rig.click(pos2(300., 200.), Modifiers::COMMAND));
        assert_eq!(rig.editor.status.as_ref().unwrap().0, "RL-EQ holds 100 bands at most.");
        rig.frame(3.5, vec![]);
        assert!(rig.editor.status.is_some());
        rig.frame(0.6, vec![]);
        assert!(rig.editor.status.is_none());
        // The next edit clears it at once.
        rig.click(pos2(300., 200.), Modifiers::COMMAND);
        assert!(rig.editor.status.is_some());
        rig.editor.selection = vec![0];
        rig.key(Key::Delete, Modifiers::NONE);
        assert!(rig.editor.status.is_none());
    }

    fn type_text(rig: &mut Rig, text: &str) -> bool {
        rig.frame(0.016, vec![Event::Text(text.into())]);
        let enter = |pressed| Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let edited = rig.frame(0.016, vec![enter(true), enter(false)]);
        rig.frame(0.016, vec![]) || edited
    }

    #[test]
    fn a_clicked_field_takes_typed_units_and_escape_cancels() {
        let mut rig = Rig::new(Settings::default());
        // Gain Scale in the bottom bar: x0+146, 110 wide.
        rig.click(pos2(200., 585.), Modifiers::NONE);
        assert!(rig.editor.entry.active());
        assert!(type_text(&mut rig, "150%"));
        assert_eq!(rig.eq.settings().scale, 150.);
        // Pan takes "20L" as 20 % of the way left.
        rig.click(pos2(430., 585.), Modifiers::NONE);
        assert!(type_text(&mut rig, "20L"));
        assert_eq!(rig.eq.settings().pan, -0.4);
        rig.click(pos2(300., 585.), Modifiers::NONE);
        rig.frame(0.016, vec![Event::Text("9".into())]);
        rig.key(Key::Escape, Modifiers::NONE);
        assert_eq!(rig.eq.settings().output, 0.);
        assert!(!rig.editor.entry.active());
    }

    #[test]
    fn double_click_on_a_handle_types_its_frequency() {
        let mut rig = Rig::new(Settings {
            bands: vec![Band::default()],
            ..Settings::default()
        });
        let a = super::super::Axes {
            rect: Rect::from_min_size(pos2(6., 30.), vec2(988., 540.)),
            range: 12.,
        };
        let p = a.handle(&Band::default(), 100.);
        rig.click(p, Modifiers::NONE);
        rig.click(p, Modifiers::NONE);
        assert_eq!(rig.editor.selection, [0]);
        assert!(rig.editor.entry.active() && rig.editor.entry.in_box);
        assert!(type_text(&mut rig, "2.5k"));
        assert_eq!(rig.eq.settings().bands[0].f.hz, 2500.);
    }

    #[test]
    fn listen_solos_one_band_without_an_edit() {
        let mut rig = Rig::new(Settings {
            bands: vec![Band::default(); 2],
            ..Settings::default()
        });
        rig.editor.selection = vec![0, 1];
        rig.frame(0.016, vec![]);
        // Listen sits at x0 + 6 + 472 in the bar, centred under band 2.
        let bar = rig.editor.bar.unwrap();
        let listen = pos2(bar.left() + 6. + 494., bar.top() + 14.);
        rig.frame(0.016, vec![Event::PointerMoved(listen)]);
        let press = |pressed| Event::PointerButton {
            pos: listen,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        assert!(!rig.frame(0.016, vec![press(true)]));
        assert!(!rig.frame(0.016, vec![]));
        let solo: Vec<_> = rig.eq.settings().bands.iter().map(|b| b.solo).collect();
        assert_eq!(solo, [false, true]);
        assert!(!rig.frame(0.016, vec![press(false)]));
        assert!(rig.eq.settings().bands.iter().all(|b| !b.solo));
        assert!(!rig.editor.history.step(&mut Settings::default(), false));
    }
}
