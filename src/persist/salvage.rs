//! Reads what can be read of a file that does not parse as a whole: a damaged one, or one from
//! a newer version. Only called once the strict read failed, so a sound file never comes here.
//! What is lost is the smallest part that makes sense: a map, a field, an entry of a list.
use crate::model::{
    self, AudioCfg, ChainDesc, DB_OFF, Entry, EqAnalyzer, Input, Kind, Out, PluginDesc, Preset, Session, Strip,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

/// Makes the object `v` readable as a `T`: each field that is missing or unusable takes its
/// value in `default`. Nested values lose the whole field, so callers mend those first.
pub(crate) fn mend<T: Serialize + DeserializeOwned>(v: &mut Value, default: &T) {
    if reads::<T>(v) {
        return;
    }
    let fields = v.as_object_mut().map(std::mem::take).unwrap_or_default();
    *v = json!(default);
    for (key, field) in fields {
        let old = v.as_object_mut().and_then(|o| o.insert(key.clone(), field));
        if !reads::<T>(v)
            && let Some(o) = v.as_object_mut()
        {
            match old {
                Some(old) => o.insert(key, old),
                None => o.remove(&key),
            };
        }
    }
}

fn reads<T: DeserializeOwned>(v: &Value) -> bool {
    T::deserialize(v).is_ok()
}

/// Drops the unreadable entries of the list `v[key]`.
fn filter<T: DeserializeOwned>(v: &mut Value, key: &str) {
    if let Some(list) = v.get_mut(key).and_then(Value::as_array_mut) {
        list.retain(reads::<T>);
    }
}

fn each(v: &mut Value, key: &str, f: impl FnMut(&mut Value)) {
    let list = v.get_mut(key).and_then(Value::as_array_mut);
    list.into_iter().flatten().for_each(f);
}

/// `None` when `bytes` is not JSON or not an object.
pub(super) fn session(bytes: &[u8]) -> Option<Session> {
    let mut v = object(bytes)?;
    strips(&mut v);
    filter::<model::Map>(&mut v, "maps");
    filter::<Entry>(&mut v, "plugins");
    for key in ["plugin_dirs", "midi_in", "favs", "hidden_racks"] {
        filter::<String>(&mut v, key);
    }
    mend(&mut v["audio"], &AudioCfg::default());
    mend(&mut v["eq_analyzer"], &EqAnalyzer::default());
    let default = Session {
        // Not the default strips: maps in the file would drive them.
        strips: Vec::new(),
        // As a file without the field reads.
        clap_dirs_added: false,
        ..Session::default()
    };
    mend(&mut v, &default);
    serde_json::from_value(v).ok()
}

/// `None` when `bytes` holds no list of strips.
pub(super) fn preset(bytes: &[u8]) -> Option<Preset> {
    let mut v = object(bytes)?;
    v["strips"].as_array()?;
    strips(&mut v);
    filter::<model::Map>(&mut v, "maps");
    let default = Preset {
        strips: Vec::new(),
        maps: Vec::new(),
    };
    mend(&mut v, &default);
    serde_json::from_value(v).ok()
}

fn object(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice(bytes).ok().filter(Value::is_object)
}

/// Mends the strips in place and keeps their number and order: sends and maps count on both.
/// Nothing unreadable is guessed louder than it was: a level becomes silence, an input none
/// and an output of a track "Sends Only".
fn strips(v: &mut Value) {
    let Some(list) = v.get_mut("strips").and_then(Value::as_array_mut) else {
        return;
    };
    let is = |s: &Value, kind: Kind| s["kind"] == json!(kind);
    let no_master = !list.iter().any(|s| is(s, Kind::Master));
    let last = list.len().saturating_sub(1);
    let taken = list.iter().filter_map(|s| s["id"].as_u64()?.try_into().ok()).collect();
    // An id of its own for a strip whose id is unreadable: `repair` would renumber them all,
    // which costs every map and group.
    let mut ids = model::fresh_ids(&taken, list.len()).into_iter();
    let mut returns = false;
    for (i, s) in list.iter_mut().enumerate() {
        if reads::<Strip>(s) {
            returns |= is(s, Kind::Return);
            continue;
        }
        let kind = Kind::deserialize(&s["kind"]).unwrap_or(match returns {
            _ if i == last && no_master => Kind::Master,
            true => Kind::Return,
            false => Kind::Track,
        });
        returns |= kind == Kind::Return;
        let mut default = Strip::new(kind, "Unreadable", 0, 0);
        default.id = ids.next().unwrap_or_default();
        default.vol = DB_OFF;
        default.input = Input::None;
        if kind == Kind::Track {
            default.out = Out::SendsOnly;
        }
        // Still a MIDI track, on all channels.
        default.midi = s.get("midi").filter(|m| !m.is_null()).map(|_| 0);
        each(s, "sends", |db| {
            if !db.is_number() {
                *db = json!(DB_OFF);
            }
        });
        each(s, "plugins", plugin);
        mend(s, &default);
    }
}

/// Mends a device and, for a rack, its chains. A device that cannot be read at all stays in
/// the list as one that is not found, since maps name devices by position.
fn plugin(p: &mut Value) {
    if reads::<PluginDesc>(p) {
        return;
    }
    let mut default = PluginDesc::builtin("", "Unreadable device");
    if p.get("chains").is_some_and(|c| !c.is_null()) {
        default.chains = Some(Vec::new());
        each(p, "chains", |c| {
            if !reads::<ChainDesc>(c) {
                each(c, "plugins", plugin);
                let default = ChainDesc {
                    vol: DB_OFF,
                    ..ChainDesc::new("Unreadable")
                };
                mend(c, &default);
            }
        });
    }
    mend(p, &default);
}
