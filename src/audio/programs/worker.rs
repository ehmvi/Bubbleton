//! Own the connection off the UI thread. The UI only sends edits and takes
//! the latest view, even when the audio server is slow or restarting.
use super::{
    Device, Dir, Row, View, graph, node_name,
    server::{Connection, Snap},
};
use crossbeam_channel::{Receiver, Sender, unbounded};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

enum Command {
    Client(String, Latest),
    Devices(Vec<Device>),
    Toggle(Request),
}

struct Request {
    key: String,
    dir: Dir,
    win: u64,
    back: bool,
    name: String,
    strip: String,
    clicked: Instant,
    sent: Option<Instant>,
}

impl Request {
    fn status(&self, ok: bool, devices: &[Device]) -> String {
        let (p, s) = (&self.name, &self.strip);
        if !ok {
            let s = devices
                .iter()
                .find(|d| d.win == self.win && d.dir == self.dir)
                .map_or(s, |d| &d.name);
            format!("Couldn't move {p}. Pick \"{s}\" in the program itself.")
        } else if self.back {
            format!("{p} uses the default device again.")
        } else if self.dir == Dir::Play {
            format!("{p} plays into \"{s}\".")
        } else {
            format!("{p} records \"{s}\".")
        }
    }

    fn poll(&mut self, conn: &Connection, snap: &Snap, devices: &[Device]) -> Option<String> {
        if self.clicked.elapsed() > Duration::from_secs(9) {
            return Some(self.status(false, devices));
        }
        let node = node_name(self.win, self.dir);
        let (id, serial) = graph::find_node(snap, &node)?;
        let p = graph::programs(snap, self.dir, std::process::id())
            .into_iter()
            .find(|p| p.key == self.key)?;
        if self.sent.is_some() && graph::is_on(&p, (id, &serial)) != self.back {
            return Some(self.status(true, devices));
        }
        if self.sent.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) {
            for stream in p.streams {
                conn.target(stream.id, (!self.back).then_some((node.as_str(), serial.as_str())));
            }
            self.sent = Some(Instant::now());
        }
        None
    }
}

type Latest = Arc<Mutex<Option<View>>>;

pub(super) struct Worker {
    tx: Sender<Command>,
    view: Latest,
    status: Receiver<String>,
    devices: Vec<Device>,
}

impl Worker {
    pub fn spawn(client: &str) -> Option<Self> {
        let (tx, rx) = unbounded();
        let (report, status) = unbounded();
        let view = Latest::default();
        let latest = view.clone();
        let jack = client.to_owned();
        std::thread::Builder::new()
            .name("bubbleton-programs".into())
            .spawn(move || run(jack, rx, latest, report))
            .ok()?;
        Some(Self {
            tx,
            view,
            status,
            devices: vec![],
        })
    }
    pub fn restart(&mut self, client: &str) {
        // A snapshot in flight for the previous JACK client cannot supply
        // serials for this one, even when both clients have the same name.
        self.view = Latest::default();
        let _ = self.tx.send(Command::Client(client.into(), self.view.clone()));
    }
    pub fn update(&mut self, devices: Vec<Device>, view: &mut View, status: &mut String) -> bool {
        if self.devices != devices {
            self.devices = devices;
            let _ = self.tx.send(Command::Devices(self.devices.clone()));
        }
        if let Some(msg) = self.status.try_iter().last() {
            *status = msg;
        }
        if let Some(v) = self.view.try_lock().and_then(|mut slot| slot.take()) {
            let changed = v.ports != view.ports;
            *view = v;
            return changed;
        }
        false
    }
    pub fn toggle(&self, row: &Row, win: u64, strip: &str) {
        let _ = self.tx.send(Command::Toggle(Request {
            key: row.key.clone(),
            dir: row.dir,
            back: row.on.contains(&win),
            win,
            name: row.name.clone(),
            strip: strip.into(),
            clicked: Instant::now(),
            sent: None,
        }));
    }
}

