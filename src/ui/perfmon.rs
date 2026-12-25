//! Live device usage, latency and parking status.
use super::style::{col, dim_text, theme};
use super::{App, Channel, Cmd, DevLoc};
use crate::device::{self, Device, DeviceRef, Live};
use crate::model::PluginDesc;
use eframe::egui::{self, Align, Layout, Sense, vec2};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

const PARK_TIP: &str = "A track whose input and output have been silent for 30 seconds stops running its plugins, so they use no CPU. The first sound wakes them at once.";
const COLUMNS: [&str; 7] = ["CPU", "On", "Name", "Type", "Where", "Latency", "Status"];
const INVALID_TIP: &str = "This device put out samples that are not valid numbers. They were removed before anything else could read them. Switch the device off and on to load it again.";

struct Sample {
    // Reserve the address until the next sample without keeping an unloaded plugin alive.
    _instance: Weak<Device>,
    ns: u64,
    percent: f32,
}

/// Samples survive closing the window so reopening includes the intervening time.
pub(super) struct State {
    pub open: bool,
    last: Instant,
    samples: HashMap<usize, Sample>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            open: false,
            last: Instant::now(),
            samples: HashMap::new(),
        }
    }
}

impl State {
    fn sample(&mut self, now: Instant, chans: &[Channel]) {
        let elapsed = now.duration_since(self.last);
        if elapsed < Duration::from_millis(500) {
            return;
        }
        let mut next = HashMap::with_capacity(self.samples.len());
        for ch in chans {
            device::for_each(&ch.live, &mut |d| {
                let key = Arc::as_ptr(d) as usize;
                let ns = d.busy_ns.load(Ordering::Relaxed);
                let delta = self.samples.get(&key).map_or(0, |prev| ns.saturating_sub(prev.ns));
                next.insert(
                    key,
                    Sample {
                        _instance: Arc::downgrade(d),
                        ns,
                        percent: (delta as f64 / elapsed.as_nanos() as f64 * 100.0) as f32,
                    },
                );
            });
        }
        self.samples = next;
        self.last = now;
    }

    fn percent(&self, device: Option<&DeviceRef>) -> f32 {
        device
            .and_then(|d| self.samples.get(&(Arc::as_ptr(d) as usize)))
            .map_or(0.0, |s| s.percent)
    }
}

fn device_type(path: &str) -> &'static str {
    if path.starts_with("builtin:") {
        "Built-in"
    } else if device::is_vst3_path(path) {
        "VST3"
    } else if path
        .as_bytes()
        .last_chunk::<5>()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(b".clap"))
    {
        "CLAP"
    } else {
        "VST2"
    }
}

struct Row<'a> {
    loc: DevLoc,
    desc: &'a PluginDesc,
    instance: Option<&'a DeviceRef>,
    location: String,
    parked: bool,
}

impl Row<'_> {
    fn status(&self) -> &'static str {
        if self.instance.is_none() {
            "Off"
        } else if self.invalid_blocks() > 0 {
            "Invalid audio"
        } else if self.parked {
            "Parked"
        } else {
            ""
        }
    }

    fn invalid_blocks(&self) -> u64 {
        self.instance.map_or(0, |d| d.invalid.blocks.load(Ordering::Relaxed))
    }

    /// Returns true if this row's power switch changed.
    fn show(&self, ui: &mut egui::Ui, percent: f32, rate: f64, right: f32) -> bool {
        ui.horizontal(|ui| {
            bar(ui, vec2(60.0, 10.0), percent / 25.0, false);
            number(ui, LOAD_W, format!("{percent:.1} %"));
        });
        let mut on = self.desc.enabled;
        let toggled = ui.add(egui::Checkbox::without_text(&mut on)).changed();
        ui.label(&self.desc.name);
        ui.label(device_type(&self.desc.path));
        ui.label(&self.location);
        number(ui, LATENCY_W, self.latency(rate));
        let status = last(ui, self.status(), right);
        let invalid = self.invalid_blocks();
        if invalid > 0 {
            status.on_hover_text(format!("{INVALID_TIP}\nAudio blocks affected: {invalid}"));
        }
        ui.end_row();
        toggled
    }

    fn latency(&self, rate: f64) -> String {
        match self.instance {
            Some(d) => format!("{:.1} ms", d.imp.latency_samples() as f64 / rate * 1000.0),
            None => "-".into(),
        }
    }
}

