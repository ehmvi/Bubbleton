//! The OS clipboard carries a label. Device state and routing stay in this process.
use super::*;
use crate::engine::Meter;
use crate::ui::history::visit;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

#[derive(Default, Clone)]
enum Contents {
    #[default]
    Empty,
    Devices(Vec<PluginDesc>),
    Strips(Vec<Strip>),
}

#[derive(Default)]
pub(in crate::ui) struct Clipboard {
    contents: Contents,
    pub(in crate::ui) label: Option<String>,
    // Strip ids can be recycled after a rebuild. A meter follows the strip through reorders.
    sources: HashMap<u32, Weak<Meter>>,
}

fn reset_ids(plugins: &mut [PluginDesc]) {
    visit(plugins, &mut |p| p.uid = 0);
}

pub(super) fn copy(app: &mut App, cut: bool) {
    let selection = app.selection();
    if selection.is_none() && (cut || app.devsel.is_some()) {
        return;
    }
    app.sync_plugin_states();
    let (contents, label) = if let Some(b) = selection {
        let Some(devices) = b.devices(app) else { return };
        let mut devices = devices.to_vec();
        reset_ids(&mut devices);
        let label = if let [d] = devices.as_slice() {
            d.name.clone()
        } else {
            format!("{} devices", devices.len())
        };
        (Contents::Devices(devices), label)
    } else {
        let mut strips: Vec<_> = selected_roots(app)
            .into_iter()
            .flat_map(|i| &app.chans[i..block_end(&app.chans, i)])
            .map(|ch| ch.s.clone())
            .collect();
        let label = match strips.as_slice() {
            [] => {
                app.status = "Return tracks and Main can't be copied".into();
                return;
            }
            [s] => s.name.clone(),
            _ => format!("{} tracks", strips.len()),
        };
        for s in &mut strips {
            reset_ids(&mut s.plugins);
        }
        (Contents::Strips(strips), label)
    };
    app.status = format!("Copied {label}");
    app.core.clipboard = Clipboard {
        contents,
        label: Some(label),
        sources: app
            .chans
            .iter()
            .map(|ch| (ch.s.id, Arc::downgrade(&ch.meter)))
            .collect(),
    };
    if cut && let Some(b) = selection {
        delete_block(app, b, false);
    }
}

pub(super) fn paste(app: &mut App) {
    match app.core.clipboard.contents.clone() {
        Contents::Empty => {}
        Contents::Devices(mut devices) => {
            let at = match app.selection() {
                Some(b) if b.first.chain.is_some() && devices.iter().any(PluginDesc::is_rack) => DevLoc {
                    dev: b.first.dev + 1,
                    chain: None,
                    ..b.first
                },
                Some(b) => b.first.at(b.end()),
                None => {
                    let Some(ch) = app.chans.get(app.cur) else { return };
                    DevLoc {
                        strip: app.cur,
                        dev: ch.s.plugins.len(),
                        chain: None,
                    }
                }
            };
            check_sources(app, &mut devices);
            paste_devices(app, at, devices);
        }
        Contents::Strips(mut strips) => {
            let (at, parent) = if app.cur < app.n_tracks() {
                (block_end(&app.chans, app.cur), app.chans[app.cur].s.parent)
            } else {
                (app.n_tracks(), 0)
            };
            for s in &mut strips {
                check_sources(app, &mut s.plugins);
            }
            let mut failed = Vec::new();
            insert_strips(app, strips, at, parent, &mut failed);
            report(app, failed);
        }
    }
}

fn check_sources(app: &App, devices: &mut [PluginDesc]) {
    visit(devices, &mut |p| {
        if let Some(id) = p.sidechain
            && id != 0
            && !app.core.clipboard.sources.get(&id).is_some_and(|source| {
                app.chans
                    .iter()
                    .any(|ch| ch.s.id == id && source.ptr_eq(&Arc::downgrade(&ch.meter)))
            })
        {
            p.sidechain = None;
        }
    });
}

/// The live side of pasted devices: the built-ins at once, the plugins on the loader thread
/// (behind "LOADING PLUGINS...", which then names the failures), so a slow plugin cannot
/// freeze the window. Their slots are filled in place once loaded.
fn load(app: &mut App, devices: &[PluginDesc], active: bool, failed: &mut Vec<String>) -> Vec<Live> {
    let (sr, block) = rate(app);
    let mut errors = Vec::new();
    let live = device::load_builtins_active(devices, active, sr, block, &mut errors);
    crate::ui::app::record_builtin_failures(devices, &live, active, &mut app.missing_plugins, failed);
    if device::wants_plugin(devices, active) {
        app.load_added(devices);
    }
    live
}

fn report(app: &mut App, failed: Vec<String>) {
    if !failed.is_empty() {
        app.status = format!("Could not load: {}", failed.join(", "));
    }
}

fn insert_strips(app: &mut App, mut strips: Vec<Strip>, at: usize, parent: u32, failed: &mut Vec<String>) {
    let ids = fresh_ids(app, strips.len());
    if ids.len() != strips.len() || strips.is_empty() || at > app.chans.len() {
        return;
    }
    let mapping: HashMap<_, _> = strips.iter().map(|s| s.id).zip(ids).collect();
    let mut copies = Vec::with_capacity(strips.len());
    let returns = app.n_returns();
    for mut s in strips.drain(..) {
        let Some(&id) = mapping.get(&s.id) else { return };
        s.id = id;
        s.parent = mapping.get(&s.parent).copied().unwrap_or(parent);
        // A copy is a new strip: it never shares the device identity of its source.
        s.win = 0;
        if s.sends.len() < returns {
            s.sends.resize(returns, model::DB_OFF);
        }
        reset_ids(&mut s.plugins);
        let mut ch = Channel::new(s);
        ch.live = load(app, &ch.s.plugins, ch.s.active, failed);
        copies.push(ch);
    }
    app.chans.splice(at..at, copies);
    select(app, at, false, false);
    app.identify_devices();
    app.touch_structure();
}

pub(super) fn duplicate_selected(app: &mut App) {
    app.sync_plugin_states();
    let mut failed = Vec::new();
    for &r in selected_roots(app).iter().rev() {
        let end = block_end(&app.chans, r);
        let strips = app.chans[r..end].iter().map(|ch| ch.s.clone()).collect();
        insert_strips(app, strips, end, app.chans[r].s.parent, &mut failed);
    }
    report(app, failed);
}

pub(super) fn paste_devices(app: &mut App, at: DevLoc, mut plugins: Vec<PluginDesc>) {
    let (chain, i) = split(at);
    if plugins.is_empty()
        || at.list(app).is_none_or(|list| i > list.len())
        || (chain.is_some() && plugins.iter().any(PluginDesc::is_rack))
    {
        return;
    }
    reset_ids(&mut plugins);
    let active = list_active(&app.chans[at.strip], chain);
    let mut failed = Vec::new();
    let live = load(app, &plugins, active, &mut failed);
    let Some((descs, mut slots)) = list_mut(app, at.strip, chain) else {
        return;
    };
    let count = plugins.len();
    descs.splice(i..i, plugins);
    for (j, slot) in live.into_iter().enumerate() {
        slots.insert(i + j, slot);
    }
    if chain.is_none() {
        top_devs_moved(app, at.strip, |j| Some(if j >= i { j + count } else { j }));
    }
    close_browser_after_dev_edit(app, at.strip, chain, None);
    app.select_block(Block { first: at, count });
    app.identify_devices();
    app.touch_structure();
    report(app, failed);
}
