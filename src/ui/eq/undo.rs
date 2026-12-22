//! The editor's own history. It lives with the window and is never saved; the
//! application-wide undo only hears that the device changed.
use crate::dsp::eq::Settings;

/// Oldest steps are dropped beyond this many.
pub(super) const DEPTH: usize = 200;
/// Changes closer together than this, in seconds, form one step (a drag, a wheel turn).
pub(in crate::ui) const MERGE: f64 = 0.6;

#[derive(Default)]
pub(super) struct History {
    undo: Vec<Settings>,
    redo: Vec<Settings>,
    /// Time of the last recorded change, or none so the next change opens a step.
    last: Option<f64>,
}

/// Listen is momentary: holding it is not an edit and must not come back on undo.
pub(super) fn without_solo(s: &Settings) -> Settings {
    let mut s = s.clone();
    s.bands.iter_mut().for_each(|b| b.solo = false);
    s
}

impl History {
    /// Undo or Redo into `current`. The frame that steps records nothing, and the next
    /// edit opens a new step. Nothing outlives the frame: a step that finds the device
    /// already in the stored state (the main window's undo put it there) changes nothing
    /// and must not swallow a later edit.
    pub(super) fn step(&mut self, current: &mut Settings, redo: bool) -> bool {
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        let Some(state) = from.pop() else { return false };
        to.push(without_solo(current));
        *current = state;
        self.last = None;
        true
    }

    /// Whether Undo (or Redo) has a step to take.
    pub(super) fn can(&self, redo: bool) -> bool {
        !if redo { &self.redo } else { &self.undo }.is_empty()
    }

    /// Call once per frame in which an edit changed the settings, with the state from
    /// the frame's start.
    pub(super) fn record(&mut self, before: &Settings, now: f64) {
        if self.last.is_none_or(|last| now - last > MERGE) {
            self.undo.push(without_solo(before));
            self.redo.clear();
            if self.undo.len() > DEPTH {
                self.undo.remove(0);
            }
        }
        self.last = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(scale: f64) -> Settings {
        Settings {
            scale,
            ..Settings::default()
        }
    }

    #[test]
    fn close_edits_merge_and_redo_clears_on_a_new_edit() {
        let mut h = History::default();
        let mut s = state(3.);
        // A drag: changes every 16 ms from 1 to 3 is one step.
        h.record(&state(1.), 0.);
        h.record(&state(2.), 0.5);
        h.record(&state(2.5), 1.05);
        assert!(h.step(&mut s, false));
        assert_eq!(s.scale, 1.);
        assert!(h.undo.is_empty());
        assert!(h.step(&mut s, true));
        assert_eq!(s.scale, 3.);
        // An edit right after Undo opens a step even within 0.6 s, and drops the redo.
        assert!(h.step(&mut s, false));
        assert!(!h.redo.is_empty());
        h.record(&state(1.), 1.3);
        assert!(h.redo.is_empty());
        assert_eq!(h.undo.len(), 1);
        // Further apart than 0.6 s: two steps.
        h.record(&state(4.), 2.);
        h.record(&state(5.), 2.61);
        assert_eq!(h.undo.len(), 3);
    }

    #[test]
    fn depth_keeps_the_newest_two_hundred() {
        let mut h = History::default();
        for i in 0..250 {
            h.record(&state(i as f64), i as f64);
        }
        assert_eq!(h.undo.len(), DEPTH);
        assert_eq!(h.undo[0].scale, 50.);
        let mut s = state(0.);
        for _ in 0..DEPTH {
            assert!(h.step(&mut s, false));
        }
        assert_eq!(s.scale, 50.);
        assert!(!h.step(&mut s, false));
    }

    #[test]
    fn listen_is_not_kept() {
        let mut held = state(1.);
        held.bands.push(crate::dsp::eq::Band {
            solo: true,
            ..Default::default()
        });
        let mut h = History::default();
        h.record(&held, 0.);
        let mut s = state(2.);
        h.step(&mut s, false);
        assert!(!s.bands[0].solo);
    }
}
