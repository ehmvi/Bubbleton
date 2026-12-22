//! Registry listeners run on the PipeWire loop. Only the worker ever takes its lock.
use crate::audio::pw::{self, Lib, SpaDict, SpaHook};
use parking_lot::Mutex;
use std::cell::UnsafeCell;
use std::collections::{BTreeMap, HashMap};
use std::ffi::{c_char, c_int, c_void};
use std::ptr;
pub type Props = BTreeMap<String, String>;

/// What the server holds, as last reported. Cloned for the UI.
#[derive(Clone, Default, Debug)]
pub struct Snap {
    pub nodes: BTreeMap<u32, Props>,
    pub clients: BTreeMap<u32, Props>,
    /// Ports (global properties: node.id, port.name, port.direction, object.serial, ...).
    pub ports: BTreeMap<u32, Props>,
    /// link id -> (output node, input node)
    pub links: BTreeMap<u32, (u32, u32)>,
    /// "default" metadata: (subject, key) -> value
    pub meta: BTreeMap<(u32, String), String>,
    /// The "default" metadata exists (a session manager runs and accepts target.object).
    pub has_metadata: bool,
    pub connected: bool,
    pub changes: u64,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Node,
    Client,
    Metadata,
}

/// A bound proxy and its listener. Boxed: the hook's address must not move.
struct Bound {
    shared: *const Shared,
    id: u32,
    kind: Kind,
    proxy: *mut c_void,
    hook: SpaHook,
}

/// State reached from the loop thread through the callbacks' `data` pointer.
struct Shared {
    lib: &'static Lib,
    registry: UnsafeCell<*mut c_void>,
    /// Loop-thread state: touched only with the loop lock held.
    bound: UnsafeCell<HashMap<u32, Box<Bound>>>,
    metadata: UnsafeCell<*mut c_void>,
    snap: Mutex<Snap>,
}

/// One connection, owned and dropped on the worker. All callbacks finish before
/// the boxed listener data and hooks are freed.
pub struct Connection {
    lib: &'static Lib,
    tl: *mut c_void,
    ctx: *mut c_void,
    core: *mut c_void,
    shared: Box<Shared>,
    reg_hook: Box<SpaHook>,
    core_hook: Box<SpaHook>,
}

static REGISTRY_EVENTS: pw::RegistryEvents = pw::RegistryEvents {
    version: 0,
    global: Some(on_global),
    global_remove: Some(on_global_remove),
};
static NODE_EVENTS: pw::NodeEvents = pw::NodeEvents {
    version: 0,
    info: Some(on_node_info),
    param: None,
};
static CLIENT_EVENTS: pw::ClientEvents = pw::ClientEvents {
    version: 0,
    info: Some(on_client_info),
    permissions: None,
};
static METADATA_EVENTS: pw::MetadataEvents = pw::MetadataEvents {
    version: 0,
    property: Some(on_property),
};
static CORE_EVENTS: pw::CoreEvents = pw::CoreEvents {
    version: 0,
    info: None,
    done: None,
    ping: None,
    error: Some(on_core_error),
    remove_id: None,
    bound_id: None,
    add_mem: None,
    remove_mem: None,
    bound_props: None,
};

unsafe extern "C" fn on_core_error(data: *mut c_void, id: u32, _seq: c_int, _res: c_int, _msg: *const c_char) {
    let sh = unsafe { &*(data as *const Shared) };
    if id == 0 {
        let mut s = sh.snap.lock();
        s.connected = false;
        s.changes += 1;
    }
}

