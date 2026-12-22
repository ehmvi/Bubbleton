//! Device selection of the panel: a focus, a Shift range in the focus's list and a set of
//! Ctrl-toggled devices (select-edits 2.1). A selection never crosses the boundary of a
//! strip, rack or chain.
use super::{App, DevLoc, PluginDesc, desc_at, dev_exists, split};

#[derive(Default)]
pub(in crate::ui) struct Selection {
    /// The range record: the uids of the focus it belongs to and of its far end. Uids, like
    /// the Ctrl set's, so an edit that shifts indices never makes the range cover a device
    /// nobody selected, or drop one that is still there.
    anchor: Option<(u64, u64)>,
    /// Ctrl-toggled devices, by device uid: an edit that shifts indices can never make the set
    /// name another device.
    pub(super) extras: Vec<u64>,
}

impl DevLoc {
    pub(in crate::ui) fn index(self) -> usize {
        split(self).1
    }

    pub(in crate::ui) fn at(mut self, i: usize) -> Self {
        match &mut self.chain {
            Some((_, j)) => *j = i,
            None => self.dev = i,
        }
        self
    }

    pub(in crate::ui) fn same_list(self, other: Self) -> bool {
        self.strip == other.strip && split(self).0 == split(other).0
    }

    pub(super) fn list(self, app: &App) -> Option<&[PluginDesc]> {
        let top = &app.chans.get(self.strip)?.s.plugins;
        Some(match self.chain {
            Some((c, _)) => &top.get(self.dev)?.chains.as_ref()?.get(c)?.plugins,
            None => top,
        })
    }
}

/// A valid, non-empty block, in list order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) struct Block {
    pub(in crate::ui) first: DevLoc,
    pub(in crate::ui) count: usize,
}

impl Block {
    pub(in crate::ui) fn end(self) -> usize {
        self.first.index() + self.count
    }

    pub(in crate::ui) fn contains(self, loc: DevLoc) -> bool {
        self.first.same_list(loc) && (self.first.index()..self.end()).contains(&loc.index())
    }

    pub(in crate::ui) fn devices(self, app: &App) -> Option<&[PluginDesc]> {
        self.first.list(app)?.get(self.first.index()..self.end())
    }

    pub(in crate::ui) fn has_rack(self, app: &App) -> bool {
        self.devices(app).is_some_and(|d| d.iter().any(PluginDesc::is_rack))
    }
}

impl App {
    /// The resolved range: the focus and the range end in its list, clipped to the list.
    pub(in crate::ui) fn selection(&self) -> Option<Block> {
        let focus = self.devsel?;
        let i = focus.index();
        let list = focus.list(self)?;
        if i >= list.len() {
            return None;
        }
        let anchor = self
            .dev_ui
            .selection
            .anchor
            .filter(|&(uid, _)| uid != 0 && uid == list[i].uid)
            .and_then(|(_, end)| list.iter().position(|d| d.uid == end))
            .unwrap_or(i);
        Some(Block {
            first: focus.at(i.min(anchor)),
            count: i.abs_diff(anchor) + 1,
        })
    }

    /// The block an edit aimed at `loc` works on (select-edits 2.2): the range when `loc`
    /// lies inside it, else `loc` alone.
    pub(in crate::ui) fn block_at(&self, loc: DevLoc) -> Option<Block> {
        if let Some(b) = self.selection().filter(|b| b.contains(loc)) {
            return Some(b);
        }
        dev_exists(self, loc).then_some(Block { first: loc, count: 1 })
    }

    /// Indices in the focus's list of the Ctrl-toggled devices that still exist there.
    pub(super) fn extra_indices(&self) -> Vec<usize> {
        let Some(focus) = self.devsel else { return Vec::new() };
        let extras = &self.dev_ui.selection.extras;
        focus.list(self).map_or_else(Vec::new, |list| {
            (0..list.len()).filter(|&i| extras.contains(&list[i].uid)).collect()
        })
    }

    /// Drawn as selected: inside the range, or Ctrl-toggled in the focus's list.
    pub(in crate::ui) fn selected(&self, loc: DevLoc) -> bool {
        self.selection().is_some_and(|b| {
            b.contains(loc)
                || (b.first.same_list(loc)
                    && desc_at(self, loc).is_some_and(|d| self.dev_ui.selection.extras.contains(&d.uid)))
        })
    }

    /// Selects block `b` with the focus on its last device and the range end on its first,
    /// and shows the chain it sits in.
    pub(in crate::ui) fn select_block(&mut self, b: Block) {
        let focus = b.first.at(b.end() - 1);
        self.devsel = Some(focus);
        self.identify_devices();
        let uid = |loc| desc_at(self, loc).map(|d| d.uid);
        self.dev_ui.selection = Selection {
            anchor: uid(focus).zip(uid(b.first)),
            extras: Vec::new(),
        };
        if let Some((c, _)) = focus.chain
            && let Some(ch) = self.chans.get(focus.strip)
        {
            self.dev_ui.chain_sel.insert((ch.s.id, focus.dev), c);
        }
    }

    /// A click on a device title: plain, with Shift (extend the range from its anchor) or
    /// with Ctrl/Cmd (toggle in the set). Shift wins over Ctrl.
    pub(super) fn select_device(&mut self, loc: DevLoc, shift: bool, command: bool) {
        if !dev_exists(self, loc) {
            return;
        }
        let old = self.devsel.filter(|&d| d.same_list(loc) && dev_exists(self, d));
        if !shift && command && old.is_some_and(|d| d != loc) {
            // A device inserted since the last checkpoint may still have no uid.
            self.identify_devices();
            let Some(uid) = desc_at(self, loc).map(|d| d.uid) else {
                return;
            };
            let extras = &mut self.dev_ui.selection.extras;
            match extras.iter().position(|&u| u == uid) {
                Some(i) => {
                    extras.remove(i);
                }
                None => extras.push(uid),
            }
            return;
        }
        self.identify_devices();
        let uid = |loc| desc_at(self, loc).map(|d| d.uid);
        let here = uid(loc);
        let anchor = if shift {
            // The far end stays where it was; without a range, the old focus is the far end.
            let far = old.and_then(uid).map(|d| {
                self.dev_ui
                    .selection
                    .anchor
                    .filter(|&(focus, _)| focus == d)
                    .map_or(d, |(_, end)| end)
            });
            here.zip(far)
        } else {
            here.map(|u| (u, u))
        };
        self.dev_ui.selection = Selection {
            anchor,
            extras: Vec::new(),
        };
        self.devsel = Some(loc);
    }
}
