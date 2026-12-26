use super::*;
use crate::{
    device::Processor,
    dsp::eq::{Band, Filter, MAX_BANDS, Prepared, Shape},
};
use eframe::egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput};

struct Rig {
    ctx: egui::Context,
    editor: Editor,
    eq: Eq,
    prefs: EqAnalyzer,
    time: f64,
    size: egui::Vec2,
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
            size: vec2(1000., 600.),
        }
    }

    /// One frame of the window, `dt` seconds after the last. Returns whether it
    /// edited, and what it drew.
    fn frame_out(&mut self, dt: f64, events: Vec<Event>) -> (bool, egui::FullOutput) {
        self.time += dt;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        let mut edited = false;
        let Self {
            ctx, editor, eq, prefs, ..
        } = self;
        let mut out = ctx.run_ui(input, |ui| edited = editor.frame(ui, eq, prefs));
        out.textures_delta.clear();
        (edited, out)
    }

    fn frame(&mut self, dt: f64, events: Vec<Event>) -> bool {
        self.frame_out(dt, events).0
    }

    fn button(&mut self, p: Pos2, button: PointerButton, pressed: bool) -> bool {
        self.frame(
            0.016,
            vec![Event::PointerButton {
                pos: p,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            }],
        )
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

/// The graph of a 1000 × 600 window.
fn axes() -> super::super::Axes {
    super::super::Axes {
        rect: Rect::from_min_size(pos2(6., 30.), vec2(988., 540.)),
        range: 12.,
    }
}

fn band(hz: f64, gain: f64) -> Band {
    Band {
        f: Filter {
            hz,
            gain,
            ..Filter::default()
        },
        ..Band::default()
    }
}

/// Where a text was drawn: the centre of its galley.
fn find_text(out: &egui::FullOutput, text: &str) -> Option<Pos2> {
    out.shapes.iter().find_map(|c| match &c.shape {
        egui::Shape::Text(t) if t.galley.job.text == text => Some(t.pos + t.galley.rect.center().to_vec2()),
        _ => None,
    })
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
        let a = axes();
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
    let a = axes();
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

/// Hover band `i` and wait a frame for its band box.
fn show_box(rig: &mut Rig, i: usize) -> Rect {
    let s = rig.eq.settings();
    let h = axes().handle(&s.bands[i], s.scale);
    rig.frame(0.016, vec![Event::PointerMoved(h)]);
    rig.frame(0.016, vec![]);
    let (shown, r) = rig.editor.band_box.expect("box shown");
    assert_eq!(shown, i);
    r
}

/// Open the band box's Shape list: the box keeps its band while it is open.
fn open_box_list(rig: &mut Rig, i: usize) {
    let r = show_box(rig, i);
    rig.click(r.min + vec2(39., 49.), Modifiers::NONE);
    assert!(egui::Popup::is_any_open(&rig.ctx), "shape list open");
}

fn press_and_release(rig: &mut Rig, p: Pos2) {
    rig.frame(0.016, vec![Event::PointerMoved(p)]);
    rig.button(p, PointerButton::Primary, true);
    rig.button(p, PointerButton::Primary, false);
    rig.frame(0.016, vec![]);
}

fn bar_cross(rig: &Rig) -> Pos2 {
    let bar = rig.editor.bar.expect("bar shown");
    pos2(bar.right() - 14., bar.top() + 14.)
}

#[test]
fn bar_delete_while_the_box_shows_a_later_band() {
    // The box holds band 2 because its Shape list is open.
    let mut rig = Rig::new(Settings {
        bands: vec![band(200., 0.), band(5000., 6.)],
        ..Settings::default()
    });
    rig.editor.selection = vec![0];
    rig.frame(0.016, vec![]);
    open_box_list(&mut rig, 1);
    let x = bar_cross(&rig);
    press_and_release(&mut rig, x);
    assert_eq!(rig.eq.settings().bands, [band(5000., 6.)]);
    // The box holds band 2 because the pointer is within 8 pt of it.
    let a = axes();
    let mut rig = Rig::new(Settings {
        bands: vec![band(1000., 0.), band(a.hz(804.), -12.64)],
        ..Settings::default()
    });
    rig.editor.selection = vec![0];
    rig.frame(0.016, vec![]);
    let r = show_box(&mut rig, 1);
    let x = bar_cross(&rig) - vec2(4., 0.);
    assert!(!r.contains(x) && r.expand(8.).contains(x), "{r:?} {x:?}");
    press_and_release(&mut rig, x);
    assert_eq!(rig.eq.settings().bands.len(), 1);
    assert_eq!(rig.eq.settings().bands[0].f.hz, a.hz(804.));
}

#[test]
fn menu_delete_over_another_handle() {
    let a = axes();
    let mut rig = Rig::new(Settings {
        bands: vec![band(5000., 0.), band(1000., 0.), band(a.hz(400.), 4.)],
        ..Settings::default()
    });
    let h2 = a.handle(&rig.eq.settings().bands[2], 100.);
    rig.editor.selection = vec![1, 2];
    rig.frame(0.016, vec![Event::PointerMoved(h2)]);
    rig.button(h2, PointerButton::Secondary, true);
    rig.button(h2, PointerButton::Secondary, false);
    let (_, out) = rig.frame_out(0.016, vec![]);
    let delete = find_text(&out, "Delete").expect("menu open");
    // Band 2 lies under the menu's Delete: it must not count as hovered.
    let mut s = rig.eq.settings();
    s.bands[1].f.hz = a.hz(delete.x);
    s.bands[1].f.gain = a.db(delete.y);
    rig.eq.set_settings(s);
    rig.frame(0.016, vec![Event::PointerMoved(delete)]);
    rig.frame(0.016, vec![]);
    assert_eq!(
        rig.editor.band_box.map(|b| b.0),
        Some(2),
        "the box stays on the menu's band"
    );
    rig.button(delete, PointerButton::Primary, true);
    rig.button(delete, PointerButton::Primary, false);
    rig.frame(0.016, vec![]);
    assert_eq!(rig.eq.settings().bands, [band(5000., 0.)]);
}

/// Delete every band one at a time, in every order, by the bar's "x", the box's
/// "x" and the menu's Delete, each while the other two show other bands.
#[test]
fn deleting_in_every_order_with_bar_box_and_menu_open() {
    let all = [band(100., 6.), band(1000., 6.), band(10000., 6.)];
    let orders = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
    for route in ["bar", "box", "menu"] {
        for order in orders {
            let mut rig = Rig::new(Settings {
                bands: all.to_vec(),
                ..Settings::default()
            });
            let mut left: Vec<Band> = all.to_vec();
            for &gone in &order {
                let s = rig.eq.settings();
                let at = |b: &Band| s.bands.iter().position(|x| x == b).expect("band still there");
                let target = at(&all[gone]);
                // Another band, the last one in preference so its index moves.
                let other = (0..s.bands.len()).rev().find(|&i| i != target);
                match route {
                    "bar" => {
                        rig.editor.selection = vec![target];
                        rig.frame(0.016, vec![]);
                        if let Some(o) = other {
                            open_box_list(&mut rig, o);
                        }
                        let x = bar_cross(&rig);
                        press_and_release(&mut rig, x);
                    }
                    "box" => {
                        rig.editor.selection = other.into_iter().collect();
                        rig.frame(0.016, vec![]);
                        let r = show_box(&mut rig, target);
                        press_and_release(&mut rig, r.min + vec2(164., 11.5));
                    }
                    _ => {
                        rig.editor.selection = other.into_iter().collect();
                        let h = axes().handle(&s.bands[target], s.scale);
                        rig.frame(0.016, vec![Event::PointerMoved(h)]);
                        rig.button(h, PointerButton::Secondary, true);
                        rig.button(h, PointerButton::Secondary, false);
                        let (_, out) = rig.frame_out(0.016, vec![]);
                        let delete = find_text(&out, "Delete").expect("menu open");
                        press_and_release(&mut rig, delete);
                    }
                }
                left.retain(|b| *b != all[gone]);
                assert_eq!(rig.eq.settings().bands, left, "{route} {order:?}");
                let n = left.len();
                assert!(rig.editor.selection.iter().all(|&i| i < n));
                assert!(rig.editor.band_box.is_none_or(|(i, _)| i < n));
                // Let any popup close before the next round.
                rig.key(Key::Escape, Modifiers::NONE);
                rig.frame(0.016, vec![Event::PointerMoved(pos2(500., 20.))]);
            }
        }
    }
}

/// The main window's undo puts the EQ back in place; the EQ's own Ctrl+Z then finds
/// nothing to change, and the next edit must still be undoable.
#[test]
fn an_undo_that_changes_nothing_keeps_the_next_edit() {
    let mut rig = Rig::new(Settings::default());
    assert!(rig.click(pos2(500., 300.), Modifiers::NONE));
    assert_eq!(rig.eq.settings().bands.len(), 1);
    rig.eq.set_settings(Settings::default());
    rig.frame(1., vec![]);
    rig.key(Key::Z, Modifiers::COMMAND);
    rig.frame(1., vec![]);
    rig.editor.selection.clear();
    assert!(rig.click(pos2(300., 200.), Modifiers::NONE));
    assert_eq!(rig.eq.settings().bands.len(), 1);
    rig.frame(1., vec![]);
    rig.key(Key::Z, Modifiers::COMMAND);
    assert!(rig.eq.settings().bands.is_empty());
}

/// A drag of every band of a full EQ in Linear Phase at Maximum resolution. Building its
/// filters takes about 40 ms; the frame must not wait for that, only show the new curve.
/// The limit is a build timed here, not a number of milliseconds, because CI machines are slow
/// and pause at random. A pause slows one frame; a build in the frame would slow them all.
#[test]
fn a_linear_phase_drag_frame_does_not_wait_for_the_filters() {
    use std::time::{Duration, Instant};
    let bands = (0..MAX_BANDS)
        .map(|i| Band {
            f: Filter {
                shape: Shape::ALL[i % 10],
                hz: 10. * 3000f64.powf(i as f64 / 99.),
                gain: (i as f64 % 13.) - 6.,
                slope: [12., 48., 96.][i % 3],
                ..Filter::default()
            },
            dynamic: i % 3 == 0,
            range: if i % 3 == 0 { -6. } else { 0. },
            ..Band::default()
        })
        .collect();
    let mut rig = Rig::new(Settings {
        bands,
        mode: crate::dsp::eq::Mode::LinearPhase,
        resolution: 4,
        ..Settings::default()
    });
    assert!(rig.eq.wait_for_build(Duration::from_secs(30)));
    rig.editor.selection = (0..MAX_BANDS).collect();
    let s = rig.eq.settings();
    let mut p = axes().handle(&s.bands[50], s.scale);
    rig.frame(0.016, vec![Event::PointerMoved(p)]);
    rig.button(p, PointerButton::Primary, true);
    // Past the drag threshold first.
    for _ in 0..3 {
        p += vec2(4., 4.);
        rig.frame(0.016, vec![Event::PointerMoved(p)]);
    }
    let mut frames = [Duration::ZERO; 20];
    for (k, time) in frames.iter_mut().enumerate() {
        p += vec2(if k % 2 == 0 { 3. } else { -2. }, 1.);
        let before = rig.eq.settings().bands[50].f;
        let t = Instant::now();
        assert!(rig.frame(0.016, vec![Event::PointerMoved(p)]), "every frame is an edit");
        *time = t.elapsed();
        // The graph draws from the settings, which change in the same frame.
        assert_ne!(rig.eq.settings().bands[50].f, before);
    }
    rig.button(p, PointerButton::Primary, false);
    assert!(rig.eq.wait_for_build(Duration::from_secs(30)), "the last edit is built");
    let t = Instant::now();
    drop(Prepared::new(rig.eq.settings(), rig.eq.sample_rate()));
    let build = t.elapsed();
    frames.sort();
    let typical = frames[frames.len() / 2];
    assert!(typical < build / 2, "drag frame {typical:?}, build {build:?}");
}

#[test]
fn escape_in_a_field_only_cancels_the_typing() {
    let mut rig = Rig::new(Settings {
        bands: vec![band(1000., 0.)],
        ..Settings::default()
    });
    rig.editor.selection = vec![0];
    rig.frame(0.016, vec![]);
    let bar = rig.editor.bar.unwrap();
    // The Frequency field: x0 + 6 + 258, 76 wide, row 1.
    rig.click(pos2(bar.left() + 6. + 258. + 38., bar.top() + 14.), Modifiers::NONE);
    assert!(rig.editor.entry.active());
    rig.frame(0.016, vec![Event::Text("2k".into())]);
    rig.key(Key::Escape, Modifiers::NONE);
    assert!(!rig.editor.entry.active());
    assert_eq!(rig.eq.settings().bands[0].f.hz, 1000.);
    assert_eq!(rig.editor.selection, [0]);
    // With no field open, Escape still clears the selection.
    rig.key(Key::Escape, Modifiers::NONE);
    assert!(rig.editor.selection.is_empty());
}

/// The right edge of the bottom bar's status or hint text, and the text drawn.
fn bottom_text(out: &egui::FullOutput, starts: &str) -> (f32, String) {
    out.shapes
        .iter()
        .find_map(|c| match &c.shape {
            egui::Shape::Text(t) if t.galley.job.text.starts_with(starts) => {
                Some((t.pos.x + t.galley.rect.right(), t.galley.job.text.clone()))
            }
            _ => None,
        })
        .expect("text drawn")
}

#[test]
fn status_is_cut_and_hints_drop_whole_never_clipped() {
    let full = || Settings {
        bands: vec![Band::default(); MAX_BANDS],
        ..Settings::default()
    };
    let msg = "RL-EQ holds 100 bands at most.";
    let all = super::super::bars::HINTS.join(" ");
    for width in [760., 800., 880., 1000.] {
        let mut rig = Rig::new(full());
        rig.size = vec2(width, 600.);
        let (_, out) = rig.frame_out(0.016, vec![]);
        let (right, hint) = bottom_text(&out, "Click: add a band.");
        assert!(right <= width - 6., "{width}: hint ends at {right}");
        // Whole hints only: the first few of them, each with its full stop.
        assert!(hint.ends_with('.') && all.starts_with(&hint), "{width}: {hint}");
        if width >= 1000. {
            assert_eq!(hint, all);
        }
        rig.click(pos2(300., 200.), Modifiers::COMMAND);
        let (_, out) = rig.frame_out(0.016, vec![]);
        let (right, status) = bottom_text(&out, "RL-EQ holds");
        assert!(right <= width - 6., "{width}: status ends at {right}");
        if width < 880. {
            assert!(
                status.ends_with('…') && msg.starts_with(status.trim_end_matches('…')),
                "{status}"
            );
        } else {
            assert_eq!(status, msg);
        }
    }
}

/// Font sizes of the texts drawn in the top bar, but the "RL-EQ" title.
fn top_bar_fonts(out: &egui::FullOutput) -> Vec<(String, f32)> {
    out.shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Text(t) if t.pos.y < 30. && t.galley.job.text != "RL-EQ" => Some((
                t.galley.job.text.clone(),
                t.galley.job.sections.first().map_or(0., |s| s.format.font_id.size),
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn top_bar_text_is_never_under_ten_points() {
    for mode in [
        crate::dsp::eq::Mode::ZeroLatency,
        crate::dsp::eq::Mode::NaturalPhase,
        crate::dsp::eq::Mode::LinearPhase,
    ] {
        for width in [760., 1000.] {
            let mut rig = Rig::new(Settings {
                mode,
                resolution: 3,
                ..Settings::default()
            });
            rig.size = vec2(width, 600.);
            let (_, out) = rig.frame_out(0.016, vec![]);
            let fonts = top_bar_fonts(&out);
            assert!(fonts.len() >= 10, "{fonts:?}");
            assert!(fonts.iter().all(|(_, f)| *f >= 10.), "{mode:?} at {width}: {fonts:?}");
            // The buttons share one size; only the readout (the last text) may differ.
            let buttons = &fonts[..fonts.len() - 1];
            assert!(buttons.iter().all(|(_, f)| *f == buttons[0].1), "{fonts:?}");
        }
    }
}

/// Each text drawn inside `area` over its background (but the delete "x"): its text, font
/// size, drawn rectangle and the smallest filled cell under its centre, if any.
fn texts_in(out: &egui::FullOutput, area: Rect) -> Vec<(String, f32, Rect, Option<Rect>)> {
    // Texts painted before the background, such as the graph's labels, are not its own.
    let start = out
        .shapes
        .iter()
        .rposition(|c| matches!(&c.shape, egui::Shape::Rect(r) if (r.rect.min - area.min).length() < 0.5 && (r.rect.max - area.max).length() < 0.5))
        .unwrap_or(0);
    let cells: Vec<Rect> = out.shapes[start..]
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Rect(r) if r.fill.a() > 0 && r.rect.width() < area.width() * 0.9 => Some(r.rect),
            _ => None,
        })
        .collect();
    out.shapes[start..]
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Text(t) if t.galley.job.text != "x" => {
                let drawn = t.galley.rect.translate(t.pos.to_vec2());
                area.contains(drawn.center()).then(|| {
                    let cell = cells
                        .iter()
                        .filter(|r| r.contains(drawn.center()))
                        .min_by(|a, b| a.area().total_cmp(&b.area()))
                        .copied();
                    let size = t.galley.job.sections.first().map_or(0., |s| s.format.font_id.size);
                    (t.galley.job.text.clone(), size, drawn, cell)
                })
            }
            _ => None,
        })
        .collect()
}

#[test]
fn band_bar_band_box_and_bottom_bar_share_one_text_size() {
    use crate::dsp::eq::{Place, SLOPES};
    // The longest value of every field: each caption must fit its cell at the one size,
    // shortening its name rather than shrinking.
    let worst = |shape: Shape, hz: f64, gain: f64| Band {
        f: Filter {
            shape,
            hz,
            gain,
            q: 0.025,
            slope: SLOPES[SLOPES.len() - 2],
        },
        place: Place::Stereo,
        dynamic: true,
        auto: false,
        spectral: true,
        threshold: -90.,
        range: 30.,
        attack: 100.,
        release: 100.,
        density: 100.,
        ..Band::default()
    };
    for shape in Shape::ALL {
        for width in [760., 1000.] {
            let mut rig = Rig::new(Settings {
                bands: vec![worst(shape, 12345., -30.), worst(shape, 120., 30.)],
                scale: 200.,
                output: -36.,
                pan: -1.,
                ..Settings::default()
            });
            rig.size = vec2(width, 600.);
            // Select band 0 for the bar and hover band 1 for the box.
            rig.editor.selection = vec![0];
            rig.frame(0.016, vec![]);
            let s = rig.eq.settings();
            let a = super::super::Axes {
                rect: Rect::from_min_size(pos2(6., 30.), vec2(width - 12., 540.)),
                range: 12.,
            };
            rig.frame(0.016, vec![Event::PointerMoved(a.handle(&s.bands[1], s.scale))]);
            let (_, out) = rig.frame_out(0.016, vec![]);
            let bar = rig.editor.bar.expect("band bar");
            let (shown, boxed) = rig.editor.band_box.expect("band box");
            assert_eq!(shown, 1);
            let bottom = Rect::from_min_max(pos2(0., 570.), pos2(width, 600.));
            let mut sizes = vec![];
            for area in [bar, boxed, bottom] {
                let texts = texts_in(&out, area);
                assert!(texts.len() >= 3, "{shape:?} {width}: {texts:?}");
                for (text, size, drawn, cell) in texts {
                    sizes.push((text.clone(), size));
                    let room = cell.unwrap_or(area);
                    assert!(
                        drawn.width() <= room.width() - 1. && room.contains_rect(drawn.shrink2(vec2(0., 2.))),
                        "{shape:?} {width}: {text:?} ({drawn:?}) overflows {room:?}"
                    );
                }
            }
            assert!(
                sizes.iter().all(|(_, f)| *f == sizes[0].1 && *f >= 10.),
                "{shape:?} {width}: {sizes:?}"
            );
        }
    }
}

#[test]
fn band_numbers_fit_their_handle_at_one_size() {
    // Bands spread so that no two handles share a centre.
    let bands = (0..MAX_BANDS)
        .map(|i| band(20. * 900f64.powf(i as f64 / 99.), (i % 9) as f64 - 4.))
        .collect();
    let mut rig = Rig::new(Settings {
        bands,
        ..Settings::default()
    });
    let (_, out) = rig.frame_out(0.016, vec![]);
    let discs: Vec<(Pos2, f32)> = out
        .shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Circle(d) if d.fill.a() > 0 => Some((d.center, d.radius)),
            _ => None,
        })
        .collect();
    let mut seen = vec![];
    for c in &out.shapes {
        let egui::Shape::Text(t) = &c.shape else { continue };
        let drawn = t.galley.rect.translate(t.pos.to_vec2());
        let Some(&(_, radius)) = discs.iter().find(|(o, _)| o.distance(drawn.center()) < 0.5) else {
            continue;
        };
        let size = t.galley.job.sections[0].format.font_id.size;
        // The digits' box, their advance across and a digit's height (0.72 of the size) up,
        // sits inside the disc with a point to spare.
        let corner = (drawn.width() / 2.).hypot(size * 0.36);
        assert!(
            corner + 1. <= radius + 1e-3,
            "{:?} at {size} pt: {corner} + 1 > {radius}",
            t.galley.job.text
        );
        seen.push((t.galley.job.text.clone(), size));
    }
    for n in ["1", "10", "14", "99", "100"] {
        assert!(seen.iter().any(|(t, _)| t == n), "{n} not drawn on a handle: {seen:?}");
    }
    assert!(seen.iter().all(|(_, s)| *s == seen[0].1 && *s >= 9.), "{seen:?}");
}

