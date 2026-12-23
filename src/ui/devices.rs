//! Bottom device panel: strip tab, device tiles, rack tile and chain rows, drop zones, drag
//! reorder, context menus. Spec: `ui-devices`.
use super::{App, BrowserTarget, Channel, Cmd, DevLoc, panels, style, widgets};
use crate::device::{DevKind, DeviceRef, Health, Live};
use crate::dsp::gain::{FADER_UNITY, fader_db, fader_pos};
use crate::model::{PALETTE, Target};
use eframe::egui::{
    self, Align, Color32, CursorIcon, Id, LayerId, Layout, Order, Pos2, Rect, Response, Sense, Stroke, StrokeKind,
    UiBuilder, pos2, vec2,
};
use std::collections::{HashMap, HashSet};

/// Height of the panel, separator line included (spec 2.1).
pub const PANEL_H: f32 = 120.0;
/// Width of the strip-name tab.
pub const TAB_W: f32 = 18.0;
/// Width of a live VST plugin.
pub const W_DEV: f32 = 190.0;
/// Width of a rack tile.
pub const W_RACK: f32 = 236.0;
/// Width of ordinary built-ins and empty slots.
pub const W_SMALL: f32 = 170.0;
/// Collapsed tile width, including racks.
pub const W_FOLDED: f32 = 24.0;
/// Width of the Adaptive Gate panel.
pub const W_GATE: f32 = 230.0;
/// Two columns of labels and 72 px value bars.
pub const W_VOICE: f32 = 330.0;
/// Width of the Strobe Tuner panel.
pub const W_TUNER: f32 = 330.0;
/// A 420 × 84 dashboard with four points of tile padding on each side.
pub const W_LEVELER: f32 = 428.0;
/// Width of the "+ Add to <chain>" zone.
pub const W_ADD: f32 = 110.0;
/// Minimum width of the drop zone.
pub const DROP_MIN: f32 = 260.0;
/// Gap between tiles.
pub const GAP: f32 = 6.0;

/// Colour of the "Plugin not found" text. Not a theme colour in the original.
const MISSING_RED: Color32 = Color32::from_rgb(230, 90, 80);
const MISSING_TEXT: &str = "Plugin not found\n(right-click to delete)";
const LOADING_TEXT: &str = "Loading...";
const UNLOADED_TEXT: &str = "Off: unloaded to free memory\n(switch on to load it)";
const DROP_TEXT: &str = "Drop Audio Effects Here\n(click to browse plugins or add a Rack)";

/// State owned by this module.
#[derive(Default)]
pub struct State {
    pub(super) selection: super::ops::Selection,
    /// Selected chain per rack, keyed by (strip id, rack index). Absent means chain 0.
    pub(super) chain_sel: HashMap<(u32, usize), usize>,
}

impl State {
    /// After an edit of the top-level device list of strip `strip_id`: each rack keeps its
    /// shown chain (`f(old index)`, `None` when the rack is no longer a top-level device).
    pub(super) fn remap_racks(&mut self, strip_id: u32, f: impl Fn(usize) -> Option<usize>) {
        self.chain_sel = std::mem::take(&mut self.chain_sel)
            .into_iter()
            .filter_map(|((s, r), c)| {
                if s == strip_id {
                    f(r).map(|r| ((s, r), c))
                } else {
                    Some(((s, r), c))
                }
            })
            .collect();
    }
}

// ---- pure geometry ---------------------------------------------------------------------------

/// What a tile of the top-level chain is, for the layout.
#[derive(Clone, Debug, PartialEq)]
pub enum TileKind {
    /// Any single tile, including a folded rack.
    Device(f32),
    /// Expanded rack with the selected chain index and its device widths.
    Rack(Option<(usize, Vec<f32>)>),
}

/// One element of the tile row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Slot {
    /// A top-level device (index in the strip's chain).
    Top(usize),
    /// A device of a rack's shown chain.
    InChain { rack: usize, chain: usize, idx: usize },
    /// The "+ Add to <chain>" zone after a rack's shown chain.
    AddTo { rack: usize, chain: usize },
    /// The drop zone at the end.
    Drop,
}

/// An element of the row: `x` from the left edge of the row, width `w`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub slot: Slot,
    pub x: f32,
    pub w: f32,
}

/// Lays out the tile row: top-level tiles, each rack followed by its shown chain's devices
/// and "+ Add to" zone, then the drop zone, which fills the rest of `view_w` (at least
/// [`DROP_MIN`]). The scroll extent is the right end of the last element.
pub fn layout(kinds: &[TileKind], view_w: f32) -> Vec<Placed> {
    let mut out = Vec::new();
    let mut x = 0.0;
    let mut put = |out: &mut Vec<Placed>, slot, w: f32| {
        out.push(Placed { slot, x, w });
        x += w + GAP;
    };
    for (i, k) in kinds.iter().enumerate() {
        match k {
            TileKind::Device(width) => put(&mut out, Slot::Top(i), *width),
            TileKind::Rack(shown) => {
                put(&mut out, Slot::Top(i), W_RACK);
                if let Some((chain, widths)) = shown {
                    let chain = *chain;
                    for (idx, &width) in widths.iter().enumerate() {
                        put(&mut out, Slot::InChain { rack: i, chain, idx }, width);
                    }
                    put(&mut out, Slot::AddTo { rack: i, chain }, W_ADD);
                }
            }
        }
    }
    let w = (view_w - x).max(DROP_MIN);
    out.push(Placed { slot: Slot::Drop, x, w });
    out
}

/// Total width of a laid-out row.
pub fn extent(row: &[Placed]) -> f32 {
    row.last().map_or(0.0, |p| p.x + p.w)
}

#[derive(Default)]
struct DropSlots {
    tiles: Vec<(DevLoc, Rect)>,
    // Each row points to the insertion position at the end of that chain.
    rows: Vec<(DevLoc, Rect)>,
}

impl DropSlots {
    /// The gap a block dragged from `(first device, count)` drops into, and its marker. With
    /// `rack` (the block holds a rack) a rack and its chain are one slot, so the gap stays at
    /// the top level. A gap inside the block or at either of its ends changes nothing.
    fn target(&self, (from, count): (DevLoc, usize), rack: bool, pointer: Pos2) -> Option<(DevLoc, Rect)> {
        let (to, marker) = self.gap(rack, pointer)?;
        let list_index = |loc: DevLoc| match loc.chain {
            None => (None, loc.dev),
            Some((chain, idx)) => (Some((loc.dev, chain)), idx),
        };
        let (source, old) = list_index(from);
        let (target, new) = list_index(to);
        if source == target && (old..=old + count).contains(&new) {
            return None;
        }
        Some((to, marker))
    }

    fn gap(&self, rack: bool, pointer: Pos2) -> Option<(DevLoc, Rect)> {
        let first = self.tiles.first()?.1;
        let mut tiles = self.tiles.iter().copied().peekable();
        while let Some((mut to, mut rect)) = tiles.next() {
            if rack {
                // A rack and the tiles of its visible chain form one top-level slot.
                while let Some((_, child)) = tiles.next_if(|(loc, _)| loc.dev == to.dev) {
                    rect = rect.union(child);
                }
            }
            if pointer.x > rect.right() + GAP / 2.0 && tiles.peek().is_some() {
                continue;
            }
            if !rack
                && to.chain.is_none()
                && pointer.x >= rect.left() + 30.0
                && let Some(&(end, row)) = self
                    .rows
                    .iter()
                    .find(|(loc, row)| loc.dev == to.dev && row.contains(pointer))
            {
                return Some((end, marker(row, row.left() + 2.0)));
            }
            let cx = if pointer.x > rect.center().x {
                match &mut to.chain {
                    Some((_, index)) => *index += 1,
                    None => to.dev += 1,
                }
                rect.right() + GAP / 2.0
            } else {
                (rect.left() - GAP / 2.0).max(first.left() + 2.0)
            };
            return Some((to, marker(rect, cx)));
        }
        None
    }
}

fn marker(rect: Rect, cx: f32) -> Rect {
    Rect::from_min_max(pos2(cx - 2.0, rect.top()), pos2(cx + 2.0, rect.bottom()))
}

