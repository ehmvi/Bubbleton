//! Interpret the registry without making any server calls.
use super::{
    Dir, node_name,
    server::{Props, Snap},
};

/// Only PipeWire JACK on this very server uses these port serials as JACK ids.
pub fn available(snap: &Snap, client: &str, pid: u32) -> bool {
    snap.connected
        && snap.has_metadata
        && snap.nodes.iter().any(|(id, n)| {
            n.get("client.api").is_some_and(|v| v == "jack")
                // A name collision (including a quickly replaced client) makes
                // pipewire-jack append the node id to its local client name.
                && n.get("node.name").is_some_and(|v| v == client || format!("{v}-{id}")==client)
                && n.get("client.id")
                    .and_then(|v| v.parse().ok())
                    .and_then(|id| snap.clients.get(&id))
                    .and_then(|c| c.get("application.process.id"))
                    .and_then(|v| v.parse().ok())
                    == Some(pid)
        })
}

/// Pulse will report the last remaining device as its fallback even when
/// WirePlumber has explicitly left the default unset. Require another live
/// default before publishing a strip in that direction.
pub fn has_default(snap: &Snap, dir: Dir) -> bool {
    let key = match dir {
        Dir::Play => "default.audio.sink",
        Dir::Rec => "default.audio.source",
    };
    let Some(value) = snap.meta.get(&(0, key.into())) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(value) else {
        return false;
    };
    let Some(name) = value["name"].as_str() else {
        return false;
    };
    name != "auto_null"
        && !name.starts_with("bubbleton.")
        && snap
            .nodes
            .values()
            .any(|n| n.get("node.name").is_some_and(|v| v == name))
}

/// One live stream of a program.
pub struct Stream {
    pub id: u32,
    /// target.object in the default metadata, if any.
    pub target: Option<String>,
    /// Nodes this stream is linked to now.
    pub linked: Vec<u32>,
}

/// All streams moved together by one menu row.
pub struct Program {
    /// Grouping key: application.id, else application.name, else the binary, else node.name.
    pub key: String,
    pub name: String,
    pub streams: Vec<Stream>,
}

fn prop<'a>(snap: &'a Snap, node: &'a Props, k: &str) -> Option<&'a str> {
    let v = node.get(k).map(String::as_str).filter(|v| !v.is_empty());
    v.or_else(|| {
        let c: u32 = node.get("client.id")?.parse().ok()?;
        snap.clients
            .get(&c)?
            .get(k)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    })
}