#[test]
fn band_bar_and_band_box_are_opaque() {
    let mut rig = Rig::new(Settings {
        bands: vec![band(1000., 6.), band(1100., -6.)],
        ..Settings::default()
    });
    rig.editor.selection = vec![0];
    rig.frame(0.016, vec![]);
    let s = rig.eq.settings();
    rig.frame(0.016, vec![Event::PointerMoved(axes().handle(&s.bands[1], s.scale))]);
    let (_, out) = rig.frame_out(0.016, vec![]);
    let (bar, (_, boxed)) = (rig.editor.bar.expect("bar"), rig.editor.band_box.expect("box"));
    for area in [bar, boxed] {
        let fill = out
            .shapes
            .iter()
            .find_map(|c| match &c.shape {
                egui::Shape::Rect(r) if r.rect == area && r.fill.a() > 0 => Some(r.fill),
                _ => None,
            })
            .expect("background drawn");
        assert_eq!(fill.a(), 255, "{area:?}: {fill:?}");
    }
}

#[test]
fn db_labels_sit_on_the_graph_background() {
    // At 48 kHz the graph runs past Nyquist, under the dB labels.
    let mut rig = Rig::new(every_kind());
    let (_, out) = rig.frame_out(0.016, vec![]);
    let graph = axes().rect;
    let start = out
        .shapes
        .iter()
        .position(|c| matches!(&c.shape, egui::Shape::Rect(r) if r.rect == graph))
        .expect("graph background");
    let labels: Vec<Pos2> = out.shapes[start..]
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Text(t)
                if t.galley.job.text.len() > 1
                    && t.galley.job.text.starts_with(['+', '-'])
                    && t.galley.job.text[1..].chars().all(|c| c.is_ascii_digit()) =>
            {
                Some(t.pos + t.galley.rect.center().to_vec2())
            }
            _ => None,
        })
        .collect();
    assert!(labels.len() >= 5, "{labels:?}");
    for c in &out.shapes[start + 1..] {
        if let egui::Shape::Rect(r) = &c.shape
            && r.fill.a() > 0
        {
            for &l in &labels {
                assert!(!r.rect.contains(l), "a fill {:?} covers the dB label at {l:?}", r.rect);
            }
        }
    }
}

