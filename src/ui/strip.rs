//! One mixer strip of any kind, and the MIDI Map Mode overlay.
//! Spec: `ui-strip`, `midi` section 2.6.
use super::style::{bold, col, col_a, elide, is_light, mix, mono, theme};
use super::topbar::menu_item;
use super::widgets::{self, BoxOut, TEXT_PT};
use super::{Action, App, Cmd, bubble, ops};
use crate::audio::programs::{self, Dir, OWN_DEVICE};
use crate::dsp::gain::{FADER_UNITY, fader_db, fader_pos};
use crate::model::{DB_OFF, Input, Kind, Out, PALETTE, Strip, Target};
use eframe::egui;
use egui::{Align2, Color32, Id, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, pos2, vec2};
use std::hash::{DefaultHasher, Hash, Hasher};

/// State owned by this module.
#[derive(Default)]
pub struct State {
    /// Strip whose rename field already got the keyboard focus.
    rename_focused: Option<usize>,
}

/// Width of a Track, Group or Return strip.
pub const STRIP_W: f32 = 74.0;
/// Width of the Master strip.
pub const MASTER_W: f32 = 92.0;

/// Clip mark colour.
const CLIP_RED: Color32 = Color32::from_rgb(255, 60, 40);
/// Size of the strip name (14 pt in Source Sans 3).
const NAME_PT: f32 = 12.25;
/// Size of the loudness value (12 pt), and of its unit.
const LUFS_PT: f32 = 10.5;
const LUFS_UNIT_PT: f32 = 8.75;

/// Meter colour below -6 dB: neutral, because colours name the sources.
fn meter_colour(t: &crate::model::Theme) -> Color32 {
    if is_light(t) {
        Color32::from_rgb(122, 106, 148)
    } else {
        Color32::from_rgb(207, 196, 230)
    }
}

/// Corner radius of the meter bars.
const METER_ROUND: f32 = 1.5;

/// Radius of a fader's bubble.
pub(super) const BUBBLE_R: f32 = 17.0;
/// Size of the value in the bubble (12 pt).
pub(super) const BUBBLE_PT: f32 = 10.5;

/// Shared by all strips in one frame, including the Master and Returns.
#[derive(Clone, Copy)]
pub(super) struct SendBand {
    expanded: bool,
    height: f32,
    returns: usize,
}

impl SendBand {
    pub(super) fn new(returns: usize, expanded: bool) -> Self {
        let height = if expanded {
            30.0 * returns.div_ceil(2) as f32 + 8.0
        } else {
            17.0 * returns as f32 + 6.0
        };
        Self {
            expanded,
            height: height.max(30.0),
            returns,
        }
    }
}

/// The geometry recipe of ui-strip 2.1 for a strip drawn in `rect` with `n_ret` Returns.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub header: Rect,
    pub cap_in: Pos2,
    pub in1: Rect,
    pub in2: Rect,
    pub cap_out: Pos2,
    pub out1: Rect,
    pub out2: Rect,
    pub s0: f32,
    pub b: f32,
    pub vol: Rect,
    pub pan: Rect,
    pub lufs: Rect,
    /// Where the fader takes the pointer.
    pub fader: Rect,
    /// x of the fader's rail.
    pub cx: f32,
    /// Left x of the first meter bar.
    pub xm: f32,
    /// The centre of the bubble moves over `h`, from `fb` (-inf) up to `top` (+6 dB).
    pub top: f32,
    pub fb: f32,
    pub h: f32,
    pub power: Rect,
    pub solo: Rect,
}

impl Geo {
    /// Compact strip layout.
    pub fn new(rect: Rect, n_ret: usize) -> Geo {
        Self::with_band(rect, SendBand::new(n_ret, false))
    }

    fn with_band(rect: Rect, band: SendBand) -> Geo {
        let (x0, y0, x1, y1) = (rect.min.x, rect.min.y, rect.max.x, rect.max.y);
        let w = x1 - x0;
        let r = |a: f32, b: f32, c: f32, d: f32| Rect::from_min_max(pos2(a, b), pos2(c, d));
        let yy = y0 + 22.0;
        let s0 = y0 + 128.0;
        let b = s0 + band.height;
        let e = if band.expanded { 6.0 } else { 0.0 };
        let low = y1 - 12.0;
        let top = b + 52.0 + e;
        let fb = y1 - 2.0 - BUBBLE_R;
        let half = (w - 9.0) / 2.0;
        let vol = r(x0 + 3.0, b + 2.0 + e / 2.0, x0 + 3.0 + half, b + 17.0 + e / 2.0);
        let pan = r(x1 - 3.0 - half, vol.min.y, x1 - 3.0, vol.max.y);
        // The Master has no buttons beside its fader: its rail is in the middle.
        let (cx, beside) = if w > STRIP_W {
            (x0 + w / 2.0, 6.5)
        } else {
            (x0 + 30.0, 2.5)
        };
        let xm = cx + BUBBLE_R + beside;
        let px = x1 - 16.5;
        Geo {
            x0,
            y0,
            x1,
            y1,
            header: r(x0, y0, x1, y0 + 18.0),
            cap_in: pos2(x0 + 4.0, yy),
            in1: r(x0 + 3.0, yy + 13.0, x1 - 3.0, yy + 29.0),
            in2: r(x0 + 3.0, yy + 31.0, x1 - 3.0, yy + 47.0),
            cap_out: pos2(x0 + 4.0, yy + 52.0),
            out1: r(x0 + 3.0, yy + 65.0, x1 - 3.0, yy + 81.0),
            out2: r(x0 + 3.0, yy + 83.0, x1 - 3.0, yy + 99.0),
            s0,
            b,
            vol,
            pan: if band.expanded {
                Rect::from_center_size(pan.center(), vec2(22.0, 22.0))
            } else {
                pan
            },
            lufs: r(x0 + 3.0, b + 20.0 + e, x1 - 3.0, b + 34.0 + e),
            fader: r(cx - BUBBLE_R - 1.0, top - BUBBLE_R, xm + 7.0, y1 - 2.0),
            cx,
            xm,
            top,
            fb,
            h: fb - top,
            power: r(px, low - 36.0, px + 14.0, low - 22.0),
            solo: r(px, low - 16.0, px + 14.0, low - 2.0),
        }
    }

    /// Top of send row `i`.
    pub fn row(&self, i: usize) -> f32 {
        self.s0 + 17.0 * i as f32
    }

    /// Fill bar of send row `i`.
    pub fn send_bar(&self, i: usize) -> Rect {
        let y = self.row(i);
        Rect::from_min_max(pos2(self.x0 + 14.0, y), pos2(self.x1 - 4.0, y + 14.0))
    }

    fn send_knob(&self, i: usize) -> Rect {
        // Leave room for the letter on the left of each half-strip.
        let column_width = (self.x1 - self.x0) / 2.0;
        let x = self.x0 + column_width * (i % 2 + 1) as f32 - 14.0;
        let y = self.s0 + 30.0 * (i / 2) as f32 + 13.0;
        Rect::from_center_size(pos2(x, y), vec2(24.0, 24.0))
    }

    /// Post/Pre button of Return `i` on the Master (staggered left/right).
    pub fn post_pre(&self, i: usize) -> Rect {
        let x = self.x0 + 4.0 + 40.0 * (i % 2) as f32;
        Rect::from_min_size(pos2(x, self.row(i)), vec2(36.0, 14.0))
    }

    /// y of a fader position (0..=1).
    pub fn pos_y(&self, pos: f32) -> f32 {
        self.fb - pos * self.h
    }

    /// Meter bar `k` (0 left, 1 right).
    pub fn meter_bar(&self, k: usize) -> Rect {
        let x = self.xm + 4.0 * k as f32;
        Rect::from_min_max(pos2(x, self.top), pos2(x + 3.0, self.fb))
    }
}

/// Value text of a volume or send: "-inf" at or below -70 dB, else one decimal.
pub fn db_text(db: f32) -> String {
    if db <= DB_OFF {
        "-inf".to_string()
    } else {
        format!("{db:.1}")
    }
}

/// Fader tooltip: "{:.1} dB" or "-inf dB".
pub fn db_tip(db: f32) -> String {
    if db <= DB_OFF {
        "-inf dB".to_string()
    } else {
        format!("{db:.1} dB")
    }
}

/// The value in a bubble: whole decibels, with a true minus sign.
fn bubble_text(db: f32) -> String {
    match db.round() as i32 {
        _ if db <= DB_OFF + 0.5 => "\u{2212}∞".to_string(),
        n if n < 0 => format!("\u{2212}{}", -n),
        n => n.to_string(),
    }
}

/// Decibels of a linear peak.
pub(super) fn db_peak(peak: f32) -> f32 {
    if peak > 0.0 { 20.0 * peak.log10() } else { DB_OFF }
}

/// Pan text: "C", "{n}L" or "{n}R" with `n = round(pan * 50)`.
pub fn pan_text(pan: f32) -> String {
    let n = (pan * 50.0).round() as i32;
    match n {
        0 => "C".to_string(),
        n if n < 0 => format!("{}L", -n),
        n => format!("{n}R"),
    }
}

/// LUFS readout: one decimal when finite and above -70, else "-inf".
pub fn lufs_text(l: f32) -> String {
    if l.is_finite() && l > DB_OFF {
        format!("{l:.1}")
    } else {
        "-inf".to_string()
    }
}

/// Channel label (audio-devices 2.8): "None", "{i+1}", "{2p+1}/{2p+2}".
pub fn ch_label(c: Input) -> String {
    match c {
        Input::None => "None".to_string(),
        Input::Mono(i) => format!("{}", i as u32 + 1),
        Input::Stereo(p) => format!("{}/{}", 2 * p as u32 + 1, 2 * p as u32 + 2),
    }
}

/// Choices of a channel popup for a device with `n` channels: the pairs, then (inputs only)
/// every mono channel. The order pairs-first is a choice; the spec names only the contents.
pub fn ch_choices(n: usize, with_mono: bool) -> Vec<Input> {
    let mut v: Vec<Input> = (0..n / 2).map(|p| Input::Stereo(p as u16)).collect();
    if with_mono {
        v.extend((0..n).map(|k| Input::Mono(k as u16)));
    }
    v
}