unsafe extern "C" fn on_global(
    data: *mut c_void,
    id: u32,
    _perm: u32,
    ty: *const c_char,
    version: u32,
    props: *const SpaDict,
) {
    unsafe {
        let sh = &*(data as *const Shared);
        let lib = sh.lib;
        let type_name = pw::cstr(ty);
        let items: Props = pw::dict_items(props).into_iter().collect();
        let kind = match type_name.as_str() {
            pw::TYPE_NODE => Kind::Node,
            pw::TYPE_CLIENT => Kind::Client,
            pw::TYPE_METADATA if items.get("metadata.name").map(String::as_str) == Some("default") => Kind::Metadata,
            pw::TYPE_PORT => {
                let mut s = sh.snap.lock();
                s.ports.insert(id, items);
                s.changes += 1;
                return;
            }
            pw::TYPE_LINK => {
                let n = |k: &str| items.get(k).and_then(|v| v.parse().ok());
                if let (Some(o), Some(i)) = (n("link.output.node"), n("link.input.node")) {
                    let mut s = sh.snap.lock();
                    s.links.insert(id, (o, i));
                    s.changes += 1;
                }
                return;
            }
            _ => return,
        };
        {
            let mut s = sh.snap.lock();
            match kind {
                Kind::Node => drop(s.nodes.insert(id, items)),
                Kind::Client => drop(s.clients.insert(id, items)),
                Kind::Metadata => {}
            }
            s.changes += 1;
        }
        if kind == Kind::Metadata && !(*sh.metadata.get()).is_null() {
            return; // a second "default" metadata: keep the first
        }
        let (ver, events): (u32, *const c_void) = match kind {
            Kind::Node => (pw::VERSION_NODE, &NODE_EVENTS as *const _ as _),
            Kind::Client => (pw::VERSION_CLIENT, &CLIENT_EVENTS as *const _ as _),
            Kind::Metadata => (pw::VERSION_METADATA, &METADATA_EVENTS as *const _ as _),
        };
        let reg = *sh.registry.get();
        let Some((m, d)) = pw::methods::<pw::RegistryMethods>(reg) else {
            return;
        };
        let Some(bind) = m.bind else { return };
        let proxy = bind(d, id, ty, ver.min(version), 0);
        if kind == Kind::Metadata && !proxy.is_null() {
            if pw::methods::<pw::MetadataMethods>(proxy).is_none_or(|(m, _)| m.set_property.is_none()) {
                (lib.pw_proxy_destroy)(proxy);
                return;
            }
            let mut s = sh.snap.lock();
            s.has_metadata = true;
            s.changes += 1;
        }
        if proxy.is_null() {
            return;
        }
        let mut b = Box::new(Bound {
            shared: sh,
            id,
            kind,
            proxy,
            hook: SpaHook::zeroed(),
        });
        let bp: *mut Bound = &mut *b;
        (lib.pw_proxy_add_object_listener)(proxy, &mut (*bp).hook, events, bp as *mut c_void);
        if kind == Kind::Metadata {
            *sh.metadata.get() = proxy;
        }
        (*sh.bound.get()).insert(id, b);
    }
}

unsafe extern "C" fn on_global_remove(data: *mut c_void, id: u32) {
    unsafe {
        let sh = &*(data as *const Shared);
        {
            let mut s = sh.snap.lock();
            s.nodes.remove(&id);
            s.clients.remove(&id);
            s.links.remove(&id);
            s.ports.remove(&id);
            s.meta.retain(|(subj, _), _| *subj != id);
            s.changes += 1;
        }
        if let Some(mut b) = (*sh.bound.get()).remove(&id) {
            b.hook.remove();
            if b.kind == Kind::Metadata && *sh.metadata.get() == b.proxy {
                *sh.metadata.get() = ptr::null_mut();
                let mut s = sh.snap.lock();
                s.has_metadata = false;
                s.meta.clear();
            }
            (sh.lib.pw_proxy_destroy)(b.proxy);
        }
    }
}

unsafe extern "C" fn on_node_info(data: *mut c_void, info: *const pw::NodeInfo) {
    unsafe {
        let b = &*(data as *const Bound);
        let sh = &*b.shared;
        let items = pw::dict_items((*info).props);
        let mut s = sh.snap.lock();
        if let Some(p) = s.nodes.get_mut(&b.id) {
            p.extend(items);
        }
        s.changes += 1;
    }
}