/// Body field of a tile.
pub fn field_rect(t: Rect) -> Rect {
    Rect::from_min_max(pos2(t.min.x + 4.0, t.min.y + 22.0), pos2(t.max.x - 4.0, t.max.y - 4.0))
}

/// Centre of the power dot.
pub fn dot_center(t: Rect) -> Pos2 {
    pos2(
        t.min.x + if t.width() == W_FOLDED { 12.0 } else { 11.0 },
        t.min.y + 10.0,
    )
}

/// Hit rectangle of the power dot (12 x 12).
pub fn dot_rect(t: Rect) -> Rect {
    Rect::from_center_size(dot_center(t), vec2(12.0, 12.0))
}

/// Hit rectangle of the "x" delete button.
pub fn x_rect(t: Rect) -> Rect {
    Rect::from_min_max(pos2(t.max.x - 17.0, t.min.y + 3.0), pos2(t.max.x - 3.0, t.min.y + 17.0))
}

/// Hit rectangle of the crash warning: left of the "x", or under the dot of a folded tile.
pub fn warning_rect(t: Rect) -> Rect {
    let centre = if t.width() == W_FOLDED {
        pos2(t.center().x, t.min.y + 27.0)
    } else {
        pos2(t.max.x - 26.0, t.min.y + 10.0)
    };
    Rect::from_center_size(centre, vec2(15.0, 14.0))
}

/// Clip rectangle of the tile name.
pub fn name_clip(t: Rect) -> Rect {
    Rect::from_min_max(pos2(t.min.x + 22.0, t.min.y), pos2(t.max.x - 22.0, t.min.y + 20.0))
}

/// The parts of one chain row of a rack body.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowRects {
    pub row: Rect,
    pub active: Rect,
    pub name: Rect,
    pub vol: Rect,
    pub pan: Rect,
}

/// Chain row `c` of a rack whose body field is `f`, or `None` when it does not fit.
pub fn chain_row(f: Rect, c: usize) -> Option<RowRects> {
    let top = f.min.y + 2.0 + 19.0 * c as f32;
    if top + 17.0 > f.max.y - 18.0 {
        return None;
    }
    let y = |a: f32, b: f32| (top + a, top + b);
    let r = |x0: f32, x1: f32, (y0, y1): (f32, f32)| Rect::from_min_max(pos2(x0, y0), pos2(x1, y1));
    Some(RowRects {
        row: r(f.min.x, f.max.x, y(0.0, 17.0)),
        active: r(f.min.x + 2.0, f.min.x + 16.0, y(1.5, 15.5)),
        name: r(f.min.x + 20.0, f.max.x - 80.0, y(0.0, 17.0)),
        vol: r(f.max.x - 76.0, f.max.x - 34.0, y(1.5, 15.5)),
        pan: r(f.max.x - 32.0, f.max.x - 2.0, y(1.5, 15.5)),
    })
}

/// The "+ Add Chain" area of a rack body.
pub fn add_chain_rect(f: Rect) -> Rect {
    Rect::from_min_max(pos2(f.min.x, f.max.y - 16.0), f.max)
}

// ---- pure value maths of the chain fields ----------------------------------------------------

/// Filled width of the chain volume bar: the fader position times the bar width.
pub fn vol_fill(vol_db: f32, w: f32) -> f32 {
    fader_pos(vol_db) * w
}

/// Chain volume after a drag of `dpos` in fader position (the value box gives `-dy/150`,
/// Shift `-dy/600`, so 150 px cover the whole range).
pub fn vol_drag(vol_db: f32, dpos: f32) -> f32 {
    fader_db((fader_pos(vol_db) + dpos).clamp(0.0, 1.0))
}

/// Chain volume from a typed dB value: through the fader position, so -70..+6.
pub fn vol_typed(v: f32) -> f32 {
    fader_db(fader_pos(v))
}

/// Chain volume after a double-click (0 dB).
pub fn vol_reset() -> f32 {
    fader_db(FADER_UNITY)
}

pub fn vol_text(vol_db: f32) -> String {
    if vol_db <= -70.0 {
        "-inf".to_string()
    } else {
        format!("{vol_db:.1}")
    }
}

/// Chain pan after a drag of `dpos` in field position `(pan + 1) / 2`.
pub fn pan_drag(pan: f32, dpos: f32) -> f32 {
    let n = ((pan + 1.0) / 2.0 + dpos).clamp(0.0, 1.0);
    (2.0 * n - 1.0).clamp(-1.0, 1.0)
}

/// Chain pan from a typed value in the -50..50 scale ("25L" is -25).
pub fn pan_typed(v: f32) -> f32 {
    let n = ((v / 50.0 + 1.0) / 2.0).clamp(0.0, 1.0);
    (2.0 * n - 1.0).clamp(-1.0, 1.0)
}

pub fn pan_text(pan: f32) -> String {
    let n = (pan.abs() * 50.0).round() as i32;
    if n == 0 {
        "C".to_string()
    } else if pan < 0.0 {
        format!("{n}L")
    } else {
        format!("{n}R")
    }
}

// ---- view of the strip (cloned so that `app` stays free while drawing) -----------------------

enum Body {
    Rack,
    Unloaded,
    Missing,
    Builtin(DeviceRef),
    Plugin(DeviceRef),
}

struct DevView {
    name: String,
    on: bool,
    body: Body,
    folded: bool,
    sidechain: Option<u32>,
}

impl DevView {
    fn width(&self) -> f32 {
        if self.folded {
            return W_FOLDED;
        }
        match &self.body {
            Body::Rack => W_RACK,
            Body::Plugin(_) => W_DEV,
            Body::Builtin(dev) if dev.kind == DevKind::Leveler => W_LEVELER,
            Body::Builtin(dev) if dev.kind == DevKind::Gate => W_GATE,
            Body::Builtin(dev) if dev.kind == DevKind::Voice => W_VOICE,
            Body::Builtin(dev) if dev.kind == DevKind::Tuner => W_TUNER,
            _ => W_SMALL,
        }
    }
}

struct ChainView {
    name: String,
    vol: f32,
    pan: f32,
    active: bool,
    devs: Vec<DevView>,
}

struct TopView {
    dev: DevView,
    chains: Option<Vec<ChainView>>,
}

impl TopView {
    fn kind(&self, shown: Option<usize>) -> TileKind {
        if !self.dev.folded
            && let Some(chains) = &self.chains
        {
            return TileKind::Rack(shown.map(|c| (c, chains[c].devs.iter().map(DevView::width).collect())));
        }
        TileKind::Device(self.dev.width())
    }
}

fn body_of(d: &DeviceRef) -> Body {
    match d.kind {
        DevKind::Vst2 | DevKind::Vst3 | DevKind::Clap => Body::Plugin(d.clone()),
        _ => Body::Builtin(d.clone()),
    }
}

fn views(ch: &Channel, missing: &HashSet<String>) -> Vec<TopView> {
    let aligned = ch.live.len() == ch.s.plugins.len();
    ch.s.plugins
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let live = if aligned { ch.live.get(i) } else { None };
            match &d.chains {
                Some(cs) => {
                    let lc = match live {
                        Some(Live::Rack(lc)) => Some(lc),
                        _ => None,
                    };
                    let chains = cs
                        .iter()
                        .enumerate()
                        .map(|(c, cd)| ChainView {
                            name: cd.name.clone(),
                            vol: cd.vol,
                            pan: cd.pan,
                            active: cd.active,
                            devs: cd
                                .plugins
                                .iter()
                                .enumerate()
                                .map(|(j, p)| {
                                    let l = lc
                                        .and_then(|lc| lc.get(c))
                                        .and_then(|v| v.get(j))
                                        .and_then(Option::as_ref);
                                    let (on, body) = match l {
                                        None if missing.contains(&p.path) => (p.enabled, Body::Missing),
                                        None => (p.enabled, Body::Unloaded),
                                        Some(dev) => (dev.is_on(), body_of(dev)),
                                    };
                                    DevView {
                                        name: p.name.clone(),
                                        folded: p.folded,
                                        sidechain: p.sidechain,
                                        on,
                                        body,
                                    }
                                })
                                .collect(),
                        })
                        .collect();
                    TopView {
                        dev: DevView {
                            name: d.name.clone(),
                            folded: d.folded,
                            sidechain: d.sidechain,
                            on: d.enabled,
                            body: Body::Rack,
                        },
                        chains: Some(chains),
                    }
                }
                None => {
                    let (on, body) = match live {
                        Some(Live::Dev(dev)) => (dev.is_on(), body_of(dev)),
                        Some(Live::Missing(_)) => (d.enabled, Body::Missing),
                        _ => (d.enabled, Body::Unloaded),
                    };
                    TopView {
                        dev: DevView {
                            name: d.name.clone(),
                            folded: d.folded,
                            sidechain: d.sidechain,
                            on,
                            body,
                        },
                        chains: None,
                    }
                }
            }
        })
        .collect()
}