/// Programs with a stream in that direction now, grouped by application, sorted by name
/// (lowercase). Skips our own process, peak meters and streams that refuse to be moved.
pub fn programs(snap: &Snap, dir: Dir, own_pid: u32) -> Vec<Program> {
    let mut out: Vec<Program> = Vec::new();
    for (&id, n) in &snap.nodes {
        if n.get("media.class").map(String::as_str) != Some(dir.stream_class()) {
            continue;
        }
        let yes = |k: &str| n.get(k).is_some_and(|v| v == "true" || v == "1");
        // Peak meters (stream.monitor), streams that refuse moving, notification sounds.
        let role = n.get("media.role").map(String::as_str);
        if yes("stream.monitor") || yes("node.dont-move") || role == Some("Notification") {
            continue;
        }
        let pid: Option<u32> = prop(snap, n, "application.process.id").and_then(|p| p.parse().ok());
        if pid == Some(own_pid) {
            continue;
        }
        let name = prop(snap, n, "application.name");
        let bin = prop(snap, n, "application.process.binary");
        // The key WirePlumber stores a stream target under (state-stream.lua formKey):
        // application.id, else application.name; then the binary, then node.name.
        let key = prop(snap, n, "application.id")
            .or(name)
            .or(bin)
            .or_else(|| prop(snap, n, "node.name"))
            .unwrap_or("?")
            .to_string();
        let disp = name.or(bin).unwrap_or(&key).to_string();
        let linked = snap
            .links
            .values()
            .filter_map(|&(o, i)| match dir {
                Dir::Play if o == id => Some(i),
                Dir::Rec if i == id => Some(o),
                _ => None,
            })
            .collect();
        let s = Stream {
            id,
            target: snap.meta.get(&(id, "target.object".into())).cloned(),
            linked,
        };
        match out.iter_mut().find(|p| p.key == key) {
            Some(p) => p.streams.push(s),
            None => out.push(Program {
                key,
                name: disp,
                streams: vec![s],
            }),
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// (node id, object.serial) of a node by node.name.
pub fn find_node(snap: &Snap, name: &str) -> Option<(u32, String)> {
    snap.nodes
        .iter()
        .find(|(_, p)| p.get("node.name").map(String::as_str) == Some(name))
        .and_then(|(&id, p)| Some((id, p.get("object.serial")?.clone())))
}

/// True when a stream of the program is on the device: linked to it, or targeted at it.
pub fn is_on(p: &Program, dev: (u32, &str)) -> bool {
    p.streams
        .iter()
        .any(|s| s.linked.contains(&dev.0) || s.target.as_deref() == Some(dev.1))
}

/// object.serial of the device ports Bubbleton's JACK client must connect to, in channel
/// order: the monitor outputs of the sink (Audio From), the inputs of the source (Audio To).
/// The JACK side resolves them with `jack_port_by_id(serial)`, which names a port the way
/// that JACK client knows it (a running client keeps the name from before a rename).
pub fn device_port_serials(snap: &Snap, win: u64, dir: Dir) -> Vec<u32> {
    let Some((node, _)) = find_node(snap, &node_name(win, dir)) else {
        return Vec::new();
    };
    let want = if dir == Dir::Play { "out" } else { "in" };
    let mut v: Vec<(u32, u32)> = snap
        .ports
        .values()
        .filter(|p| p.get("node.id").and_then(|n| n.parse().ok()) == Some(node))
        .filter(|p| p.get("port.direction").map(String::as_str) == Some(want))
        .filter_map(|p| Some((p.get("port.id")?.parse().ok()?, p.get("object.serial")?.parse().ok()?)))
        .collect();
    v.sort();
    v.into_iter().map(|(_, s)| s).collect()
}

/// Never override a user move made while this device was absent.
pub fn stale_targets<'a>(snap: &'a Snap, name: &'a str) -> impl Iterator<Item = u32> + 'a {
    snap.meta.iter().filter_map(move |((id, key), v)| {
        if key != "bubbleton.target" || v != name {
            return None;
        }
        if let Some(target) = snap.meta.get(&(*id, "target.object".into()))
            && snap
                .nodes
                .values()
                .any(|n| n.get("object.serial") == Some(target) || n.get("node.name") == Some(target))
        {
            return None;
        }
        Some(*id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn props(kv: &[(&str, &str)]) -> Props {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }
    #[test]
    fn only_our_jack_on_the_managed_server() {
        let mut s = Snap {
            connected: true,
            has_metadata: true,
            ..Snap::default()
        };
        s.nodes.insert(
            1,
            props(&[("node.name", "Mixer"), ("client.api", "jack"), ("client.id", "2")]),
        );
        assert!(!available(&s, "Mixer", 42));
        s.clients.insert(2, props(&[("application.process.id", "42")]));
        assert!(available(&s, "Mixer", 42));
        assert!(available(&s, "Mixer-1", 42));
        assert!(!available(&s, "Mixer-2", 42));
        assert!(!available(&s, "Mixer", 41));
        assert!(!available(&s, "Other", 42));
        s.has_metadata = false;
        assert!(!available(&s, "Mixer", 42));
        s.has_metadata = true;
        s.connected = false;
        assert!(!available(&s, "Mixer", 42));
    }
    #[test]
    fn groups_names_skips_and_targets() {
        let mut s = Snap::default();
        for (i, p) in [
            props(&[("application.name", "Zoom"), ("application.id", "org.app")]),
            props(&[("application.name", "Helper"), ("application.id", "org.app")]),
            props(&[("application.name", "game"), ("application.process.binary", "foo")]),
            props(&[("client.id", "12")]),
            props(&[("node.name", "Audio")]),
            props(&[("application.name", "Self"), ("client.id", "13")]),
            props(&[("stream.monitor", "true")]),
            props(&[("node.dont-move", "1")]),
            props(&[("media.role", "Notification")]),
            props(&[("application.process.id", "42")]),
        ]
        .into_iter()
        .enumerate()
        {
            let mut n = p;
            n.insert("media.class".into(), Dir::Play.stream_class().into());
            s.nodes.insert(i as u32, n);
        }
        s.clients
            .insert(12, props(&[("application.process.binary", "browser")]));
        s.clients.insert(13, props(&[("application.process.id", "42")]));
        s.links.insert(15, (1, 55));
        s.meta.insert((0, "target.object".into()), "78".into());
        let list = programs(&s, Dir::Play, 42);
        assert!(programs(&s, Dir::Rec, 42).is_empty());
        assert_eq!(
            list.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["Audio", "browser", "game", "Zoom"]
        );
        assert_eq!(list[2].key, "game");
        assert_eq!(list[3].key, "org.app");
        assert_eq!(list[3].streams.len(), 2);
        assert!(is_on(&list[3], (55, "77")));
        assert!(is_on(&list[3], (56, "78")));
        assert!(!is_on(&list[3], (56, "77")));
    }
    #[test]
    fn monitor_serials_in_channel_order() {
        let mut s = Snap::default();
        s.nodes.insert(
            7,
            props(&[("node.name", &node_name(1, Dir::Play)), ("object.serial", "8")]),
        );
        for (id, ch, dir) in [(12, "1", "out"), (13, "0", "out"), (14, "0", "in")] {
            s.ports.insert(
                id,
                props(&[
                    ("node.id", "7"),
                    ("port.id", ch),
                    ("port.direction", dir),
                    ("object.serial", &id.to_string()),
                ]),
            );
        }
        assert_eq!(device_port_serials(&s, 1, Dir::Play), [13, 12]);
    }

    #[test]
    fn reapply_only_dead_targets() {
        let mut snap = Snap::default();
        for id in 1..=4 {
            snap.meta.insert((id, "bubbleton.target".into()), "music".into());
        }
        for (id, target) in [(1, "22"), (2, "23"), (3, "other")] {
            snap.meta.insert((id, "target.object".into()), target.into());
        }
        snap.nodes
            .insert(8, props(&[("node.name", "other"), ("object.serial", "22")]));
        assert_eq!(stale_targets(&snap, "music").collect::<Vec<_>>(), [2, 4]);
    }

    #[test]
    fn require_an_independent_live_default_per_direction() {
        let mut snap = Snap::default();
        let key = (0, "default.audio.sink".to_string());
        snap.meta.insert(key.clone(), r#"{"name":"speakers"}"#.into());
        assert!(!has_default(&snap, Dir::Play));
        snap.nodes.insert(2, props(&[("node.name", "speakers")]));
        assert!(has_default(&snap, Dir::Play));
        assert!(!has_default(&snap, Dir::Rec));
        let name = node_name(1, Dir::Play);
        snap.nodes.insert(3, props(&[("node.name", &name)]));
        snap.meta.insert(key, serde_json::json!({"name":name}).to_string());
        assert!(!has_default(&snap, Dir::Play));
    }
}
