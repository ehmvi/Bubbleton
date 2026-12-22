use super::{Axes, Editor};
use crate::{
    dsp::eq::{Band, Filter, MAX_BANDS, Settings, Shape},
    ui::style::{col, col_a, theme},
};
use eframe::egui::{
    Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2,
};

#[derive(Default)]
pub(super) struct Mouse {
    pub(super) rubber: Option<Pos2>,
    pub(super) type_hz: Option<usize>,
    last_add: Option<f64>,
    menu: Option<usize>,
}

fn command(m: Modifiers) -> bool {
    m.command || m.ctrl
}

impl Axes {
    fn new_band(self, pos: Pos2, sr: f64, alt: bool) -> Band {
        let t = (pos.x - self.rect.left()) / self.rect.width();
        let shape = if t < 0.06 {
            Shape::LowCut
        } else if t > 0.94 {
            Shape::HighCut
        } else if pos.y > self.rect.bottom() - 0.08 * self.rect.height() {
            Shape::Notch
        } else {
            Shape::Bell
        };
        let dynamic = alt && shape == Shape::Bell;
        Band {
            f: Filter {
                shape,
                hz: self.hz(pos.x).min(0.49 * sr),
                gain: if shape.has_gain() {
                    self.db(pos.y).clamp(-30., 30.)
                } else {
                    0.
                },
                ..Default::default()
            },
            dynamic,
            range: if dynamic { -6. } else { 0. },
            ..Default::default()
        }
    }

    pub(super) fn drag(self, s: &mut Settings, targets: &[usize], sr: f64, delta: Vec2, m: Modifiers) {
        let d = if m.shift { delta * 0.1 } else { delta };
        let ratio = 3000f64.powf((d.x / self.rect.width()) as f64);
        let db = d.y as f64 * self.range / (0.45 * self.rect.height() as f64) * 100. / s.scale.max(1.);
        for &i in targets {
            let Some(f) = s.bands.get_mut(i).map(|b| &mut b.f) else {
                continue;
            };
            if !command(m) {
                f.hz = (f.hz * ratio).clamp(10., (0.49 * sr).min(30000.));
            }
            if command(m) || !f.shape.has_gain() {
                f.q = (f.q * (-(d.y as f64) / 60.).exp2()).clamp(0.025, 40.);
            } else {
                f.gain = (f.gain - db).clamp(-30., 30.);
            }
        }
    }
}

fn wheel(b: &mut Band, amount: f64, m: Modifiers) {
    let step = if m.shift { 0.2 * amount } else { amount };
    if b.f.shape.has_gain() && m.alt {
        b.range = (b.range + step / 20.).clamp(-30., 30.);
        b.dynamic = b.range != 0.;
    } else if b.f.shape.has_gain() && command(m) {
        b.f.gain = (b.f.gain + step / 20.).clamp(-30., 30.);
    } else {
        b.f.q = (b.f.q * (step / 300.).exp2()).clamp(0.025, 40.);
    }
}

/// Read the events directly since egui turns command-wheel into a zoom gesture.
pub(super) fn scroll(ui: &Ui, s: &mut Settings, targets: &[usize]) {
    let line = ui.ctx().options(|o| o.input_options.line_scroll_speed);
    let page = ui.max_rect().height();
    ui.input_mut(|input| {
        input.events.retain(|e| {
            let Event::MouseWheel {
                unit, delta, modifiers, ..
            } = e
            else {
                return true;
            };
            let k = match unit {
                MouseWheelUnit::Point => 1.,
                MouseWheelUnit::Line => line,
                MouseWheelUnit::Page => page,
            };
            for &i in targets {
                if let Some(b) = s.bands.get_mut(i) {
                    wheel(b, ((delta.x + delta.y) * k) as f64, *modifiers);
                }
            }
            false
        });
        input.smooth_scroll_delta = Vec2::ZERO;
    });
}

impl Editor {
    pub(super) fn targets(&self, i: usize) -> Vec<usize> {
        if self.selection.contains(&i) {
            self.selection.clone()
        } else {
            vec![i]
        }
    }

    pub(super) fn delete(&mut self, s: &mut Settings, targets: &[usize]) {
        let mut i = 0;
        s.bands.retain(|_| {
            i += 1;
            !targets.contains(&(i - 1))
        });
        self.selection.retain_mut(|i| {
            if targets.contains(i) {
                return false;
            }
            *i -= targets.iter().filter(|&&j| j < *i).count();
            true
        });
        self.forget_positions();
        self.removed = true;
    }

    /// Drop every band position kept from earlier in the frame or from an earlier
    /// frame, except the selection, which callers keep in step themselves.
    pub(super) fn forget_positions(&mut self) {
        self.mouse = Mouse::default();
        self.band_box = None;
        self.listen = None;
    }