// ---- drawing ---------------------------------------------------------------------------------

/// The bottom device panel for the current strip.
pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let t = style::theme();
    let frame = egui::Frame::NONE.fill(style::col(t.panel));
    egui::Panel::bottom("device_panel")
        .exact_size(PANEL_H)
        .resizable(false)
        .frame(frame)
        .show(ui, |ui| panel_body(app, ui));
}

fn panel_body(app: &mut App, ui: &mut egui::Ui) {
    let t = style::theme();
    let p = ui.max_rect();
    ui.painter().rect_filled(p, 0.0, style::col(t.panel));
    if app.chans.is_empty() {
        return;
    }
    let si = app.cur.min(app.chans.len() - 1);
    let (strip_id, strip_name, colour) = {
        let s = &app.chans[si].s;
        (s.id, s.name.clone(), PALETTE[s.color % PALETTE.len()])
    };

    // Strip tab: painted only, name rotated to read bottom-to-top.
    let tab = Rect::from_min_max(p.min, pos2(p.min.x + TAB_W, p.max.y));
    let tp = ui.painter().with_clip_rect(tab.intersect(ui.clip_rect()));
    tp.rect_filled(tab, 0.0, style::col(colour));
    let galley = tp.layout_no_wrap(strip_name, style::mono(11.0), Color32::BLACK);
    tp.add(
        egui::epaint::TextShape::new(pos2(p.min.x + 3.0, p.max.y - 6.0), galley, Color32::BLACK)
            .with_angle(-std::f32::consts::FRAC_PI_2),
    );

    // The tiles keep one height: a long chain's scroll bar runs in the strip under them
    // (down to the panel's edge) instead of taking height from them.
    let content = Rect::from_min_max(pos2(p.min.x + 22.0, p.min.y + 4.0), p.max);
    let th = (p.height() - 10.0).max(0.0);
    let views = views(&app.chans[si], &app.missing_plugins);
    let shown: Vec<Option<usize>> = views
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let n = v.chains.as_ref()?.len();
            if n == 0 {
                return None;
            }
            let c = app.dev_ui.chain_sel.get(&(strip_id, i)).copied().unwrap_or(0);
            Some(c.min(n - 1))
        })
        .collect();
    let kinds: Vec<TileKind> = views.iter().zip(&shown).map(|(v, s)| v.kind(*s)).collect();
    let row = layout(&kinds, content.width());
    let browser_pointer = super::browser::drag_pointer(ui, p);

    let mut cui = ui.new_child(
        UiBuilder::new()
            .id_salt("device_row")
            .max_rect(content)
            .layout(Layout::left_to_right(Align::Min)),
    );
    cui.style_mut().spacing.scroll = scroll_under_tiles();
    egui::ScrollArea::horizontal()
        .id_salt("device_scroll")
        .auto_shrink([false, false])
        .scroll_source(egui::scroll_area::ScrollSource::SCROLL_BAR | egui::scroll_area::ScrollSource::MOUSE_WHEEL)
        .show(&mut cui, |ui| {
            let (r, _) = ui.allocate_exact_size(vec2(extent(&row), th), Sense::hover());
            let ctx = RowCtx {
                si,
                strip_id,
                origin: r.min,
                th,
                row: &row,
                views: &views,
                shown: &shown,
            };
            draw_row(app, ui, &ctx, browser_pointer);
        });
}

/// The tile row's scroll bar: solid, and exactly as tall as the strip under the tiles
/// (`content` runs 6 pt past their bottom), so it never takes height from them.
fn scroll_under_tiles() -> egui::style::ScrollStyle {
    egui::style::ScrollStyle {
        bar_width: 4.0,
        bar_inner_margin: 2.0,
        bar_outer_margin: 0.0,
        ..egui::style::ScrollStyle::solid()
    }
}

struct RowCtx<'a> {
    si: usize,
    strip_id: u32,
    origin: Pos2,
    th: f32,
    row: &'a [Placed],
    views: &'a [TopView],
    shown: &'a [Option<usize>],
}

impl RowCtx<'_> {
    fn rect(&self, p: &Placed) -> Rect {
        Rect::from_min_size(pos2(self.origin.x + p.x, self.origin.y), vec2(p.w, self.th))
    }

    /// The two add zones are distinct even when the last rack has an empty chain.
    fn browser_gap(&self, slots: &DropSlots, pointer: Pos2) -> Option<(DevLoc, Rect)> {
        for p in self.row {
            let rect = self.rect(p);
            if pointer.x > rect.right() + GAP / 2.0 {
                continue;
            }
            let (dev, chain) = match p.slot {
                Slot::AddTo { rack, chain } => {
                    let len = self.views.get(rack)?.chains.as_ref()?.get(chain)?.devs.len();
                    (rack, Some((chain, len)))
                }
                Slot::Drop => (self.views.len(), None),
                _ => return slots.gap(false, pointer),
            };
            let to = DevLoc {
                strip: self.si,
                dev,
                chain,
            };
            let cx = (rect.left() - GAP / 2.0).max(self.origin.x + 2.0);
            return Some((to, marker(rect, cx)));
        }
        None
    }
}

/// A change of a chain's parameters or of the selected chain, applied after drawing.
enum ChainEdit {
    Select,
    Active,
    Vol(f32),
    Pan(f32),
}

fn draw_row(app: &mut App, ui: &mut egui::Ui, ctx: &RowCtx, browser_pointer: Option<Pos2>) {
    let mut edits: Vec<(usize, usize, ChainEdit)> = Vec::new();
    let mut slots = DropSlots::default();
    let mut drag = None;
    for p in ctx.row {
        let r = ctx.rect(p);
        if !ui.is_rect_visible(r) && matches!(p.slot, Slot::Drop | Slot::AddTo { .. }) {
            continue;
        }
        match p.slot {
            Slot::Top(i) => {
                let Some(v) = ctx.views.get(i) else { continue };
                let loc = DevLoc {
                    strip: ctx.si,
                    dev: i,
                    chain: None,
                };
                slots.tiles.push((loc, r));
                let response = device_tile(app, ui, ctx, r, loc, &v.dev);
                if response.dragged() || response.drag_stopped() {
                    drag = Some((loc, &v.dev, r, response.drag_stopped()));
                }
                if !v.dev.folded
                    && ui.is_rect_visible(r)
                    && let Some(chains) = &v.chains
                {
                    rack_body(
                        app,
                        ui,
                        ctx,
                        r,
                        i,
                        chains,
                        ctx.shown.get(i).copied().flatten(),
                        &mut edits,
                        &mut slots,
                    );
                }
            }
            Slot::InChain { rack, chain, idx } => {
                let Some(dv) = ctx
                    .views
                    .get(rack)
                    .and_then(|v| v.chains.as_ref())
                    .and_then(|cs| cs.get(chain))
                    .and_then(|c| c.devs.get(idx))
                else {
                    continue;
                };
                let loc = DevLoc {
                    strip: ctx.si,
                    dev: rack,
                    chain: Some((chain, idx)),
                };
                slots.tiles.push((loc, r));
                let response = device_tile(app, ui, ctx, r, loc, dv);
                if response.dragged() || response.drag_stopped() {
                    drag = Some((loc, dv, r, response.drag_stopped()));
                }
            }
            Slot::AddTo { rack, chain } => {
                let name = ctx
                    .views
                    .get(rack)
                    .and_then(|v| v.chains.as_ref())
                    .and_then(|cs| cs.get(chain))
                    .map_or("", |c| c.name.as_str());
                let id = ui.scope_id().with(("dev_add_to", rack, chain));
                let resp = ui.interact(r, id, Sense::click());
                let t = style::theme();
                let painter = ui.painter();
                painter.rect_stroke(
                    r.shrink(2.0),
                    3.0,
                    Stroke::new(1.0, style::col(t.strip_bg)),
                    StrokeKind::Inside,
                );
                let c = if resp.hovered() { t.text } else { t.dim };
                centred_lines(painter, r.center(), &format!("+ Add to\n{name}"), 11.0, style::col(c));
                if resp.clicked() {
                    app.queue(Cmd::OpenBrowser(BrowserTarget {
                        strip: ctx.si,
                        chain: Some((rack, chain)),
                    }));
                }
            }
            Slot::Drop => {
                let id = ui.scope_id().with("dev_drop");
                let resp = ui.interact(r, id, Sense::click());
                let t = style::theme();
                let c = if resp.hovered() { t.text } else { t.dim };
                centred_lines(ui.painter(), r.center(), DROP_TEXT, 12.0, style::col(c));
                if resp.clicked() {
                    app.queue(Cmd::OpenBrowser(BrowserTarget {
                        strip: ctx.si,
                        chain: None,
                    }));
                }
            }
        }
    }
    if let Some((from, view, rect, released)) = drag {
        drag_device(app, ui, &slots, from, view, rect, released);
    }
    if let Some(pointer) = browser_pointer
        && let Some((to, marker)) = ctx.browser_gap(&slots, pointer)
    {
        ui.painter().rect_filled(marker, 2.0, style::col(style::theme().orange));
        super::browser::drop_at(app, ui, to);
    }
    apply_chain_edits(app, ctx, edits);
}