fn run(mut jack: String, rx: Receiver<Command>, mut latest: Latest, report: Sender<String>) {
    let mut devices = vec![];
    let mut pending = HashMap::new();
    let mut next = Instant::now();
    let mut connection = None;
    let mut snap = Snap::default();
    let mut applied = HashSet::new();
    loop {
        let mut changed = false;
        match rx.recv_timeout(Duration::from_millis(25)) {
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            Ok(cmd) => {
                for c in std::iter::once(cmd).chain(rx.try_iter()) {
                    match c {
                        Command::Client(name, slot) => {
                            jack = name;
                            latest = slot;
                            changed = true;
                        }
                        Command::Devices(d) => {
                            devices = d;
                            changed = true;
                        }
                        Command::Toggle(r) => {
                            pending.insert((r.key.clone(), r.dir), r);
                        }
                    }
                }
            }
            _ => {}
        }
        if connection.is_none() && Instant::now() >= next {
            connection = Connection::start();
            next = Instant::now() + Duration::from_secs(2);
            snap = Snap::default();
        }
        let Some(conn) = &mut connection else { continue };
        if let Some(new) = conn.snapshot(snap.connected.then_some(snap.changes)) {
            snap = new;
            changed = true;
        }
        if !snap.connected {
            *latest.lock() = Some(View::default());
            connection = None;
            applied.clear();
            pending.clear();
            continue;
        }
        if !graph::available(&snap, &jack, std::process::id()) {
            if changed {
                if !snap.has_metadata {
                    conn.set_devices(&[]);
                    applied.clear();
                }
                *latest.lock() = Some(View::default());
            }
            pending.clear();
            continue;
        }
        if changed {
            let blocked: Vec<_> = [Dir::Play, Dir::Rec]
                .into_iter()
                .filter(|d| !graph::has_default(&snap, *d))
                .collect();
            let active: Vec<_> = devices.iter().filter(|d| !blocked.contains(&d.dir)).cloned().collect();
            conn.set_devices(&active);
            let mut live = HashSet::new();
            for d in &active {
                let name = node_name(d.win, d.dir);
                if let Some((_, serial)) = graph::find_node(&snap, &name) {
                    if !applied.contains(&serial) {
                        for subject in graph::stale_targets(&snap, &name) {
                            conn.target(subject, Some((&name, &serial)));
                        }
                    }
                    live.insert(serial);
                }
            }
            applied = live;
            *latest.lock() = Some(view(&snap, &active, blocked));
        }
        pending.retain(|_, r| {
            if let Some(msg) = r.poll(conn, &snap, &devices) {
                let _ = report.send(msg);
                return false;
            }
            true
        });
    }
}

fn view(snap: &Snap, devices: &[Device], blocked: Vec<Dir>) -> View {
    let mut v = View {
        available: true,
        blocked,
        ..View::default()
    };
    for dir in [Dir::Play, Dir::Rec] {
        if !v.supports(dir) {
            continue;
        }
        let mut nodes = vec![];
        for d in devices.iter().filter(|d| d.dir == dir) {
            if let Some((id, serial)) = graph::find_node(snap, &node_name(d.win, dir)) {
                nodes.push((d.win, id, serial));
                let ports = graph::device_port_serials(snap, d.win, dir);
                if ports.len() == 2 {
                    v.ports.insert((d.win, dir), ports);
                }
            }
        }
        for p in graph::programs(snap, dir, std::process::id()) {
            let on = nodes
                .iter()
                .filter(|(_, id, s)| graph::is_on(&p, (*id, s)))
                .map(|(win, _, _)| *win)
                .collect();
            v.rows.push(Row {
                key: p.key,
                name: p.name,
                dir,
                on,
            });
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn move_messages() {
        let mut r = Request {
            key: String::new(),
            dir: Dir::Play,
            win: 1,
            back: false,
            name: "Player".into(),
            strip: "Music".into(),
            clicked: Instant::now(),
            sent: None,
        };
        assert_eq!(r.status(true, &[]), r#"Player plays into "Music"."#);
        r.dir = Dir::Rec;
        assert_eq!(r.status(true, &[]), r#"Player records "Music"."#);
        r.back = true;
        assert_eq!(r.status(true, &[]), "Player uses the default device again.");
        assert_eq!(
            r.status(
                false,
                &[Device {
                    win: 1,
                    dir: Dir::Rec,
                    name: "Music 2".into()
                }]
            ),
            r#"Couldn't move Player. Pick "Music 2" in the program itself."#
        );
    }
}
