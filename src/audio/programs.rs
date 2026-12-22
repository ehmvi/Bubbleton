//! Strip devices and desktop programs. Only Linux talks to PipeWire.
#[cfg(target_os = "linux")]
mod graph;
#[cfg(target_os = "linux")]
mod server;
use crate::model::{Input, Kind, Out, Strip};
#[cfg(target_os = "linux")]
mod worker;
use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};

/// the strip's own device, as stored in sessions
pub const OWN_DEVICE: &str = "Windows";

/// An unsupported session route. Keep its saved value, never resolve it as hardware.
pub(crate) const LEGACY_DEVICE: &str = "ASIO programs";

pub(crate) fn reserved(name: &str) -> bool {
    matches!(name, OWN_DEVICE | LEGACY_DEVICE)
}

/// Direction from the program's point of view.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Dir {
    /// Programs play into the strip (`in_dev`): an Audio/Sink.
    Play,
    /// Programs record the strip (`out_dev`): an Audio/Source/Virtual.
    Rec,
}

impl Dir {
    pub fn stream_class(self) -> &'static str {
        match self {
            Dir::Play => "Stream/Output/Audio",
            Dir::Rec => "Stream/Input/Audio",
        }
    }
}

/// The node.name of a strip device: stable over renames and restarts (identity = `win`).
pub fn node_name(win: u64, dir: Dir) -> String {
    format!(
        "bubbleton.{win:016x}.{}",
        if dir == Dir::Play { "sink" } else { "source" }
    )
}

impl Dir {
    /// Select a strip's stereo device, also used by new tracks and returns.
    pub fn select(self, s: &mut Strip) {
        match self {
            Self::Play => {
                s.input = Input::Stereo(0);
                s.in_dev = OWN_DEVICE.into();
            }
            Self::Rec => {
                s.out = Out::Ext(Input::Stereo(0));
                s.out_dev = OWN_DEVICE.into();
            }
        }
    }

    /// Whether this strip can currently use a device in this direction.
    pub fn active(self, s: &Strip) -> bool {
        match self {
            Self::Play => s.kind == Kind::Track && !s.is_midi() && s.input != Input::None && s.in_dev == OWN_DEVICE,
            Self::Rec => s.kind != Kind::Master && matches!(s.out, Out::Ext(_)) && s.out_dev == OWN_DEVICE,
        }
    }
}

/// Repair only strips that own devices. RandomState supplies process-random keys
/// without opening a file on the UI thread.
pub fn ensure_wins<'a>(strips: impl IntoIterator<Item = &'a mut Strip>) -> bool {
    let mut seen = HashSet::from([0]);
    let mut changed = false;
    for s in strips {
        if s.in_dev != OWN_DEVICE && s.out_dev != OWN_DEVICE {
            continue;
        }
        while !seen.insert(s.win) {
            s.win = RandomState::new().hash_one((s.id, s.win, std::time::SystemTime::now()));
            changed = true;
        }
    }
    changed
}

/// Device identity and current description, sent together to the worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub win: u64,
    pub dir: Dir,
    pub name: String,
}