fn apply_chain_edits(app: &mut App, ctx: &RowCtx, edits: Vec<(usize, usize, ChainEdit)>) {
    for (rack, c, e) in edits {
        if let ChainEdit::Select = e {
            app.dev_ui.chain_sel.insert((ctx.strip_id, rack), c);
            continue;
        }
        let Some(cd) = app
            .chans
            .get_mut(ctx.si)
            .and_then(|ch| ch.s.plugins.get_mut(rack))
            .and_then(|d| d.chains.as_mut())
            .and_then(|cs| cs.get_mut(c))
        else {
            continue;
        };
        match e {
            ChainEdit::Select => {}
            ChainEdit::Active => cd.active = !cd.active,
            ChainEdit::Vol(v) => cd.vol = v,
            ChainEdit::Pan(v) => cd.pan = v,
        }
        app.touch();
    }
}

fn click_command(ui: &egui::Ui, loc: DevLoc) -> Cmd {
    // The modifier can already be up by the time the frame reaches the panel.
    let mods = ui.input(|i| {
        i.events
            .iter()
            .rev()
            .find_map(|e| match e {
                egui::Event::PointerButton {
                    pressed: false,
                    modifiers,
                    ..
                } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or(i.modifiers)
    });
    if mods.shift {
        Cmd::ExtendDev(loc)
    } else if mods.command || (!cfg!(target_os = "macos") && mods.ctrl) {
        Cmd::ToggleSelection(loc)
    } else {
        Cmd::SelectDev(loc)
    }
}

/// Only the title (the whole tile when folded) can start a drag.
fn device_tile(app: &mut App, ui: &mut egui::Ui, ctx: &RowCtx, r: Rect, loc: DevLoc, v: &DevView) -> Response {
    let t = style::theme();
    let id = ui.scope_id().with(("dev_tile", ctx.strip_id, loc.dev, loc.chain));
    let mut header = r;
    if !v.folded {
        header.set_height(20.0);
    }
    let resp = ui.interact(header, id, Sense::click_and_drag());
    if !ui.is_rect_visible(r) {
        return resp;
    }
    let painter = ui.painter().clone();
    painter.rect_filled(r, 3.0, style::col(t.strip_bg));
    if resp.double_clicked() {
        app.queue(Cmd::ToggleDevFold(loc));
    } else if resp.clicked() {
        app.queue(click_command(ui, loc));
    }
    context_menu(app, &resp, loc, &v.body);
    let plugin = match &v.body {
        Body::Plugin(dev) => Some(dev),
        _ => None,
    };
    let warning = plugin.and_then(|dev| dev.imp.warning());
    if v.folded {
        let top = if warning.is_some() { 36.0 } else { 20.0 };
        let clip = Rect::from_min_max(pos2(r.left(), r.top() + top), r.max);
        let galley = painter.layout(v.name.clone(), style::mono(11.5), style::col(t.text), 140.0);
        let pos = pos2(r.center().x - galley.size().y / 2.0, r.bottom() - 4.0);
        painter.with_clip_rect(clip.intersect(ui.clip_rect())).add(
            egui::epaint::TextShape::new(pos, galley, style::col(t.text)).with_angle(-std::f32::consts::FRAC_PI_2),
        );
    } else {
        let mut clip = name_clip(r);
        if warning.is_some() {
            clip.max.x = warning_rect(r).min.x - 2.0;
        }
        painter.with_clip_rect(clip.intersect(ui.clip_rect())).text(
            pos2(r.min.x + 22.0, r.min.y + 10.0),
            egui::Align2::LEFT_CENTER,
            &v.name,
            style::mono(11.5),
            style::col(t.text),
        );
        let x = ui
            .interact(x_rect(r), id.with("x"), Sense::click_and_drag())
            .on_hover_text("Delete");
        painter.text(
            x_rect(r).center(),
            egui::Align2::CENTER_CENTER,
            "x",
            style::mono(12.0),
            style::col(if x.hovered() { t.text } else { t.dim }),
        );
        if x.clicked() {
            app.queue(Cmd::DeleteDev(loc));
        }
        let f = field_rect(r);
        painter.rect_filled(f, 2.0, style::col(t.field));
        device_body(app, ui, id, f, loc, v);
    }
    if app.selected(loc) {
        painter.rect_stroke(r, 3.0, Stroke::new(1.0, style::col(t.amber)), StrokeKind::Inside);
    }
    if let (Some(dev), Some(what)) = (plugin, warning) {
        crash_warning(ui, id.with("warning"), r, dev, &what);
    }

    let dr = dot_rect(r);
    let dot = ui.interact(dr, id.with("on"), Sense::click_and_drag());
    if !app.map_mode && dot.on_hover_text("Device On/Off").clicked() {
        app.queue(Cmd::ToggleDev(loc));
    }
    painter.circle(
        dot_center(r),
        6.0,
        style::col(if v.on { t.orange } else { t.dim }),
        Stroke::new(1.0, Color32::BLACK),
    );
    if loc.chain.is_none() {
        let vis = dr.intersect(ui.clip_rect());
        if vis.is_positive() {
            app.map_ctrls
                .push((vis, Target::DevOn(ctx.strip_id, loc.dev.min(u16::MAX as usize) as u16)));
        }
    }
    resp
}

/// Shows that a plugin crashed: a red frame while it is out of the mix, and a red sign that
/// stays once it runs again, until it is clicked.
fn crash_warning(ui: &egui::Ui, id: Id, tile: Rect, dev: &DeviceRef, what: &str) {
    let painter = ui.painter();
    let health = dev.imp.health();
    if matches!(health, Health::Restarting(_) | Health::Crashed(_)) {
        painter.rect_stroke(tile, 3.0, Stroke::new(2.0, MISSING_RED), StrokeKind::Inside);
    }
    let r = warning_rect(tile);
    let c = r.center();
    let sign = vec![c + vec2(0.0, -6.0), c + vec2(6.5, 5.5), c + vec2(-6.5, 5.5)];
    painter.add(egui::Shape::convex_polygon(sign, MISSING_RED, Stroke::NONE));
    let mark = Stroke::new(1.5, Color32::BLACK);
    painter.line_segment([c + vec2(0.0, -2.5), c + vec2(0.0, 1.5)], mark);
    painter.circle_filled(c + vec2(0.0, 3.8), 0.9, Color32::BLACK);

    let past = health.trouble().is_none();
    let hint = if past { "\nClick to dismiss" } else { "" };
    let sign = ui.interact(r, id, Sense::click());
    if sign.on_hover_text(format!("{} {what}{hint}", dev.name)).clicked() && past {
        dev.imp.dismiss_crash();
    }
}

fn device_body(app: &mut App, ui: &mut egui::Ui, id: Id, f: Rect, loc: DevLoc, v: &DevView) {
    let t = style::theme();
    let mut area = f;
    if let Body::Plugin(dev) | Body::Builtin(dev) = &v.body
        && (matches!(v.body, Body::Plugin(_)) || dev.kind == DevKind::Eq)
        && dev.imp.has_sidechain()
    {
        let row = Rect::from_min_max(pos2(f.left() + 4.0, f.bottom() - 21.0), f.max - vec2(4.0, 4.0));
        area.max.y = row.top();
        let strips = app.sidechain_strip_choices(loc.strip);
        if let Some(new) = panels::sidechain_combo(ui, id.with("source"), row, "Sidechain", "Off", v.sidechain, &strips)
        {
            app.queue(Cmd::SetSidechain(loc, new));
        }
    }
    let body = ui.interact(area, id.with("body"), Sense::click());
    context_menu(app, &body, loc, &v.body);
    if body.clicked() {
        app.queue(click_command(ui, loc));
    }
    let painter = ui.painter();
    match &v.body {
        Body::Rack => {}
        Body::Unloaded => centred_lines(&ui.painter_at(f), f.center(), UNLOADED_TEXT, 9.5, style::col(t.dim)),
        Body::Missing => centred_lines(&ui.painter_at(f), f.center(), MISSING_TEXT, 10.5, MISSING_RED),
        Body::Plugin(dev) if dev.imp.health() != Health::Running => {
            let health = dev.imp.health();
            let (text, colour) = match health.trouble() {
                None => (LOADING_TEXT.into(), style::col(t.dim)),
                Some(what) if matches!(health, Health::Restarting(_)) => (what.replacen(", ", "\n", 1), MISSING_RED),
                Some(what) => (
                    format!("{}\n(click to reload)", what.replacen(", ", "\n", 1)),
                    MISSING_RED,
                ),
            };
            centred_lines(&ui.painter_at(area), area.center(), &text, 10.5, colour);
            if body.clicked() && matches!(health, Health::Crashed(_) | Health::NotAnswering) {
                dev.imp.reload();
            }
        }
        Body::Plugin(dev) => {
            let open = dev.imp.editor_open();
            let text = if open {
                "Editor open\n(click to close)"
            } else {
                "Click to open editor"
            };
            centred_lines(painter, area.center(), text, 11.0, style::col(t.dim));
            if body.clicked() {
                if open {
                    dev.imp.close_editor();
                } else {
                    dev.imp.open_editor();
                }
            }
        }
        Body::Builtin(dev) => {
            if dev.kind == DevKind::Eq && body.clicked() && ui.input(|i| !i.modifiers.shift && !i.modifiers.command) {
                app.panel_ui.eqs.open(ui.ctx(), dev);
            }
            if dev.kind == DevKind::Leveler && body.on_hover_text("Click for a bigger window").clicked() {
                app.panel_ui.levelers.open(ui.ctx(), dev);
            }
            let mut bui = ui.new_child(UiBuilder::new().id_salt(id.with("panel")).max_rect(f));
            // In the shorter, scrolling row the last gate meter reaches the tile's bottom edge.
            let mut clip = f;
            if dev.kind == DevKind::Gate {
                clip.max.y += 4.0;
            }
            bui.shrink_clip_rect(clip);
            panels::show(app, &mut bui, area, dev, loc, v.sidechain);
        }
    }
}

fn context_menu(app: &mut App, resp: &Response, loc: DevLoc, body: &Body) {
    let rack = matches!(body, Body::Rack);
    resp.context_menu(|ui| {
        if let Body::Plugin(dev) = body
            && dev.imp.health().trouble().is_some()
            && ui.button("Reload").clicked()
        {
            dev.imp.reload();
            ui.close();
        }
        let items = [
            ("Move Left", true, Cmd::MoveDev(loc, -1)),
            ("Move Right", true, Cmd::MoveDev(loc, 1)),
            ("Copy                   Ctrl+C", true, Cmd::CopyDev(loc)),
            ("Paste                  Ctrl+V", true, Cmd::PasteDev(loc)),
            ("Duplicate              Ctrl+D", true, Cmd::DuplicateDev(loc)),
            (
                "Group into Rack        Ctrl+G",
                !rack && loc.chain.is_none(),
                Cmd::GroupIntoRack(loc),
            ),
            ("Save Rack...", rack, Cmd::OpenSaveRack(loc.strip, loc.dev)),
            ("Delete                 Del", true, Cmd::DeleteBlock(loc)),
        ];
        for (label, shown, cmd) in items {
            if shown && ui.button(label).clicked() {
                app.queue(cmd);
                ui.close();
            }
        }
    });
}

fn drag_device(app: &mut App, ui: &egui::Ui, slots: &DropSlots, from: DevLoc, v: &DevView, r: Rect, released: bool) {
    let Some(pointer) = ui.ctx().pointer_interact_pos() else {
        return;
    };
    let t = style::theme();
    // A grabbed device of the selected range takes the whole range along.
    let (block, rack) = match app.block_at(from) {
        Some(b) => ((b.first, b.count), b.has_rack(app)),
        None => ((from, 1), matches!(v.body, Body::Rack)),
    };
    if !released {
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        let g = Rect::from_center_size(pointer, r.size());
        let lp = ui
            .ctx()
            .layer_painter(LayerId::new(Order::Tooltip, Id::unique("dev_drag_ghost")));
        lp.rect_filled(g, 3.0, style::col(t.strip_sel).gamma_multiply(0.9));
        lp.rect_stroke(g, 3.0, Stroke::new(1.0, style::col(t.orange)), StrokeKind::Inside);
        let label = if block.1 > 1 {
            format!("{} devices", block.1)
        } else {
            v.name.clone()
        };
        lp.text(
            pos2(g.min.x + 8.0, g.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            style::mono(11.5),
            style::col(t.text),
        );
    }
    if let Some((to, marker)) = slots.target(block, rack, pointer) {
        if released {
            app.queue(Cmd::MoveDevTo { from, to });
        } else {
            ui.painter().rect_filled(marker, 2.0, style::col(t.orange));
        }
    }
}

/// Rack body: chain rows and "+ Add Chain".
#[allow(clippy::too_many_arguments)]
fn rack_body(
    app: &mut App,
    ui: &mut egui::Ui,
    ctx: &RowCtx,
    r: Rect,
    rack: usize,
    chains: &[ChainView],
    sel: Option<usize>,
    edits: &mut Vec<(usize, usize, ChainEdit)>,
    slots: &mut DropSlots,
) {
    let t = style::theme();
    let f = field_rect(r);
    let painter = ui.painter().clone();
    let base = ui.scope_id().with(("dev_rack", rack));
    for (c, ch) in chains.iter().enumerate() {
        let Some(rr) = chain_row(f, c) else { break };
        slots.rows.push((
            DevLoc {
                strip: ctx.si,
                dev: rack,
                chain: Some((c, ch.devs.len())),
            },
            rr.row,
        ));
        let row = ui.interact(rr.row, base.with(("row", c)), Sense::click());
        if sel == Some(c) {
            painter.rect_filled(rr.row, 1.0, style::col(t.strip_sel));
        }
        // Active square: a label-less toggle, cyan when on.
        let act = ui.interact(rr.active, base.with(("act", c)), Sense::click());
        painter.rect_filled(rr.active, 1.0, style::col(if ch.active { t.cyan } else { t.off }));
        painter.with_clip_rect(rr.name.intersect(ui.clip_rect())).text(
            pos2(rr.name.min.x, rr.name.center().y),
            egui::Align2::LEFT_CENTER,
            &ch.name,
            style::mono(10.5),
            style::col(t.text),
        );
        if let Some(v) = vol_field(ui, base.with(("vol", c)), rr.vol, ch.vol) {
            edits.push((rack, c, ChainEdit::Vol(v)));
        }
        if let Some(v) = pan_field(ui, base.with(("pan", c)), rr.pan, ch.pan) {
            edits.push((rack, c, ChainEdit::Pan(v)));
        }
        if act.clicked() {
            edits.push((rack, c, ChainEdit::Active));
        }
        if row.clicked() {
            edits.push((rack, c, ChainEdit::Select));
        }
        row.context_menu(|ui| {
            if ui.button("Delete Chain").clicked() {
                app.queue(Cmd::DeleteChain(ctx.si, rack, c));
                ui.close();
            }
        });
    }
    let ar = add_chain_rect(f);
    let add = ui.interact(ar, base.with("add"), Sense::click());
    let c = if add.hovered() { t.text } else { t.dim };
    painter.text(
        ar.center(),
        egui::Align2::CENTER_CENTER,
        "+ Add Chain",
        style::mono(10.5),
        style::col(c),
    );
    if add.clicked() {
        app.queue(Cmd::AddChain(ctx.si, rack));
    }
}

/// Chain volume bar on the fader curve (the shared strip value box). Returns the new dB value.
fn vol_field(ui: &mut egui::Ui, id: Id, rect: Rect, vol: f32) -> Option<f32> {
    let o = widgets::value_box(ui, id, rect, &vol_text(vol), Some(fader_pos(vol)), "dB", true);
    if o.reset {
        Some(vol_reset())
    } else if let Some(v) = o.typed {
        Some(vol_typed(v))
    } else if o.drag != 0.0 {
        Some(vol_drag(vol, o.drag))
    } else {
        None
    }
}

/// Chain pan field (the shared strip value box). Returns the new pan.
fn pan_field(ui: &mut egui::Ui, id: Id, rect: Rect, pan: f32) -> Option<f32> {
    let o = widgets::value_box(ui, id, rect, &pan_text(pan), None, "pan", true);
    if o.reset {
        Some(0.0)
    } else if let Some(v) = o.typed {
        Some(pan_typed(v))
    } else if o.drag != 0.0 {
        Some(pan_drag(pan, o.drag))
    } else {
        None
    }
}

/// Paints a multi-line text as one block centred on `c`, its lines all starting at the block's
/// left edge (as the original draws "Drop Audio Effects Here" and "+ Add to" in 01 and 24f).
fn centred_lines(painter: &egui::Painter, c: Pos2, text: &str, size: f32, colour: Color32) {
    painter.text(c, egui::Align2::CENTER_CENTER, text, style::mono(size), colour);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ChainDesc, Kind, PluginDesc, Session, Strip};
    use egui::PointerButton;

    #[test]
    fn layout_mixed_chain() {
        // Four VST plugins, then a rack whose chain 0 holds two small built-ins.
        let kinds = [
            TileKind::Device(W_DEV),
            TileKind::Device(W_DEV),
            TileKind::Device(W_DEV),
            TileKind::Device(W_DEV),
            TileKind::Rack(Some((0, vec![W_SMALL; 2]))),
        ];
        let row = layout(&kinds, 1078.0);
        let xs: Vec<f32> = row.iter().map(|p| p.x + 22.0).collect();
        // Screen x with the content starting at 22 (spec 2.1: 22, 218, 414, 610; rack at 806).
        assert_eq!(&xs[..5], &[22.0, 218.0, 414.0, 610.0, 806.0]);
        assert_eq!(row[4].w, W_RACK);
        assert_eq!(
            row[5],
            Placed {
                slot: Slot::InChain {
                    rack: 4,
                    chain: 0,
                    idx: 0
                },
                x: 1026.0,
                w: W_SMALL
            }
        );
        assert_eq!(row[6].x, 1202.0);
        assert_eq!(
            row[7],
            Placed {
                slot: Slot::AddTo { rack: 4, chain: 0 },
                x: 1378.0,
                w: W_ADD
            }
        );
        assert_eq!(row[8].slot, Slot::Drop);
        assert_eq!(row[8].x, 1494.0);
        assert_eq!(row[8].w, DROP_MIN);
        assert_eq!(extent(&row), 1754.0);
    }

    #[test]
    fn drop_zone_fills_view() {
        let row = layout(&[], 1078.0);
        assert_eq!(
            row,
            vec![Placed {
                slot: Slot::Drop,
                x: 0.0,
                w: 1078.0
            }]
        );
        // 24e: after four tiles the zone runs 806..1100.
        let row = layout(&[const { TileKind::Device(W_DEV) }; 4], 1078.0);
        assert_eq!((row[4].x + 22.0, row[4].x + 22.0 + row[4].w), (806.0, 1100.0));
        // Rack with an empty chain list: no chain tiles, no "+ Add to".
        let row = layout(&[TileKind::Rack(None)], 100.0);
        assert_eq!(row.len(), 2);
        assert_eq!(row[1].x, 242.0);
    }

    #[test]
    fn widths_and_folded_rack_layout() {
        let mut app = test_app();
        let ch = &mut app.chans[app.cur];
        ch.s.plugins[0] = PluginDesc::builtin(crate::model::BUILTIN_TUNER, "Strobe Tuner");
        ch.s.plugins[1] = PluginDesc::builtin(crate::model::BUILTIN_GATE, "Adaptive Gate");
        ch.live = crate::device::load_chain(&ch.s.plugins, 48000.0, 256, &mut Vec::new());
        let placed = |ch: &Channel| {
            let kinds: Vec<_> = views(ch, &HashSet::new()).iter().map(|v| v.kind(Some(0))).collect();
            layout(&kinds, 800.0)
        };
        let row = placed(ch);
        assert_eq!(
            row[..5].iter().map(|p| p.w).collect::<Vec<_>>(),
            [330.0, 230.0, 170.0, 236.0, 170.0]
        );
        ch.s.plugins[3].chains.as_mut().unwrap()[0].plugins[0].folded = true;
        assert_eq!(placed(ch)[4].w, 24.0);
        ch.s.plugins[0].folded = true;
        ch.live[1] = Live::Unloaded;
        ch.s.plugins[3].folded = true;
        let row = placed(ch);
        assert_eq!(
            row[..4].iter().map(|p| p.w).collect::<Vec<_>>(),
            [24.0, 170.0, 170.0, 24.0]
        );
        assert_eq!(row[4].slot, Slot::Drop);
        assert_eq!(row.len(), 5);
    }

    #[test]
    fn missing_and_unloaded_are_distinct_inside_and_outside_racks() {
        let mut app = test_app();
        let ch = &mut app.chans[app.cur];
        ch.live[0] = Live::Unloaded;
        ch.live[3] = Live::Rack(vec![vec![None], vec![]]);
        let v = views(ch, &app.missing_plugins);
        assert!(matches!(v[0].dev.body, Body::Unloaded));
        assert!(matches!(v[2].dev.body, Body::Missing));
        assert!(matches!(v[3].chains.as_ref().unwrap()[0].devs[0].body, Body::Unloaded));
        app.missing_plugins.insert(crate::model::BUILTIN_LIMITER.into());
        let v = views(ch, &app.missing_plugins);
        assert!(matches!(v[3].chains.as_ref().unwrap()[0].devs[0].body, Body::Missing));
    }

    #[test]
    fn drop_targets_between_lists_and_onto_chain_rows() {
        let top = |dev| DevLoc {
            strip: 4,
            dev,
            chain: None,
        };
        let child = |c, i| DevLoc {
            chain: Some((c, i)),
            ..top(1)
        };
        let tile = |x, w| Rect::from_min_size(pos2(x, 0.0), vec2(w, 100.0));
        let rack = tile(176.0, W_RACK);
        let row = chain_row(field_rect(rack), 1).unwrap().row;
        let slots = DropSlots {
            tiles: vec![
                (top(0), tile(0.0, W_SMALL)),
                (top(1), rack),
                (child(0, 0), tile(418.0, W_SMALL)),
                (child(0, 1), tile(594.0, W_SMALL)),
                (top(2), tile(886.0, W_RACK)),
            ],
            rows: vec![(child(1, 3), row)],
        };
        let target = |from, x| slots.target((from, 1), false, pos2(x, 10.0));
        let (to, marker) = slots.target((top(0), 1), false, row.center()).unwrap();
        assert_eq!(to, child(1, 3));
        assert_eq!(marker, Rect::from_min_size(row.min, vec2(4.0, 17.0)));
        assert_eq!(target(top(0), 440.0).unwrap().0, child(0, 0));
        let (to, marker) = target(top(0), 560.0).unwrap();
        assert_eq!(to, child(0, 1));
        assert_eq!(marker, tile(589.0, 4.0));
        assert_eq!(target(child(0, 1), 50.0).unwrap().0, top(0));
        assert_eq!(target(child(0, 1), 1600.0).unwrap().0, top(3));
        assert_eq!(target(child(0, 1), 440.0).unwrap().0, child(0, 0));
        assert_eq!(
            slots.target((child(0, 0), 1), false, row.center()).unwrap().0,
            child(1, 3)
        );
        assert_eq!(slots.target((top(2), 1), true, row.center()).unwrap().0, top(1));
        assert_eq!(slots.target((top(2), 1), true, pos2(450.0, 10.0)).unwrap().0, top(1));
        assert!(slots.target((top(2), 1), true, pos2(700.0, 10.0)).is_none());
        for x in [450.0, 530.0, 600.0] {
            assert!(target(child(0, 0), x).is_none());
        }
        // A two-device block of the chain: a gap at its end is no target either.
        let pair = |x| slots.target((child(0, 0), 2), false, pos2(x, 10.0));
        assert_eq!(target(child(0, 0), 700.0).unwrap().0, child(0, 2));
        assert!(pair(700.0).is_none());
        assert_eq!(pair(50.0).unwrap().0, top(0));
        assert!(target(top(0), 10.0).is_none());
        assert!(target(top(0), 160.0).is_none());
        assert!(
            slots
                .target((top(0), 1), false, pos2(rack.left() + 29.0, row.center().y))
                .is_none()
        );
    }

    #[test]
    fn header_geometry() {
        // Limiter at x=22 in 24b: tile 22..211 x 625..733.
        let t = Rect::from_min_size(pos2(22.0, 625.0), vec2(W_DEV, 109.0));
        assert_eq!(field_rect(t), Rect::from_min_max(pos2(26.0, 647.0), pos2(208.0, 730.0)));
        assert_eq!(dot_center(t), pos2(33.0, 635.0));
        assert_eq!(dot_rect(t), Rect::from_min_max(pos2(27.0, 629.0), pos2(39.0, 641.0)));
        assert_eq!(x_rect(t), Rect::from_min_max(pos2(195.0, 628.0), pos2(209.0, 642.0)));
        assert_eq!(name_clip(t).min.x, 44.0);
    }

    #[test]
    fn rack_rows() {
        // Rack at 806 in 24f: field x 810..1038 (exclusive end), 3 rows fit.
        let t = Rect::from_min_size(pos2(806.0, 625.0), vec2(W_RACK, 109.0));
        let f = field_rect(t);
        let r0 = chain_row(f, 0).unwrap();
        assert_eq!(r0.vol.min.x, 962.0);
        assert_eq!(r0.vol.max.x, 1004.0);
        assert_eq!(r0.pan.min.x, 1006.0);
        assert_eq!(r0.active.min.x, 812.0);
        assert_eq!(r0.row.min.y, 649.0);
        assert!(chain_row(f, 2).is_some());
        assert!(chain_row(f, 3).is_none());
        assert_eq!(add_chain_rect(f).min.y, 714.0);
    }

    #[test]
    fn chain_value_maths() {
        assert!((vol_fill(0.0, 42.0) - 35.7).abs() < 1e-4);
        assert_eq!(vol_fill(-80.0, 42.0), 0.0);
        assert_eq!(vol_text(-70.0), "-inf");
        assert_eq!(vol_text(0.0), "0.0");
        assert_eq!(vol_text(-12.34), "-12.3");
        assert!(vol_reset().abs() < 1e-5);
        // 150 px up covers the whole range; Shift is 4x finer.
        assert!((vol_drag(-70.0, 1.0) - 6.0).abs() < 1e-4);
        assert!((fader_pos(vol_drag(0.0, -15.0 / 150.0)) - 0.75).abs() < 1e-4);
        assert!((fader_pos(vol_drag(0.0, -15.0 / 600.0)) - 0.825).abs() < 1e-4);
        assert_eq!(vol_drag(0.0, -2.0), -70.0);
        assert_eq!(vol_typed(-1000.0), -70.0);
        assert!((vol_typed(20.0) - 6.0).abs() < 1e-5);
        assert!((vol_typed(-6.0) + 6.0).abs() < 1e-3);
        assert_eq!(pan_text(0.0), "C");
        assert_eq!(pan_text(-1.0), "50L");
        assert_eq!(pan_text(0.36), "18R");
        assert!((pan_drag(0.0, 75.0 / 150.0) - 1.0).abs() < 1e-5);
        assert!((pan_drag(0.0, -30.0 / 600.0) + 0.1).abs() < 1e-5);
        assert!((pan_typed(-25.0) + 0.5).abs() < 1e-6);
        assert_eq!(pan_typed(500.0), 1.0);
    }

    fn test_app() -> App {
        let mut sess = Session::default();
        let mut s = Strip::new(Kind::Return, "Monitor", 1, 0);
        let mut rack = PluginDesc::rack();
        if let Some(cs) = rack.chains.as_mut() {
            cs[0]
                .plugins
                .push(PluginDesc::builtin(crate::model::BUILTIN_LIMITER, "Limiter"));
            cs.push(ChainDesc::new("Chain 2"));
        }
        s.plugins = vec![
            PluginDesc::builtin(crate::model::BUILTIN_UTILITY, "Utility"),
            PluginDesc::builtin(crate::model::BUILTIN_LIMITER, "Limiter"),
            PluginDesc {
                uid: 0,
                path: "/nonexistent/Missing.so".into(),
                cid: String::new(),
                name: "Missing".into(),
                enabled: true,
                state: String::new(),
                chains: None,
                sidechain: None,
                folded: false,
            },
            rack,
        ];
        let n = sess.strips.len();
        sess.strips.insert(n.saturating_sub(1), s);
        let mut app = App::blank(sess);
        let i = app.chans.iter().position(|c| c.s.name == "Monitor").unwrap();
        let mut errs = Vec::new();
        app.chans[i].live = crate::device::load_chain(&app.chans[i].s.plugins, 48000.0, 256, &mut errs);
        app.cur = i;
        app.sel = vec![i];
        app
    }

    fn input(t: f64, events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 760.0))),
            time: Some(t),
            events,
            ..Default::default()
        }
    }

    /// Runs frames: hover, press, release at `p`. Returns the commands queued in the release frame.
    fn click(app: &mut App, ctx: &egui::Context, t0: f64, p: Pos2) -> Vec<Cmd> {
        let press = |pressed| egui::Event::PointerButton {
            pos: p,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let frames = [
            vec![egui::Event::PointerMoved(p)],
            vec![press(true)],
            vec![press(false)],
            vec![],
        ];
        let mut out = Vec::new();
        for (k, ev) in frames.into_iter().enumerate() {
            app.cmds.clear();
            app.map_ctrls.clear();
            ctx.run_ui(input(t0 + 0.02 * k as f64, ev), |ui| show(app, ui))
                .textures_delta
                .clear();
            out.append(&mut app.cmds);
        }
        out
    }

    /// Finds the text shape whose text starts with `prefix` in a frame's output.
    fn text_shape(out: &egui::FullOutput, prefix: &str) -> Option<(Pos2, std::sync::Arc<egui::Galley>)> {
        out.shapes.iter().find_map(|cs| match &cs.shape {
            egui::Shape::Text(t) if t.galley.job.text.starts_with(prefix) => Some((t.pos, t.galley.clone())),
            _ => None,
        })
    }

    #[test]
    fn drop_hint_lines_share_left_edge() {
        let mut app = test_app();
        app.chans[app.cur].s.plugins.clear();
        app.chans[app.cur].live.clear();
        let ctx = egui::Context::default();
        let mut out = None;
        for k in 0..2 {
            let mut o = ctx.run_ui(input(k as f64 * 0.02, vec![]), |ui| show(&mut app, ui));
            o.textures_delta.clear();
            out = Some(o);
        }
        let out = out.unwrap();
        let (pos, g) = text_shape(&out, "Drop Audio Effects Here").expect("drop hint drawn");
        assert_eq!(g.rows.len(), 2);
        assert_eq!(g.rows[0].pos.x, g.rows[1].pos.x);
        // The block (its longer second line) is centred in the zone 22..1100.
        let mid = pos.x + g.rows[0].pos.x + g.size().x / 2.0;
        assert!((mid - 561.0).abs() <= 1.0, "block centre {mid}");
    }

    #[test]
    fn leveler_controls_leave_display_clicks_for_the_editor() {
        let mut app = test_app();
        let ch = &mut app.chans[app.cur];
        let desc = PluginDesc::builtin(crate::model::BUILTIN_2A, "RL-2A");
        let dev = crate::device::load(&desc, 48000.0, 128).unwrap();
        ch.s.plugins = vec![desc];
        ch.live = vec![Live::Dev(dev.clone())];
        let ctx = egui::Context::default();
        ctx.run_ui(input(0.0, vec![]), |ui| show(&mut app, ui))
            .textures_delta
            .clear();
        let origin = pos2(26.0, 667.0);
        assert!(click(&mut app, &ctx, 0.2, origin + vec2(306.0, 50.0)).is_empty());
        assert_eq!(dev.imp.params()[4].get(), 1.0);
        assert!(app.dirty);
        assert!(click(&mut app, &ctx, 0.4, origin + vec2(46.0, 45.0)).is_empty());
        assert!(app.panel_ui.levelers.is_empty());
        let clicks = click(&mut app, &ctx, 2.0, origin + vec2(208.0, 20.0));
        assert!(matches!(clicks.as_slice(), [Cmd::SelectDev(_)]));
        assert!(!app.panel_ui.levelers.is_empty());
    }

    #[test]
    fn headless_frames_and_clicks() {
        let mut app = test_app();
        let si = app.cur;
        let ctx = egui::Context::default();
        for k in 0..3 {
            app.map_ctrls.clear();
            ctx.run_ui(input(k as f64 * 0.02, vec![]), |ui| show(&mut app, ui))
                .textures_delta
                .clear();
        }
        assert!(app.cmds.is_empty());
        // Panel 641..760 (no status bar here); tiles start at y 645, x 22.
        let devon: Vec<_> = app.map_ctrls.iter().map(|(_, t)| *t).collect();
        let id = app.chans[si].s.id;
        assert_eq!(devon, (0..4).map(|i| Target::DevOn(id, i)).collect::<Vec<_>>());
        assert_eq!(
            app.map_ctrls[0].0,
            Rect::from_min_max(pos2(27.0, 649.0), pos2(39.0, 661.0))
        );

        let cmds = click(&mut app, &ctx, 1.0, pos2(33.0, 655.0));
        assert_eq!(
            cmds,
            vec![Cmd::ToggleDev(DevLoc {
                strip: si,
                dev: 0,
                chain: None
            })]
        );

        // "x" of the second tile (Limiter at 198).
        let cmds = click(&mut app, &ctx, 2.0, pos2(198.0 + W_SMALL - 10.0, 655.0));
        assert_eq!(
            cmds,
            vec![Cmd::DeleteDev(DevLoc {
                strip: si,
                dev: 1,
                chain: None
            })]
        );

        // Header of the missing plugin selects it.
        let cmds = click(&mut app, &ctx, 3.0, pos2(500.0, 655.0));
        assert_eq!(
            cmds,
            vec![Cmd::SelectDev(DevLoc {
                strip: si,
                dev: 2,
                chain: None
            })]
        );

        // Rack at 550: "+ Add Chain" and the in-chain Limiter's dot (tile at 792). Tiles are
        // 109 pt tall, scroll bar or not.
        let cmds = click(&mut app, &ctx, 4.0, pos2(550.0 + 118.0, 645.0 + 109.0 - 4.0 - 8.0));
        assert_eq!(cmds, vec![Cmd::AddChain(si, 3)]);
        let cmds = click(&mut app, &ctx, 5.0, pos2(792.0 + 11.0, 655.0));
        assert_eq!(
            cmds,
            vec![Cmd::ToggleDev(DevLoc {
                strip: si,
                dev: 3,
                chain: Some((0, 0))
            })]
        );

        // Selecting chain 2 shows its (empty) device list: "+ Add to" follows the rack at 792.
        let row1_y = 645.0 + 22.0 + 2.0 + 19.0 + 8.0;
        let cmds = click(&mut app, &ctx, 6.0, pos2(650.0, row1_y));
        assert!(cmds.is_empty());
        let cmds = click(&mut app, &ctx, 7.0, pos2(792.0 + 55.0, 700.0));
        assert_eq!(
            cmds,
            vec![Cmd::OpenBrowser(BrowserTarget {
                strip: si,
                chain: Some((3, 1))
            })]
        );

        // Active square of chain 1 flips the description and marks the session dirty.
        app.dirty = false;
        let _ = click(&mut app, &ctx, 8.0, pos2(550.0 + 4.0 + 9.0, row1_y));
        let rack = &app.chans[si].s.plugins[3];
        assert!(!rack.chains.as_ref().unwrap()[1].active);
        assert!(app.dirty);

        // Drop zone after the "+ Add to" zone opens the browser for the strip.
        let cmds = click(&mut app, &ctx, 9.0, pos2(1050.0, 700.0));
        assert_eq!(cmds, vec![Cmd::OpenBrowser(BrowserTarget { strip: si, chain: None })]);
    }

    #[test]
    fn a_long_chain_keeps_the_tile_height_and_puts_its_scroll_bar_under_the_tiles() {
        // The heights of the tiles drawn (their backgrounds start at the row's top), and the
        // lowest point anything else in the row reaches.
        let tiles = |n: usize| {
            let mut app = test_app();
            let ch = &mut app.chans[app.cur];
            let desc = PluginDesc::builtin(crate::model::BUILTIN_UTILITY, "Utility");
            ch.s.plugins = vec![desc.clone(); n];
            ch.live = crate::device::load_chain(&ch.s.plugins, 48000.0, 256, &mut Vec::new());
            let ctx = egui::Context::default();
            let mut out = None;
            for k in 0..3 {
                let mut o = ctx.run_ui(input(k as f64 * 0.02, vec![]), |ui| show(&mut app, ui));
                o.textures_delta.clear();
                out = Some(o);
            }
            let rects: Vec<Rect> = out
                .unwrap()
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Rect(r) if r.fill != Color32::TRANSPARENT => Some(r.rect),
                    _ => None,
                })
                .collect();
            // The panel spans the window's width; its tile row starts 4 pt under its top.
            let top = rects.iter().find(|r| r.width() >= 1100.0).expect("panel").top() + 4.0;
            let heights: Vec<f32> = rects
                .iter()
                .filter(|r| (r.top() - top).abs() < 0.5 && r.height() > 50.0 && r.width() < 600.0)
                .map(|r| r.height())
                .collect();
            assert!(!heights.is_empty(), "{n} tiles: {rects:?}");
            let bottom = top + heights[0];
            // A scroll bar is a thin rect along the row: it must sit below the tiles.
            let bars: Vec<Rect> = rects
                .iter()
                .copied()
                .filter(|r| r.height() <= 8.0 && r.width() > 100.0 && r.top() > top)
                .collect();
            (heights, bottom, bars)
        };
        let (short, _, none) = tiles(1);
        assert!(none.is_empty(), "{none:?}");
        let (long, bottom, bars) = tiles(30);
        assert!(long.iter().chain(&short).all(|h| *h == short[0]), "{short:?} {long:?}");
        assert!(!bars.is_empty(), "the long chain overflows and shows a scroll bar");
        for bar in bars {
            assert!(
                bar.top() >= bottom,
                "the scroll bar {bar:?} covers the tiles ending at {bottom}"
            );
        }
    }
}