/// Send bar fill fraction: 0 dB fills the bar, -inf leaves it empty.
pub fn send_frac(db: f32) -> f32 {
    (fader_pos(db).clamp(0.0, 1.0) / FADER_UNITY).clamp(0.0, 1.0)
}

/// dB of a send fill fraction.
pub fn frac_db(frac: f32) -> f32 {
    fader_db(frac.clamp(0.0, 1.0) * FADER_UNITY)
}

/// Meter fill for a linear peak: `None` when at or below -70 dB, else
/// `(fill_top, knee)` where the neutral colour runs from `max(fill_top, knee)` to `fb` and amber from
/// `fill_top` to `knee` when the level is above -6 dB.
pub fn meter_fill(peak: f32, top: f32, fb: f32) -> Option<(f32, f32)> {
    let db = db_peak(peak);
    if db <= DB_OFF {
        return None;
    }
    let h = fb - top;
    let p = fader_pos(db).clamp(0.0, 1.0);
    Some((fb - p * h, fb - 0.735 * h))
}

/// Scale marks: dB values and their y, skipping a mark closer than 9 pt to the last drawn one.
pub fn scale_marks(g: &Geo) -> Vec<(i32, f32)> {
    let mut out: Vec<(i32, f32)> = Vec::new();
    let mut db = 6;
    while db >= -60 {
        let y = g.pos_y(fader_pos(db as f32));
        if out.last().is_none_or(|&(_, ly)| y - ly >= 9.0) {
            out.push((db, y));
        }
        db -= 6;
    }
    out
}

/// Family of a kind for solo and multi-strip editing: tracks and groups, or returns and master.
fn family(k: Kind) -> bool {
    matches!(k, Kind::Track | Kind::Group)
}

/// Colour of the source: the strip's own, or the colour of its Group for a member.
pub(super) fn source_colour(app: &App, i: usize) -> [u8; 3] {
    let s = &app.chans[i].s;
    let c = if s.parent != 0 {
        app.chans
            .iter()
            .find(|c| c.s.id == s.parent && c.s.kind == Kind::Group)
            .map_or(s.color, |g| g.s.color)
    } else {
        s.color
    };
    PALETTE[c % PALETTE.len()]
}

/// Where a caption is drawn: Source Sans 3 has more room above its letters than Hack had.
fn caption(at: Pos2) -> Pos2 {
    at - vec2(0.0, 2.5)
}

/// Letter of a Return: 'A' + index among the Returns.
fn return_letter(app: &App, i: usize) -> char {
    let first = app.n_tracks();
    char::from_u32('A' as u32 + i.saturating_sub(first) as u32).unwrap_or('?')
}

/// The parts of a strip that multi-strip editing propagates (ui-strip 2.13).
#[derive(Clone, PartialEq)]
struct Snap {
    vol: f32,
    pan: f32,
    sends: Vec<f32>,
    active: bool,
    solo: bool,
    input: Input,
    in_dev: String,
    out: Out,
    out_dev: String,
}

impl Snap {
    fn of(s: &Strip) -> Snap {
        Snap {
            vol: s.vol,
            pan: s.pan,
            sends: s.sends.clone(),
            active: s.active,
            solo: s.solo,
            input: s.input,
            in_dev: s.in_dev.clone(),
            out: s.out,
            out_dev: s.out_dev.clone(),
        }
    }
}

/// Applies the change of strip `i` (from `old` to its current state) to the other selected
/// strips of the same family; the Master is never a target.
fn propagate(app: &mut App, i: usize, old: &Snap) {
    let new = Snap::of(&app.chans[i].s);
    if new == *old || !app.sel.contains(&i) || app.sel.len() < 2 {
        return;
    }
    let me = app.chans[i].s.kind;
    let me_audio = me == Kind::Track && !app.chans[i].s.is_midi();
    let others: Vec<usize> = app
        .sel
        .iter()
        .copied()
        .filter(|&j| j != i && j < app.chans.len())
        .collect();
    for j in others {
        let s = &mut app.chans[j].s;
        if s.kind == Kind::Master || family(s.kind) != family(me) {
            continue;
        }
        if new.vol != old.vol {
            let d = fader_pos(new.vol) - fader_pos(old.vol);
            s.vol = fader_db((fader_pos(s.vol) + d).clamp(0.0, 1.0));
        }
        if new.pan != old.pan {
            s.pan = (s.pan + new.pan - old.pan).clamp(-1.0, 1.0);
        }
        for (k, (&n, &o)) in new.sends.iter().zip(old.sends.iter()).enumerate() {
            if n != o
                && let Some(v) = s.sends.get_mut(k)
            {
                let d = fader_pos(n) - fader_pos(o);
                *v = fader_db((fader_pos(*v) + d).clamp(0.0, FADER_UNITY));
            }
        }
        if new.active != old.active {
            s.active = new.active;
        }
        if new.solo != old.solo {
            s.solo = new.solo;
        }
        if me_audio && s.kind == Kind::Track && !s.is_midi() && (new.input != old.input || new.in_dev != old.in_dev) {
            s.input = new.input;
            s.in_dev = new.in_dev.clone();
        }
        if new.out != old.out || new.out_dev != old.out_dev {
            // A Return or a Group cannot be "Sends Only" where the source was a Track: keep it.
            let ok = !(new.out == Out::SendsOnly && s.kind == Kind::Return);
            if ok {
                s.out = new.out;
                s.out_dev = new.out_dev.clone();
            }
        }
    }
    app.touch();
}

/// Channel count of the main device for a channel popup: the running info, or none at all when
/// nothing runs. The original shows these popups empty with "No audio device", for inputs and
/// outputs alike (screens `21-dd-track-inputch`, `21-dd-return-ch`, `21-dd-master-out`);
/// audio-devices 2.8 reads one output pair from the code, the screens win here.
pub fn main_channels(running: Option<(usize, usize)>, is_input: bool) -> usize {
    match running {
        Some((i, o)) => {
            if is_input {
                i
            } else {
                o
            }
        }
        None => 0,
    }
}

/// Channel count of a device for a channel popup. `dev == ""` is the main device.
fn dev_channels(app: &App, dev: &str, is_input: bool) -> usize {
    if dev == OWN_DEVICE {
        return 2;
    }
    if dev.is_empty() {
        let running = app.audio.as_ref().map(|b| {
            let i = b.info();
            (i.in_ch, i.out_ch)
        });
        return main_channels(running, is_input);
    }
    app.strip_sources(is_input)
        .into_iter()
        .find(|d| d.name == dev)
        .map_or(0, |d| d.channels)
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).font(mono(TEXT_PT)).color(col(theme().dim)));
}

/// The popup of a routing combo: at least as wide as the combo, wider when an item needs it;
/// items never wrap (screens 20c, 20d, 21-dd-*: "Enable MIDI inputs in Preferences",
/// "All Channels" and "Sends Only" each stay on one line).
fn combo_popup(resp: &egui::Response, min_w: f32, add: impl FnOnce(&mut egui::Ui)) {
    egui::Popup::menu(resp).width(min_w).show(|ui| {
        ui.set_min_width(min_w);
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        add(ui);
    });
}

fn item(ui: &mut egui::Ui, selected: bool, text: &str) -> bool {
    ui.selectable_label(selected, egui::RichText::new(text).font(mono(TEXT_PT)))
        .clicked()
}

/// A choice made in one of the routing popups.
enum Route {
    Own(Dir),
    Program(Dir, String),
    In(Input, String),
    Ch(Input),
    Midi(u8),
    Out(Out, String),
    OutCh(Input),
}

/// The position and modifiers of the latest press of the primary or secondary button inside
/// `rect` among this frame's events, if any.
pub fn strip_press(events: &[egui::Event], rect: Rect) -> Option<(Pos2, egui::Modifiers)> {
    events.iter().rev().find_map(|e| match e {
        egui::Event::PointerButton {
            pos,
            button,
            pressed: true,
            modifiers,
        } if matches!(button, egui::PointerButton::Primary | egui::PointerButton::Secondary) && rect.contains(*pos) => {
            Some((*pos, *modifiers))
        }
        _ => None,
    })
}

/// Draws strip `i` into `rect` and queues its commands.
pub fn show(app: &mut App, ui: &mut egui::Ui, i: usize, rect: egui::Rect) {
    let band = SendBand::new(app.n_returns(), app.sess.expanded);
    show_in_band(app, ui, i, rect, band);
}