unsafe extern "C" fn on_client_info(data: *mut c_void, info: *const pw::ClientInfo) {
    unsafe {
        let b = &*(data as *const Bound);
        let sh = &*b.shared;
        let items = pw::dict_items((*info).props);
        let mut s = sh.snap.lock();
        if let Some(p) = s.clients.get_mut(&b.id) {
            p.extend(items);
        }
        s.changes += 1;
    }
}

unsafe extern "C" fn on_property(
    data: *mut c_void,
    subject: u32,
    key: *const c_char,
    _ty: *const c_char,
    value: *const c_char,
) -> c_int {
    unsafe {
        let b = &*(data as *const Bound);
        let sh = &*b.shared;
        let mut s = sh.snap.lock();
        if key.is_null() {
            s.meta.retain(|(subj, _), _| *subj != subject);
        } else if value.is_null() {
            s.meta.remove(&(subject, pw::cstr(key)));
        } else {
            s.meta.insert((subject, pw::cstr(key)), pw::cstr(value));
        }
        s.changes += 1;
    }
    0
}

impl Connection {
    /// Returns None for an absent server, incompatible library or missing methods.
    pub fn start() -> Option<Self> {
        let lib = pw::library()?;
        // No callback can run until start succeeds. Connection::drop handles
        // partial construction, including rejected method tables.
        unsafe {
            let tl = (lib.pw_thread_loop_new)(c"bubbleton-pw".as_ptr(), ptr::null());
            if tl.is_null() {
                return None;
            }
            let mut conn = Self {
                lib,
                tl,
                ctx: ptr::null_mut(),
                core: ptr::null_mut(),
                shared: Box::new(Shared {
                    lib,
                    registry: UnsafeCell::new(ptr::null_mut()),
                    bound: UnsafeCell::new(HashMap::new()),
                    metadata: UnsafeCell::new(ptr::null_mut()),
                    snap: Mutex::new(Snap {
                        connected: true,
                        ..Snap::default()
                    }),
                }),
                reg_hook: Box::new(SpaHook::zeroed()),
                core_hook: Box::new(SpaHook::zeroed()),
            };
            conn.ctx = (lib.pw_context_new)((lib.pw_thread_loop_get_loop)(tl), ptr::null_mut(), 0);
            if conn.ctx.is_null() {
                return None;
            }
            conn.core = (lib.pw_context_connect)(conn.ctx, pw::props(lib, &[("application.name", "Bubbleton")])?, 0);
            let sp = ptr::from_ref(&*conn.shared).cast_mut().cast();
            let (cm, cd) = pw::methods::<pw::CoreMethods>(conn.core)?;
            if (cm.add_listener?)(cd, &mut *conn.core_hook, &CORE_EVENTS, sp) < 0 {
                return None;
            }
            let reg = (cm.get_registry?)(cd, pw::VERSION_REGISTRY, 0);
            *conn.shared.registry.get() = reg;
            let (rm, rd) = pw::methods::<pw::RegistryMethods>(reg)?;
            rm.bind?;
            if (rm.add_listener?)(rd, &mut *conn.reg_hook, &REGISTRY_EVENTS, sp) < 0
                || (lib.pw_thread_loop_start)(tl) < 0
            {
                return None;
            }
            Some(conn)
        }
    }

    /// Copy the registry only after a change, on the worker thread.
    pub fn snapshot(&self, last: Option<u64>) -> Option<Snap> {
        let s = self.shared.snap.lock();
        (last != Some(s.changes)).then(|| s.clone())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        unsafe {
            let lib = self.lib;
            (lib.pw_thread_loop_stop)(self.tl);
            for (_, mut b) in self.shared.bound.get_mut().drain() {
                b.hook.remove();
                (lib.pw_proxy_destroy)(b.proxy);
            }
            self.reg_hook.remove();
            self.core_hook.remove();
            let reg = *self.shared.registry.get_mut();
            if !reg.is_null() {
                (lib.pw_proxy_destroy)(reg);
            }
            if !self.core.is_null() {
                (lib.pw_core_disconnect)(self.core);
            }
            if !self.ctx.is_null() {
                (lib.pw_context_destroy)(self.ctx);
            }
            (lib.pw_thread_loop_destroy)(self.tl);
        }
    }
}