    fn click_handle(&mut self, s: &mut Settings, i: usize, m: Modifiers, double: bool) {
        if double {
            self.selection = vec![i];
            self.mouse.type_hz = Some(i);
        } else if m.alt {
            if let Some(b) = s.bands.get_mut(i) {
                b.on = !b.on;
            }
        } else if command(m) {
            if self.selection.contains(&i) {
                self.selection.retain(|&j| j != i);
            } else {
                self.selection.push(i);
            }
        } else {
            self.selection = vec![i];
        }
    }

    fn click_space(&mut self, s: &mut Settings, band: Band, m: Modifiers, now: f64, double: bool) {
        if !self.selection.is_empty() && !command(m) {
            self.selection.clear();
            return;
        }
        if double && self.mouse.last_add.is_some_and(|last| now - last <= 0.5) {
            return;
        }
        if s.bands.len() >= MAX_BANDS {
            self.status = Some((format!("RL-EQ holds {MAX_BANDS} bands at most."), now));
            return;
        }
        self.selection = vec![s.bands.len()];
        s.bands.push(band);
        self.mouse.last_add = Some(now);
    }

    pub(super) fn mouse(&mut self, ui: &Ui, a: Axes, s: &mut Settings, sr: f64, hover: Option<usize>) {
        // Pick from the press origin so overlapping discs always use the first
        // band, and the same disc owns a drag after it leaves the pick radius.
        let graph = ui.interact(a.rect, ui.scope_id().with("eqdot"), Sense::click_and_drag());
        let (m, now, pos, origin) =
            ui.input(|i| (i.modifiers, i.time, i.pointer.interact_pos(), i.pointer.press_origin()));
        if graph.secondary_clicked() {
            self.mouse.menu = hover;
        }
        if let Some(i) = self.mouse.menu.filter(|&i| i < s.bands.len()) {
            graph.context_menu(|ui| self.menu(ui, s, i));
            if !graph.context_menu_opened() {
                self.mouse.menu = None;
            }
        }
        if graph.clicked()
            && let Some(pos) = pos
        {
            if let Some(i) = a.pick(s, pos) {
                if graph.double_clicked() && self.mouse.last_add.is_some_and(|last| now - last <= 0.5) {
                    self.selection.clear();
                } else {
                    self.click_handle(s, i, m, graph.double_clicked());
                }
            } else {
                self.click_space(s, a.new_band(pos, sr, m.alt), m, now, graph.double_clicked());
            }
        }
        if graph.drag_started_by(PointerButton::Primary)
            && let Some(start) = origin
        {
            if let Some(i) = a.pick(s, start) {
                if !self.selection.contains(&i) {
                    if !command(m) {
                        self.selection.clear();
                    }
                    self.selection.push(i);
                }
            } else {
                self.mouse.rubber = Some(start);
            }
        }
        if graph.dragged_by(PointerButton::Primary) {
            if let Some(start) = self.mouse.rubber {
                if let Some(pos) = pos {
                    let r = Rect::from_two_pos(start, pos);
                    let t = theme();
                    ui.painter_at(a.rect).rect(
                        r,
                        0.,
                        col_a(t.text, 15),
                        Stroke::new(1., col(t.dim)),
                        StrokeKind::Inside,
                    );
                    self.selection = s
                        .bands
                        .iter()
                        .enumerate()
                        .filter_map(|(i, b)| r.contains(a.handle(b, s.scale)).then_some(i))
                        .collect();
                }
            } else {
                a.drag(s, &self.selection, sr, graph.drag_delta(), m);
            }
        } else {
            self.mouse.rubber = None;
        }
        if graph.hovered() && !graph.dragged() {
            if let Some(i) = hover.filter(|&i| !self.removed && i < s.bands.len()) {
                scroll(ui, s, &self.targets(i));
            } else if self.selection.is_empty()
                && let Some(pos) = pos
            {
                ui.painter_at(a.rect)
                    .circle_stroke(pos, 6., Stroke::new(1., col(theme().dim)));
            }
        }
    }