pub(super) fn show_in_band(app: &mut App, ui: &mut egui::Ui, i: usize, rect: Rect, band: SendBand) {
    if i >= app.chans.len() {
        return;
    }
    let t = theme();
    let g = Geo::with_band(rect, band);
    let selected = app.sel.contains(&i);
    let old = (selected && app.sel.len() >= 2).then(|| Snap::of(&app.chans[i].s));
    let sid = app.chans[i].s.id;
    let kind = app.chans[i].s.kind;
    let map_mode = app.map_mode;
    let edit = !map_mode;
    let id = |salt: &'static str| Id::unique(("strip", sid, salt));
    let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(rect));

    // The body takes clicks so the mixer background behind it does not. It is registered
    // first, so it is hovered only where no control of the strip lies on top.
    let body = ui.interact(rect, id("body"), Sense::click());
    // Selection on a press of either button on the header or on the strip's background
    // (strip-ops 2.8). A choice: a press on a control does not select, so dragging a fader of
    // a multiple selection moves them all (ui-strip 2.13). The press event's own position is
    // used: egui forgets `press_origin` when the release comes in the same frame.
    let press = ui.input(|inp| strip_press(&inp.events, rect));
    if let Some((pos, mods)) = press
        && ui.rect_contains_pointer(rect)
        && (g.header.contains(pos) || body.hovered())
    {
        let (shift, ctrl) = (mods.shift, mods.ctrl || mods.command);
        if shift || ctrl {
            ops::select(app, i, shift, ctrl);
        } else {
            app.queue(Cmd::Select(i));
        }
    }
    painter.rect_filled(rect, 0.0, col(if selected { t.strip_sel } else { t.strip_bg }));

    draw_header(app, ui, i, &g);
    draw_routing(app, ui, i, &g, edit, App::strip_sources);
    if let Some((plugin, what)) = crate::device::warning(&app.chans[i].live) {
        // The caption above the input is the one line a strip can spare.
        let line = Rect::from_min_max(pos2(g.x0, g.header.max.y), pos2(g.x1, g.in1.min.y));
        painter.rect_filled(line, 0.0, col(if selected { t.strip_sel } else { t.strip_bg }));
        painter.text(caption(g.cap_in), Align2::LEFT_TOP, &plugin, mono(TEXT_PT), CLIP_RED);
        ui.interact(line, id("warning"), Sense::hover())
            .on_hover_text(format!("{plugin} {what}"));
    }

    // Send band.
    match kind {
        Kind::Track | Kind::Group => {
            let n = app.chans[i].s.sends.len().min(band.returns);
            for k in 0..n {
                let letter = char::from_u32('A' as u32 + k as u32).unwrap_or('?');
                let db = app.chans[i].s.sends[k];
                let id = Id::unique(("strip", sid, "send", k));
                let (rect, change) = if band.expanded {
                    let rect = g.send_knob(k);
                    painter.text(
                        rect.left_center() - vec2(2.0, 0.0),
                        Align2::RIGHT_CENTER,
                        letter,
                        mono(TEXT_PT),
                        col(t.text),
                    );
                    let tip = format!("Send {letter}: {}", db_tip(db));
                    let change = mixer_knob(ui, rect, id, send_frac(db), &tip, false, edit);
                    (rect, change.map(frac_db))
                } else {
                    let rect = g.send_bar(k);
                    painter.text(
                        pos2(g.x0 + 4.0, g.row(k) + 7.0),
                        Align2::LEFT_CENTER,
                        letter,
                        mono(TEXT_PT),
                        col(t.text),
                    );
                    let o = widgets::value_box(ui, id, rect, &db_text(db), Some(send_frac(db)), "dB", edit);
                    (rect, send_edit(db, &o))
                };
                if let Some(v) = change {
                    app.chans[i].s.sends[k] = v;
                    app.touch();
                }
                app.map_ctrls.push((rect, Target::Send(sid, k as u16)));
            }
        }
        Kind::Master => {
            let first = app.n_tracks();
            for k in 0..band.returns {
                let r = first + k;
                let pre = app.chans[r].s.pre;
                if widgets::button(ui, g.post_pre(k), if pre { "Pre" } else { "Post" }, true).clicked() {
                    app.chans[r].s.pre = !pre;
                    app.touch();
                }
            }
        }
        Kind::Return => {}
    }

    // Volume, pan, LUFS.
    let vol = app.chans[i].s.vol;
    let o = widgets::value_box(ui, id("vol"), g.vol, &db_text(vol), None, "dB", edit);
    if let Some(v) = vol_edit(vol, &o) {
        app.chans[i].s.vol = v;
        app.touch();
    }
    let pan = app.chans[i].s.pan;
    let change = if band.expanded {
        let tip = format!("Pan: {}", pan_text(pan));
        mixer_knob(ui, g.pan, id("pan"), (pan + 1.0) * 0.5, &tip, true, edit)
            .map(|frac| (frac * 2.0 - 1.0).clamp(-1.0, 1.0))
    } else {
        let o = widgets::value_box(ui, id("pan"), g.pan, &pan_text(pan), None, "pan", edit);
        pan_edit(pan, &o)
    };
    if let Some(v) = change {
        app.chans[i].s.pan = v;
        app.touch();
    }
    app.map_ctrls.push((g.pan, Target::Pan(sid)));
    draw_lufs(app, ui, i, &g);

    // Fader, scale, meter.
    draw_fader(app, ui, i, &g, edit);

    // Power and solo.
    if kind != Kind::Master {
        if expand_toggle(ui, id("expand"), g.power, band.expanded) {
            app.sess.expanded = !app.sess.expanded;
            app.dirty = true;
        }
        draw_power(app, ui, i, &g, edit);
        draw_solo(app, ui, i, &g, edit);
    }

    if let Some(old) = old {
        propagate(app, i, &old);
    }
}

fn mixer_knob(
    ui: &mut egui::Ui,
    rect: Rect,
    id: Id,
    mut frac: f32,
    tip: &str,
    bipolar: bool,
    edit: bool,
) -> Option<f32> {
    if !edit {
        widgets::paint_knob(ui, rect, frac, bipolar);
        return None;
    }
    let reset = if bipolar { 0.5 } else { 0.0 };
    widgets::knob(ui, rect, id, &mut frac, reset, tip, bipolar)
        .changed()
        .then_some(frac)
}

fn expand_toggle(ui: &mut egui::Ui, id: Id, power: Rect, expanded: bool) -> bool {
    let rect = power.translate(vec2(0.0, -20.0));
    let resp = ui.interact(rect, id, Sense::click()).on_hover_text(if expanded {
        "Compact mixer: sends and pan as boxes"
    } else {
        "Expand mixer: knobs for sends and pan, like Ableton"
    });
    let t = theme();
    let color = col(if resp.hovered() { t.text } else { t.dim });
    let c = rect.center();
    let (tip, base) = if expanded { (1.0, 5.0) } else { (6.0, 2.0) };
    for sign in [-1.0, 1.0] {
        let points = vec![
            c + vec2(0.0, sign * tip),
            c + vec2(-4.0, sign * base),
            c + vec2(4.0, sign * base),
        ];
        ui.painter().add(Shape::convex_polygon(points, color, Stroke::NONE));
    }
    resp.clicked()
}

fn send_edit(db: f32, o: &BoxOut) -> Option<f32> {
    if o.reset {
        return Some(DB_OFF);
    }
    if let Some(v) = o.typed {
        return Some(frac_db(fader_pos(v) / FADER_UNITY));
    }
    (o.drag != 0.0).then(|| frac_db(send_frac(db) + o.drag))
}

fn vol_edit(db: f32, o: &BoxOut) -> Option<f32> {
    if o.reset {
        return Some(0.0);
    }
    if let Some(v) = o.typed {
        return Some(fader_db(fader_pos(v)));
    }
    (o.drag != 0.0).then(|| fader_db((fader_pos(db) + o.drag).clamp(0.0, 1.0)))
}

fn pan_edit(pan: f32, o: &BoxOut) -> Option<f32> {
    let from_pos = |p: f32| (p.clamp(0.0, 1.0) * 2.0 - 1.0).clamp(-1.0, 1.0);
    if o.reset {
        return Some(0.0);
    }
    if let Some(v) = o.typed {
        return Some(from_pos((v / 50.0 + 1.0) / 2.0));
    }
    (o.drag != 0.0).then(|| from_pos((pan + 1.0) / 2.0 + o.drag))
}

/// Room for the name in a strip header: from its left inset (after a group's fold arrow) to
/// the same inset on the right.
fn header_name_width(g: &Geo, kind: Kind) -> f32 {
    let left = if kind == Kind::Group { 15.0 } else { 4.0 };
    (g.header.width() - left - 3.0).max(0.0)
}

fn draw_header(app: &mut App, ui: &mut egui::Ui, i: usize, g: &Geo) {
    let ink = col(theme().text);
    let (sid, kind) = (app.chans[i].s.id, app.chans[i].s.kind);
    let clip = ui.clip_rect();
    let hp = ui.painter().with_clip_rect(clip.intersect(g.header));
    let resp = ui.interact(g.header, Id::unique(("strip", sid, "hdr")), Sense::click_and_drag());
    if super::browser::drag_pointer(ui, g.header).is_some() {
        hp.rect_stroke(g.header, 0.0, Stroke::new(2.0, col(theme().orange)), StrokeKind::Inside);
        let to = super::DevLoc {
            strip: i,
            dev: app.chans[i].s.plugins.len(),
            chain: None,
        };
        super::browser::drop_at(app, ui, to);
    }
    let name = match kind {
        Kind::Return => format!("{} {}", return_letter(app, i), app.chans[i].s.name),
        _ => app.chans[i].s.name.clone(),
    };
    let name_x = if kind == Kind::Group { g.x0 + 15.0 } else { g.x0 + 4.0 };
    // A name longer than the header ends with an ellipsis; the full name shows while renaming.
    let name = elide(ui, &name, bold(NAME_PT), header_name_width(g, kind));
    let renaming = matches!(app.rename, Some((r, _)) if r == i);
    if renaming {
        rename_field(app, ui, i, g);
    } else {
        hp.text(
            pos2(name_x, g.y0 + 10.0),
            Align2::LEFT_CENTER,
            &name,
            bold(NAME_PT),
            ink,
        );
    }
    if resp.double_clicked() {
        app.rename = Some((i, app.chans[i].s.name.clone()));
    }
    if resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        if let Some(p) = ui.ctx().pointer_latest_pos() {
            let ghost = Rect::from_center_size(p, g.header.size());
            let layer = egui::LayerId::new(egui::Order::Tooltip, Id::unique("strip_drag_ghost"));
            let gp = ui.ctx().layer_painter(layer).with_clip_rect(ghost);
            gp.rect_filled(ghost, 5.0, col(theme().strip_sel).gamma_multiply(0.85));
            let nx = ghost.min.x + (name_x - g.x0);
            gp.text(
                pos2(nx, ghost.center().y),
                Align2::LEFT_CENTER,
                &name,
                bold(NAME_PT),
                ink,
            );
        }
    }
    if resp.drag_stopped()
        && let Some(p) = ui.ctx().pointer_latest_pos()
    {
        let (tx, rx) = (app.mixer_ui.tracks_x0, app.mixer_ui.returns_x0);
        let slot = ops::mixer_slot(app, i, p.x, tx, rx);
        app.queue(Cmd::DragDrop(i, slot as f32));
    }
    if kind == Kind::Group {
        let folded = app.chans[i].s.folded;
        let c = pos2(g.x0 + 8.0, g.y0 + 10.0);
        let pts = if folded {
            vec![
                pos2(c.x - 3.0, c.y - 4.0),
                pos2(c.x + 3.0, c.y),
                pos2(c.x - 3.0, c.y + 4.0),
            ]
        } else {
            vec![
                pos2(c.x - 4.0, c.y - 2.0),
                pos2(c.x + 4.0, c.y - 2.0),
                pos2(c.x, c.y + 3.0),
            ]
        };
        hp.add(Shape::convex_polygon(pts, ink, Stroke::NONE));
        let tri = Rect::from_center_size(c, vec2(14.0, 18.0));
        let tr = ui
            .interact(tri, Id::unique(("strip", sid, "fold")), Sense::click())
            .on_hover_text("Fold/unfold group (U)");
        if tr.clicked() {
            app.queue(Cmd::ToggleFold(i));
        }
    }
    context_menu(app, &resp, i, kind);
}