#[test]
fn eq_undo_and_redo_are_disabled_with_nothing_to_step_to() {
    let color = |out: &egui::FullOutput, text: &str| {
        out.shapes
            .iter()
            .find_map(|c| match &c.shape {
                egui::Shape::Text(t) if t.galley.job.text == text => Some(t.fallback_color),
                _ => None,
            })
            .expect("drawn")
    };
    let mut rig = Rig::new(Settings::default());
    let (_, out) = rig.frame_out(0.016, vec![]);
    let reset = color(&out, "Reset");
    assert_ne!(color(&out, "Undo"), reset, "Undo looks enabled with an empty history");
    assert_ne!(color(&out, "Redo"), reset);
    let (undo, redo) = (find_text(&out, "Undo").unwrap(), find_text(&out, "Redo").unwrap());
    assert!(!rig.click(undo, Modifiers::NONE) && !rig.click(redo, Modifiers::NONE));
    assert!(rig.editor.history_request.is_none());
    // A band added: Undo can take it away, and then Redo bring it back.
    assert!(rig.click(pos2(300., 200.), Modifiers::NONE));
    let (_, out) = rig.frame_out(1., vec![]);
    assert_eq!(color(&out, "Undo"), reset);
    assert_ne!(color(&out, "Redo"), reset);
    assert!(rig.click(undo, Modifiers::NONE));
    assert!(rig.eq.settings().bands.is_empty());
    let (_, out) = rig.frame_out(1., vec![]);
    assert_ne!(color(&out, "Undo"), reset);
    assert_eq!(color(&out, "Redo"), reset);
}