/// Include the prospective device when drawing its menu, using the same strip
/// order as creation. Both directions share a namespace.
pub fn device_names<'a>(strips: impl IntoIterator<Item = &'a Strip>, preview: Option<(u32, Dir)>) -> Vec<Device> {
    let mut used = HashSet::new();
    let mut devices = vec![];
    for s in strips {
        for dir in [Dir::Play, Dir::Rec] {
            if !dir.active(s) && preview != Some((s.id, dir)) {
                continue;
            }
            let base = match s.name.trim() {
                "" => "Track",
                name => name,
            };
            let mut name = base.to_string();
            let mut k = 2;
            while !used.insert(name.clone()) {
                name = format!("{base} {k}");
                k += 1;
            }
            devices.push(Device { win: s.win, dir, name });
        }
    }
    devices
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_route_stays_unavailable() {
        let mut s = Strip::new(Kind::Track, "Music", 0, 0);
        s.in_dev = LEGACY_DEVICE.into();
        assert_eq!(View::default().collapsed(&s, Dir::Play), "Missing device");
        assert!(reserved(&s.in_dev));
        assert!(device_names([&s], None).is_empty());
        assert_eq!(s.in_dev, LEGACY_DEVICE);
    }

    #[test]
    fn stable_unique_ids_and_names_across_directions() {
        let mut a = Strip::new(Kind::Track, " Drums ", 0, 0);
        a.in_dev = OWN_DEVICE.into();
        a.input = Input::Stereo(0);
        a.win = 0x1234;
        let mut b = a.clone();
        b.in_dev.clear();
        b.out_dev = OWN_DEVICE.into();
        b.out = Out::Ext(Input::Stereo(0));
        let mut c = a.clone();
        c.win = 0;
        c.name = "   ".into();
        let mut d = Strip::new(Kind::Track, "Drums", 0, 0);
        d.id = 42;
        let mut strips = [a, b, c, d];
        assert!(ensure_wins(&mut strips));
        assert!(!ensure_wins(&mut strips));
        let [a, b, c, d] = &strips;
        assert_eq!(a.win, 0x1234);
        assert_ne!(b.win, a.win);
        assert_ne!(b.win, 0);
        assert_ne!(c.win, 0);
        assert_ne!(c.win, b.win);
        assert_eq!(d.win, 0);
        let names = device_names(&strips, Some((42, Dir::Play)));
        assert_eq!(
            names.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            ["Drums", "Drums 2", "Track", "Drums 3"]
        );
        assert_eq!(node_name(a.win, Dir::Play), "bubbleton.0000000000001234.sink");
        assert_eq!(node_name(a.win, Dir::Rec), "bubbleton.0000000000001234.source");
    }
}

/// A program row, including the strips it is currently using.
#[derive(Clone, Debug)]
pub struct Row {
    pub key: String,
    pub name: String,
    pub dir: Dir,
    pub on: Vec<u64>,
}

/// UI snapshot. On other platforms this stays empty.
#[derive(Default)]
pub struct View {
    pub available: bool,
    pub(crate) blocked: Vec<Dir>,
    pub rows: Vec<Row>,
    pub ports: std::collections::HashMap<(u64, Dir), Vec<u32>>,
}

/// The nonblocking end of the routing worker. Dropping the sender stops it.
#[derive(Default)]
pub struct Programs {
    pub view: View,
    #[cfg(target_os = "linux")]
    worker: Option<worker::Worker>,
}

impl Programs {
    #[cfg(target_os = "linux")]
    pub fn restart(&mut self, client: &str) {
        self.view.ports.clear();
        if let Some(worker) = &mut self.worker {
            worker.restart(client);
        }
    }

    /// Returns true when the JACK backend needs to reconcile its port groups.
    #[cfg(target_os = "linux")]
    pub fn update(&mut self, client: &str, devices: Vec<Device>, status: &mut String) -> bool {
        if self.worker.is_none() {
            self.view = View::default();
            self.worker = worker::Worker::spawn(client);
        }
        self.worker
            .as_mut()
            .is_some_and(|w| w.update(devices, &mut self.view, status))
    }

    /// Move all streams in the row, or put them back if already selected.
    pub fn toggle(&self, row: &Row, win: u64, strip: &str) {
        #[cfg(target_os = "linux")]
        if let Some(worker) = &self.worker {
            worker.toggle(row, win, strip);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (row, win, strip);
    }
}

impl View {
    /// A direction with no independent default is paused until it returns.
    pub fn supports(&self, dir: Dir) -> bool {
        self.available && !self.blocked.contains(&dir)
    }

    /// Label of a non-empty device field in a routing combo.
    pub fn collapsed(&self, s: &Strip, dir: Dir) -> String {
        let dev = match dir {
            Dir::Play => &s.in_dev,
            Dir::Rec => &s.out_dev,
        };
        if dev == LEGACY_DEVICE {
            return "Missing device".into();
        }
        if dev != OWN_DEVICE {
            return dev.clone();
        }
        let names = self
            .rows
            .iter()
            .filter(|r| r.dir == dir && r.on.contains(&s.win))
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if names.is_empty() { "Programs".into() } else { names }
    }
}