fn rows(chans: &[Channel], mut visit: impl FnMut(Row<'_>)) {
    for (strip, ch) in chans.iter().enumerate() {
        let parked = ch.meter.parked.load(Ordering::Relaxed);
        for (dev, (desc, live)) in ch.s.plugins.iter().zip(&ch.live).enumerate() {
            let loc = DevLoc {
                strip,
                dev,
                chain: None,
            };
            let location = format!("{} · {}", ch.s.name, desc.name);
            if let Some(chains) = &desc.chains {
                let Live::Rack(slots) = live else { continue };
                for (i, (chain, devices)) in chains.iter().zip(slots).enumerate() {
                    for (j, (inner, instance)) in chain.plugins.iter().zip(devices).enumerate() {
                        visit(Row {
                            loc: DevLoc {
                                chain: Some((i, j)),
                                ..loc
                            },
                            desc: inner,
                            instance: instance.as_ref(),
                            location: format!("{location} · {}", inner.name),
                            parked,
                        });
                    }
                }
            } else {
                let instance = if let Live::Dev(d) = live { Some(d) } else { None };
                visit(Row {
                    loc,
                    desc,
                    instance,
                    location,
                    parked,
                });
            }
        }
    }
}

/// Widths of the number cells: the widest load ("100.0 %") and latency ("1000.0 ms").
const LOAD_W: f32 = 52.0;
const LATENCY_W: f32 = 70.0;
/// Space between the table's columns, so no cell runs into the next one.
const COLUMN_GAP: f32 = 18.0;

/// `text` right-aligned in a cell `width` wide: a column of numbers lines up on its units.
fn number(ui: &mut egui::Ui, width: f32, text: impl Into<egui::WidgetText>) {
    let height = ui.spacing().interact_size.y;
    ui.allocate_ui_with_layout(vec2(width, height), Layout::right_to_left(Align::Center), |ui| {
        // The whole width, or the grid would count only the text and overlap the next column.
        ui.set_min_width(width);
        ui.label(text)
    });
}

/// The last cell of a row reaches `right`, the visible edge of the table's area, so the row
/// stripes run the whole width.
fn last(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>, right: f32) -> egui::Response {
    let label = ui.label(text);
    let rest = right - ui.cursor().left();
    if rest > 0.0 {
        ui.allocate_space(vec2(rest, 0.0));
    }
    label
}

fn bar(ui: &mut egui::Ui, size: egui::Vec2, fraction: f32, hot: bool) {
    let t = theme();
    let (mut rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, 1.0, col(t.field));
    rect.set_width(size.x * fraction.clamp(0.0, 1.0));
    ui.painter()
        .rect_filled(rect, 1.0, col(if hot { t.orange } else { t.teal }));
}

pub(super) fn show(app: &mut App, ui: &mut egui::Ui) {
    if !app.top_ui.monitor.open {
        return;
    }
    let rate = app.rate_block().0;
    let load = app.engine.cpu.get();
    let state = &mut app.top_ui.monitor;
    state.sample(Instant::now(), &app.chans);
    let mut open = state.open;
    let mut toggle = None;
    egui::Window::new("Performance Monitor")
        .open(&mut open)
        .collapsible(false)
        .default_size(vec2(760.0, 420.0))
        .show(ui.ctx(), |ui| {
            ui.horizontal(|ui| {
                ui.label("CPU");
                bar(ui, vec2(160.0, 12.0), load, load >= 0.9);
                ui.label(format!("{:.0} %", load * 100.0));
                ui.add_space(20.0);
                if ui
                    .checkbox(&mut app.sess.park, "Park idle plugins")
                    .on_hover_text(PARK_TIP)
                    .changed()
                {
                    app.dirty = true;
                }
            });
            ui.separator();
            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .min_scrolled_width(64.0)
                .min_scrolled_height(64.0)
                .show(ui, |ui| {
                    // The scroll area's visible right edge (its content may scroll wider).
                    let right = ui.clip_rect().right() - ui.spacing().item_spacing.x;
                    egui::Grid::new("device_usage")
                        .num_columns(7)
                        .striped(true)
                        .spacing(vec2(COLUMN_GAP, ui.spacing().item_spacing.y))
                        .show(ui, |ui| {
                            let [cpu, on, name, kind, place, latency, status] = COLUMNS;
                            for heading in [cpu, on, name, kind, place] {
                                ui.label(dim_text(heading));
                            }
                            number(ui, LATENCY_W, dim_text(latency));
                            last(ui, dim_text(status), right);
                            ui.end_row();
                            rows(&app.chans, |row| {
                                if row.show(ui, state.percent(row.instance), rate, right) {
                                    toggle = Some(row.loc);
                                }
                            });
                        });
                });
        });
    state.open = open;
    if let Some(loc) = toggle {
        app.queue(Cmd::ToggleDev(loc));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BUILTIN_LIMITER, BUILTIN_UTILITY, ChainDesc, Session};

    fn session_with_rack() -> App {
        let mut session = Session::default();
        let mut rack = PluginDesc::rack();
        rack.name = "Bus".into();
        let chains = rack.chains.as_mut().unwrap();
        chains.push(ChainDesc::new("Parallel"));
        let mut off = PluginDesc::builtin("effect.CLAP", "Bypassed");
        off.enabled = false;
        chains[0].plugins = vec![PluginDesc::builtin(BUILTIN_LIMITER, "Limiter"), off];
        let utility = PluginDesc::builtin(BUILTIN_UTILITY, "Utility");
        chains[1].plugins.push(utility.clone());
        session.strips[0].name = "Drums".into();
        session.strips[0].plugins = vec![utility.clone(), rack];
        session.strips[1].name = "Bass".into();
        session.strips[1].plugins.push(utility);
        let mut app = App::blank(session);
        for ch in &mut app.chans {
            ch.live = device::load_chain_active(&ch.s.plugins, true, 48000.0, 64, &mut vec![]);
        }
        app
    }

    #[test]
    fn rows_follow_strip_rack_and_chain_order_including_unloaded_devices() {
        let app = session_with_rack();
        app.chans[0].meter.parked.store(true, Ordering::Relaxed);
        let mut result = Vec::new();
        rows(&app.chans, |r| {
            result.push((r.location.clone(), r.loc, r.status(), r.latency(48000.0)));
        });
        let expected = [
            ("Drums · Utility", 0, 0, None, "Parked", "0.0 ms"),
            ("Drums · Bus · Limiter", 0, 1, Some((0, 0)), "Parked", "1.5 ms"),
            ("Drums · Bus · Bypassed", 0, 1, Some((0, 1)), "Off", "-"),
            ("Drums · Bus · Utility", 0, 1, Some((1, 0)), "Parked", "0.0 ms"),
            ("Bass · Utility", 1, 0, None, "", "0.0 ms"),
        ];
        assert_eq!(
            result,
            expected.map(|(name, strip, dev, chain, status, latency)| {
                (
                    name.to_owned(),
                    DevLoc { strip, dev, chain },
                    status,
                    latency.to_owned(),
                )
            })
        );
        // Only the device that did it is named, parked or not.
        let Live::Rack(cs) = &app.chans[0].live[1] else {
            panic!()
        };
        let limiter = cs[0][0].as_ref().unwrap();
        limiter.invalid.blocks.fetch_add(1, Ordering::Relaxed);
        let mut status = Vec::new();
        rows(&app.chans, |r| status.push(r.status()));
        assert_eq!(status, ["Parked", "Invalid audio", "Off", "Parked", ""]);
        for (path, kind) in [
            ("builtin:gate", "Built-in"),
            ("", "VST2"),
            ("日本語.so", "VST2"),
            ("Gate.vSt3", "VST3"),
            ("Gate.CLAP", "CLAP"),
        ] {
            assert_eq!(device_type(path), kind);
        }
    }

    #[test]
    fn samples_are_unsmoothed_wall_time_shares_and_do_not_keep_devices_alive() {
        let mut app = session_with_rack();
        let Live::Rack(cs) = &app.chans[0].live[1] else {
            panic!()
        };
        let d = cs[0][0].as_ref().unwrap();
        let sample = &mut app.top_ui.monitor;
        let start = sample.last;
        let at = |ms| start + Duration::from_millis(ms);
        d.busy_ns.store(30_000_000, Ordering::Relaxed);
        sample.sample(at(500), &app.chans);
        assert_eq!(sample.percent(Some(d)), 0.0);
        assert_eq!(sample.samples.len(), 4);
        d.busy_ns.store(80_000_000, Ordering::Relaxed);
        sample.sample(at(999), &app.chans);
        assert_eq!(sample.percent(Some(d)), 0.0);
        sample.sample(at(1000), &app.chans);
        assert_eq!(sample.percent(Some(d)), 10.0);
        d.busy_ns.store(120_000_000, Ordering::Relaxed);
        sample.sample(at(5000), &app.chans);
        assert_eq!(sample.percent(Some(d)), 1.0);
        sample.sample(at(5500), &app.chans);
        assert_eq!(sample.percent(Some(d)), 0.0);
        let weak = Arc::downgrade(d);
        app.chans.clear();
        assert!(weak.upgrade().is_none());
        sample.sample(at(6000), &app.chans);
        assert!(sample.samples.is_empty());
    }

    #[test]
    fn columns_stay_apart_numbers_align_right_and_stripes_reach_the_edge() {
        let mut app = session_with_rack();
        app.top_ui.monitor.open = true;
        let ctx = egui::Context::default();
        // The app's fonts and text sizes, which set the columns' widths.
        crate::ui::style::apply(&ctx);
        let mut out = None;
        for k in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 700.0))),
                time: Some(k as f64 * 0.05),
                ..Default::default()
            };
            let mut o = ctx.run_ui(input, |ui| show(&mut app, ui));
            o.textures_delta.clear();
            out = Some(o);
        }
        let out = out.unwrap();
        let mut texts: Vec<(String, egui::Rect)> = Vec::new();
        let mut fills: Vec<egui::Rect> = Vec::new();
        for c in &out.shapes {
            match &c.shape {
                egui::Shape::Text(t) => {
                    texts.push((t.galley.text().to_owned(), t.galley.rect.translate(t.pos.to_vec2())))
                }
                // Additive colours (the stripes in egui's default look) have no alpha.
                egui::Shape::Rect(r) if r.fill != egui::Color32::TRANSPARENT => fills.push(r.rect),
                _ => {}
            }
        }
        // The table: rows from the headings down, by their text's centre line.
        let top = texts.iter().find(|(t, _)| t == "Latency").expect("headings").1.top() - 2.0;
        let mut rows: Vec<Vec<&(String, egui::Rect)>> = Vec::new();
        for text in texts.iter().filter(|(_, r)| r.top() >= top) {
            match rows
                .iter_mut()
                .find(|row| (row[0].1.center().y - text.1.center().y).abs() < 3.0)
            {
                Some(row) => row.push(text),
                None => rows.push(vec![text]),
            }
        }
        assert_eq!(rows.len(), 6, "{rows:?}");
        for row in &mut rows {
            row.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
            for pair in row.windows(2) {
                let gap = pair[1].1.left() - pair[0].1.right();
                assert!(
                    gap >= 12.0,
                    "{:?} and {:?} are {gap} apart: {row:?}",
                    pair[0].0,
                    pair[1].0
                );
            }
        }
        // Each number column ends on one edge, the heading's included.
        let edges = |pick: &dyn Fn(&str) -> bool| {
            let x: Vec<f32> = texts
                .iter()
                .filter(|(t, r)| r.top() >= top && pick(t))
                .map(|(_, r)| r.right())
                .collect();
            assert!(x.len() >= 5, "{x:?}");
            assert!(x.iter().all(|e| (e - x[0]).abs() < 0.5), "{x:?}");
        };
        edges(&|t| t.ends_with(" %"));
        edges(&|t| t.ends_with(" ms") || t == "-" || t == "Latency");
        // The stripes run under the whole width of the table's area.
        let window = fills
            .iter()
            .copied()
            .max_by(|a, b| a.area().total_cmp(&b.area()))
            .unwrap();
        let stripes: Vec<&egui::Rect> = fills
            .iter()
            .filter(|r| r.top() >= top && r.height() < 30.0 && r.width() > 200.0)
            .collect();
        assert!(!stripes.is_empty());
        for s in stripes {
            assert!(
                s.right() >= window.right() - 24.0,
                "a stripe ends at {} of {window:?}",
                s.right()
            );
        }
    }
}