fn rename_field(app: &mut App, ui: &mut egui::Ui, i: usize, g: &Geo) {
    let t = theme();
    let fid = Id::unique(("strip", app.chans[i].s.id, "rename"));
    let first = app.strip_ui.rename_focused != Some(i);
    let escape = widgets::escape_pressed(ui);
    let Some((_, buf)) = app.rename.as_mut() else { return };
    if escape {
        buf.clear();
    }
    if first {
        // Cursor at the end, nothing selected: typing appends (ui-strip 2.3).
        let mut st = egui::text_edit::TextEditState::load(ui.ctx(), fid).unwrap_or_default();
        let n = buf.chars().count();
        st.cursor
            .set_char_range(Some(egui::text_selection::CCursorRange::one(egui::text::CCursor::new(
                n,
            ))));
        st.store(ui.ctx(), fid);
    }
    let te = egui::TextEdit::singleline(buf)
        .id(fid)
        .font(mono(TEXT_PT))
        .text_color(col(t.text))
        .desired_width(g.header.width() - 2.0);
    let r = ui.put(g.header.shrink(1.0), te);
    if first {
        r.request_focus();
        app.strip_ui.rename_focused = Some(i);
    } else if r.lost_focus() || escape {
        app.strip_ui.rename_focused = None;
        app.queue(Cmd::CommitRename(i));
    }
}

fn context_menu(app: &mut App, resp: &egui::Response, i: usize, kind: Kind) {
    let mut pick: Option<Cmd> = None;
    let mut rename = false;
    egui::Popup::context_menu(resp).show(|ui| {
        let tracklike = matches!(kind, Kind::Track | Kind::Group);
        if ui.add(menu_item("Rename\tCtrl+R")).clicked() {
            rename = true;
        }
        if tracklike {
            if ui.add(menu_item("Copy\tCtrl+C")).clicked() {
                pick = Some(Cmd::Action(Action::Copy, 0));
                ui.close();
            }
            if ui.add(menu_item("Paste\tCtrl+V")).clicked() {
                pick = Some(Cmd::Action(Action::Paste, 0));
                ui.close();
            }
            if ui.add(menu_item("Duplicate\tCtrl+D")).clicked() {
                pick = Some(Cmd::Action(Action::Duplicate, 0));
            }
            if ui.add(menu_item("Group Tracks\tCtrl+G")).clicked() {
                pick = Some(Cmd::Action(Action::Group, 0));
            }
            if kind == Kind::Group && ui.add(menu_item("Ungroup Tracks\tCtrl+Shift+G")).clicked() {
                pick = Some(Cmd::UngroupStrip(i));
            }
        }
        if kind != Kind::Master && ui.add(menu_item("Delete\tDel")).clicked() {
            pick = Some(Cmd::DeleteStrip(i));
        }
        ui.separator();
        if let Some(c) = swatches(ui) {
            pick = Some(Cmd::SetColour(i, c));
            ui.close();
        }
        ui.separator();
        if ui.add(menu_item("Insert Audio Track\tCtrl+T")).clicked() {
            pick = Some(Cmd::Action(Action::InsertAudio, 0));
        }
        if ui.add(menu_item("Insert MIDI Track\tCtrl+Shift+T")).clicked() {
            pick = Some(Cmd::Action(Action::InsertMidi, 0));
        }
        if ui.add(menu_item("Insert Return Track\tCtrl+Alt+T")).clicked() {
            pick = Some(Cmd::Action(Action::InsertReturn, 0));
        }
    });
    if rename {
        app.rename = Some((i, app.chans[i].s.name.clone()));
    }
    if let Some(c) = pick {
        app.queue(c);
    }
}

/// Top-left of colour swatch `c` relative to the swatch area: 6/6/2 grid on a 20 x 19 pitch,
/// one point below the area top (measured on `12-ctx-track-header`: swatches at x 37, y 130,
/// 149, 168 under a separator at y 123, next separator at y 189).
pub fn swatch_offset(c: usize) -> egui::Vec2 {
    vec2((c % 6) as f32 * 20.0, (c / 6) as f32 * 19.0 + 1.0)
}

/// Height allocated for the swatch block (three rows; the menu adds its own spacing).
const SWATCH_AREA_H: f32 = 54.0;

/// The 14 colour swatches, 14 x 14. Returns the clicked index.
fn swatches(ui: &mut egui::Ui) -> Option<usize> {
    let (area, _) = ui.allocate_exact_size(vec2(6.0 * 20.0, SWATCH_AREA_H), Sense::hover());
    let mut hit = None;
    for (c, rgb) in PALETTE.iter().enumerate() {
        let r = Rect::from_min_size(area.min + swatch_offset(c), vec2(14.0, 14.0));
        let resp = ui.interact(r, ui.scope_id().with(("swatch", c)), Sense::click());
        ui.painter().rect_filled(r, 2.0, col(*rgb));
        if resp.hovered() {
            ui.painter()
                .rect_stroke(r, 2.0, Stroke::new(1.0, col(theme().text)), StrokeKind::Outside);
        }
        if resp.clicked() {
            hit = Some(c);
        }
    }
    hit
}