    pub(super) fn shortcuts(&mut self, ui: &Ui, s: &mut Settings) {
        if ui.memory(|m| m.focused().is_some()) || eframe::egui::Popup::is_any_open(ui.ctx()) {
            return;
        }
        ui.input_mut(|i| {
            let mut shortcut = |key, shift| {
                let m = Modifiers {
                    shift,
                    ..Modifiers::COMMAND
                };
                i.consume_key(m, key)
                    || i.consume_key(
                        Modifiers {
                            shift,
                            ..Modifiers::CTRL
                        },
                        key,
                    )
            };
            if shortcut(Key::Z, true) || shortcut(Key::Y, false) {
                self.history_request = Some(true);
            } else if shortcut(Key::Z, false) {
                self.history_request = Some(false);
            } else if shortcut(Key::A, false) {
                self.selection = (0..s.bands.len()).collect();
            } else if i.modifiers.is_none() {
                if i.consume_key(Modifiers::NONE, Key::Delete) || i.consume_key(Modifiers::NONE, Key::Backspace) {
                    self.delete(s, &self.selection.clone());
                } else if i.consume_key(Modifiers::NONE, Key::Escape) {
                    self.selection.clear();
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    fn axes() -> Axes {
        Axes {
            rect: Rect::from_min_size(Pos2::ZERO, vec2(1000., 500.)),
            range: 12.,
        }
    }

    #[test]
    fn click_regions_and_alt_defaults() {
        let a = axes();
        for (x, y, shape) in [
            (59., 499., Shape::LowCut),
            (941., 499., Shape::HighCut),
            (500., 461., Shape::Notch),
            (60., 460., Shape::Bell),
            (940., 460., Shape::Bell),
        ] {
            let b = a.new_band(pos2(x, y), 48000., true);
            assert_eq!(b.f.shape, shape);
            assert_eq!(b.dynamic, shape == Shape::Bell);
            assert_eq!(b.range, if b.dynamic { -6. } else { 0. });
            if !b.dynamic {
                assert_eq!(b.f.gain, 0.);
            }
        }
        let b = a.new_band(pos2(500., 25.), 48000., false);
        assert_eq!(b.f.gain, 12.);
        assert!(!b.dynamic);
        assert_eq!(a.new_band(pos2(1000., 5.), 48000., false).f.hz, 23520.);
    }

    #[test]
    fn drag_across_shapes_scale_fine_and_ctrl_q_only() {
        let a = axes();
        let mut s = Settings {
            bands: vec![Band::default(); 2],
            scale: 50.,
            ..Default::default()
        };
        s.bands[1].f.shape = Shape::Notch;
        a.drag(&mut s, &[0, 1], 48000., vec2(100., -60.), Modifiers::NONE);
        assert!((s.bands[0].f.hz - 1000. * 3000f64.powf(0.1)).abs() < 0.001);
        assert_eq!(s.bands[0].f.gain, 6.4);
        assert_eq!(s.bands[1].f.q, 2.);
        let first = s.bands[0].f;
        a.drag(&mut s, &[0], 48000., vec2(200., -60.), Modifiers::CTRL);
        assert_eq!(s.bands[0].f, Filter { q: 2., ..first });
        a.drag(&mut s, &[0], 48000., vec2(0., 60.), Modifiers::SHIFT);
        assert!((s.bands[0].f.gain - 5.76).abs() < 1e-8);
    }

    #[test]
    fn wheel_amounts_and_modifier_priority() {
        let mut b = Band::default();
        wheel(&mut b, 300., Modifiers::NONE);
        assert_eq!(b.f.q, 2.);
        wheel(&mut b, 40., Modifiers::CTRL);
        wheel(&mut b, 40., Modifiers::CTRL | Modifiers::SHIFT);
        assert_eq!(b.f.gain, 2.4);
        wheel(&mut b, -40., Modifiers::CTRL | Modifiers::ALT);
        assert_eq!(b.range, -2.);
        assert!(b.dynamic);
        wheel(&mut b, 40., Modifiers::ALT);
        assert!(!b.dynamic);
        b.f.shape = Shape::LowCut;
        wheel(&mut b, 300., Modifiers::ALT | Modifiers::SHIFT);
        assert!((b.f.q - 2. * 0.2f64.exp2()).abs() < 1e-8);
    }

    #[test]
    fn selections_and_limit() {
        let mut e = Editor::default();
        let mut s = Settings {
            bands: vec![Band::default(); 3],
            ..Default::default()
        };
        e.click_handle(&mut s, 1, Modifiers::NONE, false);
        e.click_handle(&mut s, 0, Modifiers::COMMAND, false);
        assert_eq!(e.targets(1), [1, 0]);
        assert_eq!(e.targets(2), [2]);
        e.click_handle(&mut s, 1, Modifiers::CTRL, false);
        assert_eq!(e.selection, [0]);
        e.click_handle(&mut s, 2, Modifiers::ALT, false);
        assert!(!s.bands[2].on);
        e.click_space(&mut s, Band::default(), Modifiers::NONE, 0., false);
        assert!(e.selection.is_empty());
        assert_eq!(s.bands.len(), 3);
        e.click_space(&mut s, Band::default(), Modifiers::NONE, 1., false);
        assert_eq!(e.selection, [3]);
        e.delete(&mut s, &[0, 2]);
        assert_eq!(e.selection, [1]);
        s.bands.resize(100, Band::default());
        e.click_space(&mut s, Band::default(), Modifiers::COMMAND, 3., false);
        assert_eq!(s.bands.len(), 100);
        assert_eq!(e.status.unwrap().0, "RL-EQ holds 100 bands at most.");
    }
}
