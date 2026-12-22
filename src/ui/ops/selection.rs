//! A selection never crosses the boundary of a strip, rack or chain.
use super::{App, DevLoc, PluginDesc, dev_exists, split};

#[derive(Default)]
pub(in crate::ui) struct Selection {
    anchor: Option<(DevLoc, usize)>,
    pub(super) extras: Vec<DevLoc>,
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
}

impl App {
    pub(in crate::ui) fn selection(&self) -> Option<Block> {
        let focus = self.devsel?;
        let i = focus.index();
        let n = focus.list(self)?.len();
        if i >= n {
            return None;
        }
        let anchor = self
            .dev_ui
            .selection
            .anchor
            .filter(|&(loc, _)| loc == focus)
            .map_or(i, |(_, j)| j.min(n - 1));
        Some(Block {
            first: focus.at(i.min(anchor)),
            count: i.abs_diff(anchor) + 1,
        })
    }

    pub(in crate::ui) fn block_at(&self, loc: DevLoc) -> Option<Block> {
        if let Some(b) = self.selection().filter(|b| b.contains(loc)) {
            return Some(b);
        }
        dev_exists(self, loc).then_some(Block { first: loc, count: 1 })
    }

    pub(in crate::ui) fn selected(&self, loc: DevLoc) -> bool {
        self.selection()
            .is_some_and(|b| b.contains(loc) || (b.first.same_list(loc) && self.dev_ui.selection.extras.contains(&loc)))
    }

    pub(in crate::ui) fn select_block(&mut self, b: Block) {
        let focus = b.first.at(b.end() - 1);
        self.devsel = Some(focus);
        self.dev_ui.selection = Selection {
            anchor: Some((focus, b.first.index())),
            extras: Vec::new(),
        };
        if let Some((c, _)) = focus.chain
            && let Some(ch) = self.chans.get(focus.strip)
        {
            self.dev_ui.chain_sel.insert((ch.s.id, focus.dev), c);
        }
    }

    pub(super) fn select_device(&mut self, loc: DevLoc, shift: bool, command: bool) {
        if !dev_exists(self, loc) {
            return;
        }
        let old = self.devsel.filter(|&d| d.same_list(loc) && dev_exists(self, d));
        let sel = &mut self.dev_ui.selection;
        if !shift && command && old.is_some_and(|d| d != loc) {
            if let Some(i) = sel.extras.iter().position(|&d| d == loc) {
                sel.extras.remove(i);
            } else {
                sel.extras.push(loc);
            }
            return;
        }
        sel.extras.clear();
        sel.anchor = if shift {
            old.map(|d| {
                let anchor = sel
                    .anchor
                    .filter(|&(focus, _)| focus == d)
                    .map_or(d.index(), |(_, i)| i);
                (loc, anchor)
            })
        } else {
            Some((loc, loc.index()))
        };
        self.devsel = Some(loc);
    }
}