/// Render the part of either menu supplied by the program worker. A saved
/// route remains intact when unsupported, with no action offered for it.
fn program_section(app: &App, ui: &mut egui::Ui, i: usize, dir: Dir) -> Option<Route> {
    let view = app.programs();
    if !view.supports(dir) {
        return None;
    }
    let s = &app.chans[i].s;
    let name = programs::device_names(app.chans.iter().map(|c| &c.s), Some((s.id, dir)))
        .into_iter()
        .find(|d| d.win == s.win && d.dir == dir)?
        .name;
    let (label, tip, title, hover) = match dir {
        Dir::Play => (
            format!(r#"Output device "{name}""#),
            format!(
                r#"Programs can play into this track: pick "{name}" as their output, in the program or in the system sound settings."#
            ),
            "PROGRAMS TO HEAR HERE",
            "Plays this program into the track. Click again to put it back on your default output.",
        ),
        Dir::Rec => (
            format!(r#"Input device "{name}""#),
            format!(r#"Programs can record this: pick "{name}" as their microphone or input."#),
            "PROGRAMS THAT RECORD THIS",
            "Makes this the program's microphone. Click again to put it back on your default microphone.",
        ),
    };
    let mut route = None;
    if ui
        .selectable_label(dir.active(s), egui::RichText::new(label).font(mono(TEXT_PT)))
        .on_hover_text(tip)
        .clicked()
    {
        route = Some(Route::Own(dir));
    }
    let mut rows = view.rows.iter().filter(|row| row.dir == dir).peekable();
    if rows.peek().is_some() {
        ui.separator();
        heading(ui, title);
    }
    for row in rows {
        if ui
            .selectable_label(
                row.on.contains(&s.win),
                egui::RichText::new(&row.name).font(mono(TEXT_PT)),
            )
            .on_hover_text(hover)
            .clicked()
        {
            route = Some(Route::Program(dir, row.key.clone()));
        }
    }
    route
}

impl App {
    /// A program toggle edits the session only if its device first has to be enabled.
    pub fn toggle_program(&mut self, i: usize, dir: Dir, key: &str) {
        let Some(row) = self
            .programs()
            .rows
            .iter()
            .find(|r| r.key == key && r.dir == dir)
            .cloned()
        else {
            return;
        };
        let Some(ch) = self.chans.get(i) else { return };
        let s = &ch.s;
        if !self.programs().supports(dir)
            || s.kind == Kind::Master
            || (dir == Dir::Play && (s.kind != Kind::Track || s.is_midi()))
        {
            return;
        }
        if !dir.active(s) && !row.on.contains(&s.win) {
            self.begin_edits();
            dir.select(&mut self.chans[i].s);
            self.identify_strip_devices();
            self.touch_structure();
        }
        let s = &self.chans[i].s;
        self.core.programs.toggle(&row, s.win, &s.name);
    }
}

fn draw_routing(
    app: &mut App,
    ui: &mut egui::Ui,
    i: usize,
    g: &Geo,
    edit: bool,
    sources: fn(&App, bool) -> Vec<crate::audio::Dev>,
) {
    let t = theme();
    let s = &app.chans[i].s;
    let (sid, kind) = (s.id, s.kind);
    let id = |salt: &'static str| Id::unique(("strip", sid, salt));
    let p = ui.painter().with_clip_rect(
        ui.clip_rect()
            .intersect(Rect::from_min_max(pos2(g.x0, g.y0), pos2(g.x1, g.y1))),
    );
    let mut route: Option<Route> = None;
    let is_midi = s.is_midi();

    if kind == Kind::Track {
        let cap = if is_midi { "MIDI From" } else { "Audio From" };
        p.text(caption(g.cap_in), Align2::LEFT_TOP, cap, mono(TEXT_PT), col(t.dim));
        if is_midi {
            let r1 = widgets::combo_frame(ui, id("in1"), g.in1, "All Ins", edit);
            let inputs = app.sess.midi_in.clone();
            combo_popup(&r1, g.in1.width(), |ui| {
                if inputs.is_empty() {
                    ui.label(egui::RichText::new("Enable MIDI inputs in Preferences").font(mono(TEXT_PT)));
                } else {
                    // All ticked inputs are merged (midi 2.8): "All Ins" is the only real choice.
                    item(ui, true, "All Ins");
                    for n in &inputs {
                        item(ui, false, n);
                    }
                }
            });
            let ch = s.midi.unwrap_or(0);
            let label = if ch == 0 {
                "All Channels".to_string()
            } else {
                format!("Ch. {ch}")
            };
            let r2 = widgets::combo_frame(ui, id("in2"), g.in2, &label, edit);
            combo_popup(&r2, g.in2.width(), |ui| {
                if item(ui, ch == 0, "All Channels") {
                    route = Some(Route::Midi(0));
                }
                for c in 1..=16u8 {
                    if item(ui, ch == c, &format!("Ch. {c}")) {
                        route = Some(Route::Midi(c));
                    }
                }
            });
        } else {
            let (input, in_dev) = (s.input, s.in_dev.clone());
            let label = if !in_dev.is_empty() {
                app.programs().collapsed(s, Dir::Play)
            } else if input == Input::None {
                "No Input".to_string()
            } else {
                "Ext. In".to_string()
            };
            let r1 = widgets::combo_frame(ui, id("in1"), g.in1, &label, edit);
            combo_popup(&r1, g.in1.width(), |ui| {
                let keep = if input == Input::None { Input::Stereo(0) } else { input };
                if item(ui, in_dev.is_empty() && input != Input::None, "Ext. In") {
                    route = Some(Route::In(keep, String::new()));
                }
                if item(ui, in_dev.is_empty() && input == Input::None, "No Input") {
                    route = Some(Route::In(Input::None, String::new()));
                }
                route = program_section(app, ui, i, Dir::Play).or(route.take());
                ui.separator();
                heading(ui, "DEVICES");
                for d in sources(app, true) {
                    if item(ui, d.name == in_dev, &d.name) {
                        route = Some(Route::In(keep, d.name.clone()));
                    }
                }
            });
            let r2 = widgets::combo_frame(ui, id("in2"), g.in2, &ch_label(input), edit);
            let app_ref: &App = app;
            combo_popup(&r2, g.in2.width(), |ui| {
                for c in ch_choices(dev_channels(app_ref, &in_dev, true), true) {
                    if item(ui, c == input, &ch_label(c)) {
                        route = Some(Route::Ch(c));
                    }
                }
            });
        }
    }

    let s = &app.chans[i].s;
    let cap = if kind == Kind::Master { "Main Out" } else { "Audio To" };
    p.text(caption(g.cap_out), Align2::LEFT_TOP, cap, mono(TEXT_PT), col(t.dim));
    let (out, out_dev) = (s.out, s.out_dev.clone());
    let pair = match out {
        Out::Ext(c) => Some(c),
        _ => None,
    };
    let pair_rect = if kind == Kind::Master {
        Some(g.out1)
    } else {
        let member = s.parent != 0;
        let master_label = if member { "Group" } else { "Master" };
        let label = match out {
            Out::Master => master_label.to_string(),
            Out::SendsOnly => "Sends Only".to_string(),
            Out::Ext(_) if !out_dev.is_empty() => app.programs().collapsed(s, Dir::Rec),
            Out::Ext(_) => "Ext. Out".to_string(),
        };
        let r1 = widgets::combo_frame(ui, id("out1"), g.out1, &label, edit);
        combo_popup(&r1, g.out1.width(), |ui| {
            // Choosing "Ext. Out" or a device keeps the channel if already Ext, else Ext(None).
            let ext = pair.map_or(Out::Ext(Input::None), Out::Ext);
            if item(ui, out == Out::Master, master_label) {
                route = Some(Route::Out(Out::Master, String::new()));
            }
            if kind == Kind::Track && item(ui, out == Out::SendsOnly, "Sends Only") {
                route = Some(Route::Out(Out::SendsOnly, String::new()));
            }
            if item(ui, pair.is_some() && out_dev.is_empty(), "Ext. Out") {
                route = Some(Route::Out(ext, String::new()));
            }
            route = program_section(app, ui, i, Dir::Rec).or(route.take());
            ui.separator();
            heading(ui, "DEVICES");
            for d in sources(app, false) {
                if item(ui, d.name == out_dev, &d.name) {
                    route = Some(Route::Out(ext, d.name.clone()));
                }
            }
        });
        pair.map(|_| g.out2)
    };
    if let Some(r) = pair_rect {
        let cur = pair.unwrap_or(Input::None);
        let r2 = widgets::combo_frame(ui, id("out2"), r, &ch_label(cur), edit);
        let app_ref: &App = app;
        combo_popup(&r2, r.width(), |ui| {
            for c in ch_choices(dev_channels(app_ref, &out_dev, false), false) {
                if item(ui, c == cur, &ch_label(c)) {
                    route = Some(Route::OutCh(c));
                }
            }
        });
    }

    if let Some(rt) = route {
        let s = &mut app.chans[i].s;
        match rt {
            Route::Program(dir, key) => {
                app.toggle_program(i, dir, &key);
                return;
            }
            Route::Own(dir) => dir.select(s),
            Route::In(c, d) => {
                s.input = c;
                s.in_dev = d;
            }
            Route::Ch(c) => s.input = c,
            Route::Midi(c) => s.midi = Some(c),
            Route::Out(o, d) => {
                s.out = o;
                s.out_dev = d;
            }
            Route::OutCh(c) => s.out = Out::Ext(c),
        }
        app.touch();
    }
}

fn draw_lufs(app: &mut App, ui: &mut egui::Ui, i: usize, g: &Geo) {
    let t = theme();
    let p = ui
        .painter()
        .with_clip_rect(ui.clip_rect().intersect(g.lufs.expand(1.0)));
    let r = g.lufs;
    let l = app.chans[i].meter.lufs.get();
    let cx = r.center().x;
    p.text(
        pos2(cx - 2.0, r.center().y),
        Align2::RIGHT_CENTER,
        lufs_text(l),
        mono(LUFS_PT),
        col(t.text),
    );
    p.text(
        pos2(cx + 1.0, r.center().y),
        Align2::LEFT_CENTER,
        "LUFS",
        mono(LUFS_UNIT_PT),
        col(t.dim),
    );
    let _ = ui
        .interact(r, Id::unique(("strip", app.chans[i].s.id, "lufs")), Sense::hover())
        .on_hover_text("Short-term loudness (LUFS, last 3 seconds, after the fader)");
}

fn draw_fader(app: &mut App, ui: &mut egui::Ui, i: usize, g: &Geo, edit: bool) {
    let t = theme();
    let sid = app.chans[i].s.id;
    let area = Rect::from_min_max(pos2(g.x0, g.y0), pos2(g.x1, g.y1)).intersect(ui.clip_rect());
    let p = ui.painter().with_clip_rect(area);
    if g.h <= 0.0 {
        return;
    }
    let sense = if edit { Sense::click_and_drag() } else { Sense::hover() };
    let resp = ui.interact(g.fader, Id::unique(("strip", sid, "fader")), sense);
    let mut vol = app.chans[i].s.vol;
    if edit && resp.dragged() {
        let dy = resp.drag_delta().y;
        if dy != 0.0 {
            let fine = if ui.input(|inp| inp.modifiers.shift) { 0.25 } else { 1.0 };
            let pos = (fader_pos(vol) - dy / g.h * fine).clamp(0.0, 1.0);
            vol = fader_db(pos);
            app.chans[i].s.vol = vol;
            app.touch();
        }
    }
    if edit && resp.double_clicked() {
        vol = 0.0;
        app.chans[i].s.vol = 0.0;
        app.touch();
    }

    let on = app.chans[i].s.active;
    let disp = app.chans[i].disp;
    let heat = if on { bubble::heat(disp[0].max(disp[1])) } else { 0.0 };
    let aim = bubble::Aim {
        y: g.pos_y(fader_pos(vol)),
        on,
        dragged: resp.dragged(),
        heat,
    };
    let (y, size) = bubble::advance(app, ui, i, g.cx, &aim);
    let strip = if app.sel.contains(&i) { t.strip_sel } else { t.strip_bg };
    let source = source_colour(app, i);

    // Scale. Its lines pass under the bubble, which bends them.
    let bubble_y = y;
    for (db, y) in scale_marks(g) {
        let (line, ink) = if db == 0 {
            (mix(t.off, t.dim, 0.45), t.text)
        } else {
            (t.off, t.dim)
        };
        let half = BUBBLE_R - 1.0;
        // Not through the value.
        let clear = if on {
            (((y - bubble_y).abs() - 4.0) / 5.0).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let line = col(line).gamma_multiply(clear);
        p.hline((g.cx - half)..=(g.cx + half), y, Stroke::new(1.0, line));
        let at = pos2(g.cx - BUBBLE_R - 2.5, y);
        p.text(at, Align2::RIGHT_CENTER, db.abs(), mono(7.5), col(ink));
    }
    // Rail: the source's colour below the bubble. It stops short of the value.
    let gap = BUBBLE_R * if on { 1.0 } else { 0.9 };
    let grey = mix(t.off, t.dim, 0.15);
    for (from, to, colour) in [(g.top, y - gap, grey), (y + gap, g.fb, if on { source } else { grey })] {
        if to > from {
            p.vline(g.cx, from..=to, Stroke::new(3.0, col(colour)));
        }
    }
    // Meter.
    for (k, &peak) in disp.iter().enumerate() {
        let bar = g.meter_bar(k);
        p.rect_filled(bar, METER_ROUND, col(t.field));
        if let Some((ft, knee)) = meter_fill(peak, g.top, g.fb) {
            let below = Rect::from_min_max(pos2(bar.min.x, ft.max(knee)), pos2(bar.max.x, g.fb));
            let round = egui::CornerRadius {
                sw: METER_ROUND as u8,
                se: METER_ROUND as u8,
                ..Default::default()
            };
            p.rect_filled(below, round, meter_colour(&t));
            if ft < knee {
                p.rect_filled(
                    Rect::from_min_max(pos2(bar.min.x, ft), pos2(bar.max.x, knee)),
                    0.0,
                    col(t.amber),
                );
            }
        }
        if peak >= 1.0 {
            p.rect_filled(
                Rect::from_min_max(pos2(bar.min.x, g.top), pos2(bar.max.x, g.top + 3.0)),
                0.0,
                CLIP_RED,
            );
        }
    }
    // Value, then the glass over it.
    let value = bubble_text(vol);
    let ink = if on {
        bubble::look(app, source, strip)
            .ink
            .gamma_multiply((size * 1.4 - 0.4).clamp(0.0, 1.0))
    } else {
        bubble::paint_ring(&p, pos2(g.cx, y), col(t.dim), strip);
        col(t.dim)
    };
    if !on {
        p.text(pos2(g.cx, y), Align2::CENTER_CENTER, &value, bold(BUBBLE_PT), ink);
    }
    let near = egui::Rangef::new(y - 2.0 * BUBBLE_R, y + 2.0 * BUBBLE_R);
    let behind = {
        let mut h = DefaultHasher::new();
        (t, source).hash(&mut h);
        for v in [g.top, g.fb] {
            v.to_bits().hash(&mut h);
        }
        for peak in disp {
            // Only the part of the meter beside the bubble shows in it.
            let fill = meter_fill(peak, g.top, g.fb).map_or(g.fb, |(ft, _)| ft);
            near.clamp(fill).to_bits().hash(&mut h);
            (peak >= 1.0).hash(&mut h);
        }
        if near.min < g.lufs.max.y {
            lufs_text(app.chans[i].meter.lufs.get()).hash(&mut h);
        }
        h.finish()
    };
    // The buttons beside the fader stay out of the glass.
    let right = if app.chans[i].s.kind == Kind::Master {
        g.x1
    } else {
        g.power.min.x - 0.5
    };
    let clip = area.intersect(Rect::everything_left_of(right));
    bubble::cover(app, i, g.cx, clip, heat, strip, behind);
    if on {
        bubble::value(app, pos2(g.cx, y), clip, value, ink);
    }

    // In Map Mode the overlay takes the hover, but the original still shows the value below
    // the fader as soon as the pointer is over it (screen 22b).
    if resp.hovered() || resp.dragged() || (app.map_mode && resp.contains_pointer()) {
        resp.show_tooltip_text(db_tip(vol));
    }
    app.map_ctrls.push((g.fader, Target::Vol(sid)));
}

fn draw_power(app: &mut App, ui: &mut egui::Ui, i: usize, g: &Geo, edit: bool) {
    let t = theme();
    let s = &app.chans[i].s;
    let (sid, kind, on) = (s.id, s.kind, s.active);
    let base = if kind == Kind::Return { t.orange } else { t.cyan };
    let p = ui.painter().with_clip_rect(
        ui.clip_rect()
            .intersect(Rect::from_min_max(pos2(g.x0, g.y0), pos2(g.x1, g.y1))),
    );
    let c = g.power.center();
    let icon = if on {
        let sc = |v: u8| (v as f32 * 0.18 + 0.5) as u8;
        p.circle_filled(c, 7.0, col_a([sc(base[0]), sc(base[1]), sc(base[2])], 46));
        col(base)
    } else {
        let sc = |v: u8| (v as f32 * 0.7 + 0.5) as u8;
        col_a([sc(t.dim[0]), sc(t.dim[1]), sc(t.dim[2])], 179)
    };
    // The ⏻ glyph: a 21-point arc of radius 4.5 open at the top, and a short vertical stroke.
    let gap = 50f32.to_radians();
    let start = -std::f32::consts::FRAC_PI_2 + gap;
    let span = std::f32::consts::TAU - 2.0 * gap;
    let pts: Vec<Pos2> = (0..21)
        .map(|k| {
            let a = start + span * k as f32 / 20.0;
            pos2(c.x + 4.5 * a.cos(), c.y + 4.5 * a.sin())
        })
        .collect();
    p.add(Shape::line(pts, Stroke::new(1.5, icon)));
    p.line_segment([pos2(c.x, c.y - 5.5), pos2(c.x, c.y - 0.5)], Stroke::new(1.5, icon));
    let who = if kind == Kind::Return {
        format!("Return {}", return_letter(app, i))
    } else {
        format!("Track {}", i + 1)
    };
    let state = if on { "on (click to switch off)" } else { "off" };
    let sense = if edit { Sense::click() } else { Sense::hover() };
    let mut resp = ui.interact(g.power, Id::unique(("strip", sid, "power")), sense);
    if !app.map_mode {
        resp = resp.on_hover_text(format!("{who}: {state}"));
    }
    if edit && resp.clicked() {
        app.chans[i].s.active = !on;
        app.touch();
    }
    app.map_ctrls.push((g.power, Target::Active(sid)));
}

fn draw_solo(app: &mut App, ui: &mut egui::Ui, i: usize, g: &Geo, edit: bool) {
    let t = theme();
    let (sid, solo, kind) = (app.chans[i].s.id, app.chans[i].s.solo, app.chans[i].s.kind);
    let (fill, label) = if solo {
        (col(t.solo), Color32::BLACK)
    } else {
        (col(t.off), col(t.text))
    };
    let resp = if edit {
        widgets::button_colored(ui, g.solo, "S", fill, label)
    } else {
        let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(g.solo));
        p.rect_filled(g.solo, 1.0, fill);
        p.text(g.solo.center(), Align2::CENTER_CENTER, "S", mono(TEXT_PT), label);
        ui.interact(g.solo, Id::unique(("strip", sid, "solo")), Sense::hover())
    };
    if edit && resp.clicked() {
        let ctrl = ui.input(|inp| inp.modifiers.ctrl || inp.modifiers.command);
        if ctrl || solo {
            app.chans[i].s.solo = !solo;
        } else {
            for c in app.chans.iter_mut() {
                if family(c.s.kind) == family(kind) {
                    c.s.solo = false;
                }
            }
            app.chans[i].s.solo = true;
        }
        app.touch();
    }
    app.map_ctrls.push((g.solo, Target::Solo(sid)));
}

/// Map Mode: draws the overlay over every control in `app.map_ctrls`, handles arming by
/// click and the "Remove MIDI Mapping" context menu. Does nothing when Map Mode is off.
pub fn map_overlay(app: &mut App, ui: &mut egui::Ui) {
    if !app.map_mode {
        return;
    }
    let strips: Vec<Strip> = app.chans.iter().map(|c| c.s.clone()).collect();
    let ctrls = app.map_ctrls.clone();
    let mut remove: Option<Target> = None;
    for (k, (rect, target)) in ctrls.iter().enumerate() {
        let (rect, target) = (*rect, *target);
        let mapped = app.sess.maps.iter().rev().find(|m| m.target == target).map(|m| m.msg);
        let p = ui.painter();
        let fill = if mapped.is_some() {
            Color32::from_rgba_premultiplied(0x48, 0x52, 0xB4, 0xC8)
        } else {
            Color32::from_rgba_premultiplied(0x20, 0x25, 0x51, 0x5A)
        };
        p.rect_filled(rect, 1.0, fill);
        if let Some(m) = mapped {
            p.text(
                rect.center(),
                Align2::CENTER_CENTER,
                crate::midi::overlay_text(m),
                mono(9.0),
                Color32::WHITE,
            );
        }
        if app.armed == Some(target) {
            p.rect_stroke(
                rect.expand(1.0),
                0.0,
                Stroke::new(2.0, Color32::WHITE),
                StrokeKind::Outside,
            );
        }
        let name = crate::midi::target_name(target, &strips);
        let resp = ui
            .interact(
                rect,
                Id::unique(("map_overlay", k, format!("{target:?}"))),
                Sense::click(),
            )
            .on_hover_text(crate::midi::hover_text(&name, mapped));
        if resp.clicked() {
            app.armed = Some(target);
        }
        egui::Popup::context_menu(&resp).show(|ui| {
            if ui.button("Remove MIDI Mapping").clicked() {
                remove = Some(target);
            }
        });
    }
    if let Some(tg) = remove {
        app.sess.maps.retain(|m| m.target != tg);
        app.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_geo() -> Geo {
        Geo::new(Rect::from_min_max(pos2(0.0, 28.0), pos2(74.0, 620.0)), 4)
    }

    #[test]
    fn send_band_and_knob_geometry() {
        for (returns, compact, expanded) in [
            (0, 30.0, 30.0),
            (1, 30.0, 38.0),
            (2, 40.0, 38.0),
            (4, 74.0, 68.0),
            (5, 91.0, 98.0),
        ] {
            assert_eq!(SendBand::new(returns, false).height, compact);
            assert_eq!(SendBand::new(returns, true).height, expanded);
        }
        let rect = Rect::from_min_max(pos2(0.0, 28.0), pos2(74.0, 620.0));
        let g = Geo::with_band(rect, SendBand::new(5, true));
        assert_eq!(g.send_knob(0).center(), pos2(23.0, 169.0));
        assert_eq!(g.send_knob(1).center(), pos2(60.0, 169.0));
        assert_eq!(g.send_knob(4).center(), pos2(23.0, 229.0));
        assert_eq!(g.send_knob(4).size(), vec2(24.0, 24.0));
        assert_eq!(g.vol.min.y, g.b + 5.0);
        assert_eq!(g.pan.center().y, g.vol.center().y);
        assert_eq!(g.pan.center().x, default_geo().pan.center().x);
        assert_eq!(g.pan.size(), vec2(22.0, 22.0));
        assert_eq!(g.lufs.min.y, g.b + 26.0);
        assert_eq!(g.top, g.b + 58.0);
        assert_eq!(g.power, default_geo().power);
    }

    #[test]
    fn geometry_matches_spec_table() {
        let g = default_geo();
        assert_eq!(g.header, Rect::from_min_max(pos2(0.0, 28.0), pos2(74.0, 46.0)));
        assert_eq!(g.cap_in.y, 50.0);
        assert_eq!((g.in1.min.y, g.in1.max.y), (63.0, 79.0));
        assert_eq!((g.in2.min.y, g.in2.max.y), (81.0, 97.0));
        assert_eq!(g.cap_out.y, 102.0);
        assert_eq!((g.out1.min.y, g.out1.max.y), (115.0, 131.0));
        assert_eq!((g.out2.min.y, g.out2.max.y), (133.0, 149.0));
        assert_eq!([g.row(0), g.row(1), g.row(2), g.row(3)], [156.0, 173.0, 190.0, 207.0]);
        assert_eq!(g.b, 230.0);
        assert_eq!((g.vol.min.x, g.vol.min.y, g.vol.max.y), (3.0, 232.0, 247.0));
        assert_eq!((g.lufs.min.y, g.lufs.max.y), (250.0, 264.0));
        assert_eq!(g.fader, Rect::from_min_max(pos2(12.0, 265.0), pos2(56.5, 618.0)));
        assert_eq!((g.cx, g.h, g.xm), (30.0, 319.0, 49.5));
        // Between the bubble and the buttons, touching neither.
        assert!(g.meter_bar(0).min.x > g.cx + BUBBLE_R && g.meter_bar(1).max.x < g.power.min.x);
        assert_eq!(g.power, Rect::from_min_max(pos2(57.5, 572.0), pos2(71.5, 586.0)));
        assert_eq!((g.solo.min.y, g.solo.max.y), (592.0, 606.0));
        assert_eq!(g.send_bar(0), Rect::from_min_max(pos2(14.0, 156.0), pos2(70.0, 170.0)));
        assert_eq!(g.post_pre(1), Rect::from_min_max(pos2(44.0, 173.0), pos2(80.0, 187.0)));
        // Master: fader shifted by the extra width.
        let m = Geo::new(Rect::from_min_max(pos2(1008.0, 28.0), pos2(1100.0, 620.0)), 4);
        assert_eq!(m.cx, m.header.center().x);
        // R = 2 and R = 5 (measured B values).
        let g2 = Geo::new(Rect::from_min_max(pos2(0.0, 28.0), pos2(74.0, 620.0)), 2);
        assert_eq!(g2.b, 196.0);
        let g5 = Geo::new(Rect::from_min_max(pos2(0.0, 28.0), pos2(74.0, 620.0)), 5);
        assert_eq!(g5.b, 247.0);
    }

    #[test]
    fn fader_position_and_scale() {
        let g = default_geo();
        assert_eq!(g.pos_y(fader_pos(6.0)), 282.0);
        assert!((g.pos_y(fader_pos(0.0)) - 329.85).abs() < 0.1);
        assert!((g.pos_y(fader_pos(-60.0)) - 583.6).abs() < 0.1);
        // At both ends the bubble stays inside the strip, below the loudness.
        for db in [6.0, -70.0] {
            let y = g.pos_y(fader_pos(db));
            assert!(y - BUBBLE_R > g.lufs.max.y && y + BUBBLE_R < g.y1);
            assert!(g.fader.contains(pos2(g.cx, y)));
        }
        let marks = scale_marks(&g);
        let dbs: Vec<i32> = marks.iter().map(|m| m.0).collect();
        assert_eq!(dbs, vec![6, 0, -6, -12, -18, -24, -30, -36, -42, -48, -54, -60]);
        assert!(marks.windows(2).all(|w| w[1].1 - w[0].1 >= 9.0));
        // A short fader drops marks that come closer than 9 pt.
        let small = Geo::new(Rect::from_min_max(pos2(0.0, 28.0), pos2(74.0, 400.0)), 4);
        assert!(scale_marks(&small).len() < 12);
    }

    #[test]
    fn value_texts() {
        assert_eq!(db_text(-70.0), "-inf");
        assert_eq!(db_text(-80.0), "-inf");
        assert_eq!(db_text(0.0), "0.0");
        assert_eq!(db_text(-12.66), "-12.7");
        let short = [6.0, 0.4, 0.0, -0.4, -12.66, -69.0, -69.6, -70.0].map(bubble_text);
        assert_eq!(short, ["6", "0", "0", "0", "−13", "−69", "−∞", "−∞"]);
        assert_eq!(db_tip(-12.66), "-12.7 dB");
        assert_eq!(db_tip(-70.0), "-inf dB");
        assert_eq!(pan_text(0.0), "C");
        assert_eq!(pan_text(0.005), "C");
        assert_eq!(pan_text(0.36), "18R");
        assert_eq!(pan_text(-1.0), "50L");
        assert_eq!(lufs_text(f32::NEG_INFINITY), "-inf");
        assert_eq!(lufs_text(-80.0), "-inf");
        assert_eq!(lufs_text(-14.04), "-14.0");
    }

    #[test]
    fn channel_labels_and_choices() {
        assert_eq!(ch_label(Input::None), "None");
        assert_eq!(ch_label(Input::Mono(0)), "1");
        assert_eq!(ch_label(Input::Stereo(1)), "3/4");
        assert_eq!(ch_choices(2, false), vec![Input::Stereo(0)]);
        assert_eq!(ch_choices(5, false).len(), 2);
        assert_eq!(
            ch_choices(2, true),
            vec![Input::Stereo(0), Input::Mono(0), Input::Mono(1)]
        );
        assert!(ch_choices(0, true).is_empty());
    }

    #[test]
    fn send_mapping() {
        assert_eq!(send_frac(0.0), 1.0);
        assert_eq!(send_frac(-70.0), 0.0);
        assert_eq!(send_frac(6.0), 1.0);
        assert!((frac_db(1.0)).abs() < 1e-5);
        assert_eq!(frac_db(0.0), -70.0);
        let o = BoxOut {
            drag: -1.0,
            ..Default::default()
        };
        assert_eq!(send_edit(0.0, &o), Some(-70.0));
        let o = BoxOut {
            typed: Some(6.0),
            ..Default::default()
        };
        assert!(send_edit(-70.0, &o).unwrap().abs() < 1e-5, "typed sends stop at 0 dB");
        let o = BoxOut {
            reset: true,
            ..Default::default()
        };
        assert_eq!(send_edit(0.0, &o), Some(-70.0));
    }

    #[test]
    fn volume_and_pan_edits() {
        let o = BoxOut {
            reset: true,
            ..Default::default()
        };
        assert_eq!(vol_edit(-20.0, &o), Some(0.0));
        let o = BoxOut {
            typed: Some(-1000.0),
            ..Default::default()
        };
        assert_eq!(vol_edit(0.0, &o), Some(-70.0));
        let o = BoxOut {
            typed: Some(12.0),
            ..Default::default()
        };
        assert!((vol_edit(0.0, &o).unwrap() - 6.0).abs() < 1e-5);
        let o = BoxOut {
            drag: 0.15,
            ..Default::default()
        };
        assert!((vol_edit(0.0, &o).unwrap() - 6.0).abs() < 1e-4);
        let o = BoxOut {
            typed: Some(-25.0),
            ..Default::default()
        };
        assert!((pan_edit(0.0, &o).unwrap() + 0.5).abs() < 1e-6);
        let o = BoxOut {
            typed: Some(100.0),
            ..Default::default()
        };
        assert_eq!(pan_edit(0.0, &o), Some(1.0));
        let o = BoxOut {
            drag: 0.09,
            ..Default::default()
        };
        assert!((pan_edit(0.0, &o).unwrap() - 0.18).abs() < 1e-5);
        let o = BoxOut {
            reset: true,
            ..Default::default()
        };
        assert_eq!(pan_edit(0.4, &o), Some(0.0));
    }

    #[test]
    fn fader_drag_fine_drag_and_reset() {
        let ctx = egui::Context::default();
        let mut app = App::blank(crate::model::Session::default());
        let rect = Rect::from_min_max(pos2(0.0, 28.0), pos2(74.0, 620.0));
        let time = std::cell::Cell::new(0.0);
        let frame = |app: &mut App, events| {
            time.set(time.get() + 0.05);
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 700.0))),
                time: Some(time.get()),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| show(app, ui, 0, rect));
            out.textures_delta.clear();
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let g = Geo::new(rect, app.n_returns());
        // The bubble itself, right of the old handle's reach.
        let at = pos2(g.cx + 12.0, g.pos_y(fader_pos(app.chans[0].s.vol)));
        let to = |dy: f32| vec![egui::Event::PointerMoved(at + vec2(0.0, dy))];
        let pos = |app: &App| fader_pos(app.chans[0].s.vol);
        frame(&mut app, to(0.0));
        frame(&mut app, vec![button(at, true)]);
        // The first move starts the drag; egui then reports every move.
        frame(&mut app, to(20.0));
        let start = pos(&app);
        frame(&mut app, to(60.0));
        assert!((start - pos(&app) - 40.0 / g.h).abs() < 1e-3);
        let start = pos(&app);
        let shift = egui::Event::ModifiersChanged(egui::Modifiers::SHIFT);
        frame(&mut app, [vec![shift], to(100.0)].concat());
        assert!((start - pos(&app) - 10.0 / g.h).abs() < 1e-3);
        frame(&mut app, vec![button(at + vec2(0.0, 100.0), false)]);
        assert!(app.chans[0].s.vol < -3.0);
        time.set(time.get() + 1.0);
        for pressed in [true, false, true, false] {
            frame(&mut app, vec![button(at, pressed)]);
        }
        assert_eq!(app.chans[0].s.vol, 0.0);
        // Map Mode: the fader does not move.
        app.map_mode = true;
        frame(&mut app, vec![button(at, true)]);
        frame(&mut app, to(50.0));
        frame(&mut app, to(90.0));
        assert_eq!(app.chans[0].s.vol, 0.0);
        assert!(app.map_ctrls.contains(&(g.fader, Target::Vol(app.chans[0].s.id))));
    }

    #[test]
    fn meter_mapping() {
        let (top, fb) = (268.0, 608.0);
        assert_eq!(meter_fill(0.0, top, fb), None);
        assert_eq!(meter_fill(1e-4, top, fb), None); // -80 dB
        let (ft, knee) = meter_fill(1.0, top, fb).unwrap();
        assert!((ft - 319.0).abs() < 1e-3);
        assert!((knee - (608.0 - 0.735 * 340.0)).abs() < 1e-3);
        // -12 dB is below the knee: green only.
        let (ft, knee) = meter_fill(10f32.powf(-12.0 / 20.0), top, fb).unwrap();
        assert!(ft > knee);
        // 0 dB is above it: amber part.
        let (ft, knee) = meter_fill(1.0, top, fb).unwrap();
        assert!(ft < knee);
    }

    #[test]
    fn multi_strip_propagation() {
        let mut app = App::blank(crate::model::Session::default());
        app.sel = vec![0, 1, 2];
        let old = Snap::of(&app.chans[0].s);
        app.chans[0].s.vol = fader_db(fader_pos(0.0) - 0.1);
        app.chans[0].s.pan = 0.2;
        app.chans[0].s.solo = true;
        propagate(&mut app, 0, &old);
        let want = fader_db(fader_pos(0.0) - 0.1);
        assert!((app.chans[1].s.vol - want).abs() < 1e-4);
        assert!((app.chans[1].s.pan - 0.2).abs() < 1e-6);
        assert!(app.chans[1].s.solo);
        // Strip 2 is a Return: another family, untouched.
        assert_eq!(app.chans[2].s.vol, 0.0);
        assert!(!app.chans[2].s.solo);
        assert!(app.need_sync && app.dirty);
    }

    #[test]
    fn press_found_when_release_is_in_the_same_frame() {
        let rect = Rect::from_min_max(pos2(75.0, 28.0), pos2(149.0, 620.0));
        let ev = |x: f32, button, pressed, modifiers| egui::Event::PointerButton {
            pos: pos2(x, 37.0),
            button,
            pressed,
            modifiers,
        };
        use egui::{Modifiers as M, PointerButton as B};
        // Press and release batched into one frame: still a press on this strip.
        let quick = [
            ev(112.0, B::Primary, true, M::NONE),
            ev(112.0, B::Primary, false, M::NONE),
        ];
        assert_eq!(strip_press(&quick, rect), Some((pos2(112.0, 37.0), M::NONE)));
        // Right button with Ctrl.
        assert_eq!(
            strip_press(&[ev(100.0, B::Secondary, true, M::CTRL)], rect).map(|p| p.1),
            Some(M::CTRL)
        );
        // Another strip, a release alone, the middle button: nothing.
        assert_eq!(strip_press(&[ev(30.0, B::Primary, true, M::NONE)], rect), None);
        assert_eq!(strip_press(&[ev(112.0, B::Primary, false, M::NONE)], rect), None);
        assert_eq!(strip_press(&[ev(112.0, B::Middle, true, M::NONE)], rect), None);
    }

    #[test]
    fn channel_popups_empty_without_audio() {
        assert_eq!(main_channels(None, false), 0);
        assert_eq!(main_channels(None, true), 0);
        assert_eq!(main_channels(Some((4, 6)), false), 6);
        assert_eq!(main_channels(Some((4, 6)), true), 4);
        assert!(ch_choices(main_channels(None, false), false).is_empty());
    }

    #[test]
    fn swatch_grid_matches_screen_12() {
        // Swatch area top-left at (37, 129) on 12-ctx-track-header: swatches at x 37, 57 ...
        // and y 130, 149, 168; the 14th (white) at (57, 168).
        assert_eq!(swatch_offset(0), vec2(0.0, 1.0));
        assert_eq!(swatch_offset(5), vec2(100.0, 1.0));
        assert_eq!(swatch_offset(6), vec2(0.0, 20.0));
        assert_eq!(swatch_offset(13), vec2(20.0, 39.0));
        // The block ends at 182; the area leaves one more point before the menu spacing.
        assert!(swatch_offset(13).y + 14.0 < SWATCH_AREA_H);
    }

    #[test]
    fn member_uses_group_colour() {
        let mut sess = crate::model::Session::default();
        let mut gs = Strip::new(Kind::Group, "Group", 9, 2);
        gs.id = 10;
        sess.strips.insert(0, gs);
        for (k, s) in sess.strips.iter_mut().enumerate().skip(1) {
            s.id = k as u32;
        }
        sess.strips[1].parent = 10;
        let app = App::blank(sess);
        assert_eq!(source_colour(&app, 1), PALETTE[9]);
        assert_eq!(source_colour(&app, 2), PALETTE[8]);
        assert_eq!(return_letter(&app, 4), 'B');
    }

    fn program_row(dir: Dir, name: &str, on: Vec<u64>) -> programs::Row {
        programs::Row {
            key: name.into(),
            name: name.into(),
            dir,
            on,
        }
    }

    #[test]
    fn program_labels_and_undo() {
        let mut a = App::blank(crate::model::Session::default());
        let view = &mut a.core.programs.view;
        view.available = true;
        view.rows = vec![
            program_row(Dir::Play, "Browser", vec![]),
            program_row(Dir::Play, "Game", vec![]),
            program_row(Dir::Rec, "Voice", vec![]),
        ];
        a.toggle_program(0, Dir::Play, "Browser");
        a.finish_edits(false);
        let win = a.chans[0].s.win;
        assert_ne!(win, 0);
        assert_eq!(a.programs().collapsed(&a.chans[0].s, Dir::Play), "Programs");
        for r in &mut a.core.programs.view.rows {
            r.on.push(win);
        }
        assert_eq!(a.programs().collapsed(&a.chans[0].s, Dir::Play), "Browser, Game");
        a.toggle_program(0, Dir::Play, "Browser");
        a.finish_edits(false);
        a.undo_redo(false);
        assert_eq!(a.chans[0].s.in_dev, "");
        a.undo_redo(true);
        assert_eq!(a.chans[0].s.win, win);
        a.toggle_program(2, Dir::Rec, "Voice");
        assert_eq!(a.chans[2].s.out, Out::Ext(Input::Stereo(0)));
        assert_eq!(a.chans[2].s.out_dev, OWN_DEVICE);
        assert_eq!(dev_channels(&a, OWN_DEVICE, false), 2);
    }

    #[test]
    fn copied_devices_get_distinct_stable_ids() {
        for action in [Action::Duplicate, Action::Paste] {
            let mut a = App::blank(crate::model::Session::default());
            a.core.programs.view.available = true;
            Dir::Play.select(&mut a.chans[0].s);
            a.chans[0].s.win = 12;
            ops::exec(&mut a, Cmd::Select(0));
            ops::exec(&mut a, Cmd::Action(Action::Copy, 0));
            ops::exec(&mut a, Cmd::Action(action, 0));
            assert_eq!(a.chans[1].s.win, 0);
            a.finish_edits(false);
            let id = a.chans[1].s.win;
            assert!(Dir::Play.active(&a.chans[1].s));
            assert_ne!(id, 0);
            assert_ne!(id, 12);
            a.undo_redo(false);
            assert_eq!(a.chans[0].s.win, 12);
            a.undo_redo(true);
            assert_eq!(a.chans[1].s.win, id);
        }
    }

    #[test]
    fn headless_program_popups() {
        for dir in [Dir::Play, Dir::Rec] {
            for (available, saved, streams, paused) in [
                (false, false, false, false),
                (false, true, false, false),
                (true, false, false, false),
                (true, true, false, false),
                (true, true, true, false),
                (true, false, true, false),
                (true, true, false, true),
            ] {
                let mut a = App::blank(crate::model::Session::default());
                if saved {
                    dir.select(&mut a.chans[0].s);
                    a.chans[0].s.win = 5;
                }
                let view = &mut a.core.programs.view;
                view.available = available;
                if paused {
                    view.blocked.push(dir);
                }
                if streams {
                    view.rows = vec![
                        program_row(Dir::Play, "Player", vec![5]),
                        program_row(Dir::Rec, "Recorder", vec![5]),
                    ];
                }
                let ctx = egui::Context::default();
                let g = default_geo();
                let pos = if dir == Dir::Play {
                    g.in1.center()
                } else {
                    g.out1.center()
                };
                let button = |pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                let mut texts = vec![];
                for events in [
                    vec![],
                    vec![egui::Event::PointerMoved(pos)],
                    vec![button(true)],
                    vec![button(false)],
                    vec![],
                    vec![],
                ] {
                    let mut output = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900., 720.))),
                            events,
                            ..Default::default()
                        },
                        |ui| {
                            draw_routing(&mut a, ui, 0, &g, true, |_, _| {
                                vec![crate::audio::Dev {
                                    name: "Hardware".into(),
                                    channels: 2,
                                }]
                            });
                        },
                    );
                    output.textures_delta.clear();
                    texts = output
                        .shapes
                        .into_iter()
                        .filter_map(|s| match s.shape {
                            Shape::Text(t) => Some(t.galley.text().to_string()),
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                }
                let (device, title, program, other) = if dir == Dir::Play {
                    (
                        r#"Output device "1 Audio""#,
                        "PROGRAMS TO HEAR HERE",
                        "Player",
                        "Recorder",
                    )
                } else {
                    (
                        r#"Input device "1 Audio""#,
                        "PROGRAMS THAT RECORD THIS",
                        "Recorder",
                        "Player",
                    )
                };
                let has = |s: &str| texts.iter().any(|t| t == s);
                assert!(has("DEVICES") && has("Hardware"), "{texts:?}");
                assert_eq!(has(device), available && !paused, "{texts:?}");
                assert_eq!(has(title), streams);
                assert_eq!(has(program), streams);
                assert!(!has(other) && !has(OWN_DEVICE));
                if streams {
                    let index = |s: &str| texts.iter().rposition(|t| t == s).unwrap();
                    assert!(
                        index(device) < index(title)
                            && index(title) < index(program)
                            && index(program) < index("DEVICES")
                    );
                }
            }
        }
    }
    /// A long name is cut to the header with an ellipsis, a short one is drawn whole, and a
    /// group leaves room for its fold arrow.
    #[test]
    fn header_names_fit_the_strip() {
        let ctx = egui::Context::default();
        let g = default_geo();
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let width = |s: &str| {
                ui.painter()
                    .layout_no_wrap(s.into(), mono(11.0), Color32::WHITE)
                    .size()
                    .x
            };
            for kind in [Kind::Track, Kind::Group, Kind::Return] {
                let room = header_name_width(&g, kind);
                let long = elide(ui, "Talkback Microphone", mono(11.0), room);
                assert!(long.ends_with('…') && width(&long) <= room, "{long:?} in {room}");
                assert!("Talkback Microphone".starts_with(long.trim_end_matches('…')));
                assert_eq!(elide(ui, "Keys", mono(11.0), room), "Keys");
            }
            assert!(header_name_width(&g, Kind::Group) < header_name_width(&g, Kind::Track));
        });
        output.textures_delta.clear();
    }
}
