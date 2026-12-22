//! Run-time binding of the few libpipewire-0.3 calls the programs feature needs.
//!
//! Only exported functions are loaded (`dlopen("libpipewire-0.3.so.0")`); the protocol methods
//! that the C headers implement as `static inline` (core.get_registry, registry.bind,
//! metadata.set_property) are called through the method tables the object carries, exactly
//! as the header macros do: an object pointer is a `struct spa_interface *` whose `cb.funcs`
//! points at a versioned table of function pointers. The table layouts below are part of the
//! PipeWire ABI (stable since 0.3; checked against the 1.6.12 headers).

use libloading::Library;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

// --- SPA basics ------------------------------------------------------------------------------

#[repr(C)]
pub struct SpaList {
    pub next: *mut SpaList,
    pub prev: *mut SpaList,
}

#[repr(C)]
pub struct SpaCallbacks {
    pub funcs: *const c_void,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct SpaHook {
    pub link: SpaList,
    pub cb: SpaCallbacks,
    pub removed: Option<unsafe extern "C" fn(*mut SpaHook)>,
    pub priv_: *mut c_void,
}

impl SpaHook {
    pub fn zeroed() -> SpaHook {
        SpaHook {
            link: SpaList {
                next: ptr::null_mut(),
                prev: ptr::null_mut(),
            },
            cb: SpaCallbacks {
                funcs: ptr::null(),
                data: ptr::null_mut(),
            },
            removed: None,
            priv_: ptr::null_mut(),
        }
    }
    /// `spa_hook_remove` (static inline in hook.h). Call with the loop locked.
    pub unsafe fn remove(&mut self) {
        unsafe {
            if !self.link.next.is_null() {
                (*self.link.prev).next = self.link.next;
                (*self.link.next).prev = self.link.prev;
                self.link.next = ptr::null_mut();
                self.link.prev = ptr::null_mut();
            }
            if let Some(f) = self.removed {
                f(self);
            }
        }
    }
}

#[repr(C)]
pub struct SpaInterface {
    pub type_: *const c_char,
    pub version: u32,
    pub cb: SpaCallbacks,
}

#[repr(C)]
pub struct SpaDictItem {
    pub key: *const c_char,
    pub value: *const c_char,
}

#[repr(C)]
pub struct SpaDict {
    pub flags: u32,
    pub n_items: u32,
    pub items: *const SpaDictItem,
}

/// Copies a dict into owned pairs (NULL values are skipped).
pub unsafe fn dict_items(d: *const SpaDict) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if d.is_null() {
        return out;
    }
    unsafe {
        let d = &*d;
        for i in 0..d.n_items as usize {
            let it = &*d.items.add(i);
            if it.key.is_null() || it.value.is_null() {
                continue;
            }
            out.push((cstr(it.key), cstr(it.value)));
        }
    }
    out
}

pub unsafe fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

#[repr(C)]
pub struct PwProperties {
    pub dict: SpaDict,
    pub flags: u32,
}

// --- Method tables (pw_*_methods) ------------------------------------------------------------

#[repr(C)]
pub struct CoreMethods {
    pub version: u32,
    pub add_listener: Option<unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const CoreEvents, *mut c_void) -> c_int>,
    pub hello: Option<unsafe extern "C" fn(*mut c_void, u32) -> c_int>,
    pub sync: Option<unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int>,
    pub pong: Option<unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int>,
    pub error: Option<unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, *const c_char) -> c_int>,
    pub get_registry: Option<unsafe extern "C" fn(*mut c_void, u32, usize) -> *mut c_void>,
    pub create_object: Option<
        unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, u32, *const SpaDict, usize) -> *mut c_void,
    >,
    pub destroy: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
}

#[repr(C)]
pub struct RegistryMethods {
    pub version: u32,
    pub add_listener:
        Option<unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const RegistryEvents, *mut c_void) -> c_int>,
    pub bind: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_char, u32, usize) -> *mut c_void>,
    pub destroy: Option<unsafe extern "C" fn(*mut c_void, u32) -> c_int>,
}

#[repr(C)]
pub struct MetadataMethods {
    pub version: u32,
    pub add_listener:
        Option<unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const MetadataEvents, *mut c_void) -> c_int>,
    pub set_property:
        Option<unsafe extern "C" fn(*mut c_void, u32, *const c_char, *const c_char, *const c_char) -> c_int>,
    pub clear: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
}

/// The method table of an interface object (`spa_interface_call`).
/// All supported tables start with version 0. Read only the header until
/// that is known. The caller must match T to the interface and hold the loop lock.
pub unsafe fn methods<'a, T>(obj: *mut c_void) -> Option<(&'a T, *mut c_void)> {
    unsafe {
        let i = obj.cast::<SpaInterface>().as_ref()?;
        if *i.cb.funcs.cast::<u32>().as_ref()? != 0 {
            return None;
        }
        Some((&*i.cb.funcs.cast::<T>(), i.cb.data))
    }
}

// --- Event tables (pw_*_events) --------------------------------------------------------------

#[repr(C)]
pub struct CoreEvents {
    pub version: u32,
    pub info: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
    pub done: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)>,
    pub ping: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)>,
    pub error: Option<unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, *const c_char)>,
    pub remove_id: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    pub bound_id: Option<unsafe extern "C" fn(*mut c_void, u32, u32)>,
    pub add_mem: Option<unsafe extern "C" fn(*mut c_void, u32, u32, c_int, u32)>,
    pub remove_mem: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    pub bound_props: Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const SpaDict)>,
}

#[repr(C)]
pub struct RegistryEvents {
    pub version: u32,
    pub global: Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const c_char, u32, *const SpaDict)>,
    pub global_remove: Option<unsafe extern "C" fn(*mut c_void, u32)>,
}

#[repr(C)]
pub struct NodeInfo {
    pub id: u32,
    pub max_input_ports: u32,
    pub max_output_ports: u32,
    pub change_mask: u64,
    pub n_input_ports: u32,
    pub n_output_ports: u32,
    pub state: c_int,
    pub error: *const c_char,
    pub props: *const SpaDict,
    pub params: *const c_void,
    pub n_params: u32,
}

#[repr(C)]
pub struct NodeEvents {
    pub version: u32,
    pub info: Option<unsafe extern "C" fn(*mut c_void, *const NodeInfo)>,
    pub param: Option<unsafe extern "C" fn(*mut c_void, c_int, u32, u32, u32, *const c_void)>,
}

#[repr(C)]
pub struct ClientInfo {
    pub id: u32,
    pub change_mask: u64,
    pub props: *const SpaDict,
}

#[repr(C)]
pub struct ClientEvents {
    pub version: u32,
    pub info: Option<unsafe extern "C" fn(*mut c_void, *const ClientInfo)>,
    pub permissions: Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void)>,
}

#[repr(C)]
pub struct MetadataEvents {
    pub version: u32,
    pub property: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_char, *const c_char, *const c_char) -> c_int>,
}

pub const TYPE_NODE: &str = "PipeWire:Interface:Node";
pub const TYPE_CLIENT: &str = "PipeWire:Interface:Client";
pub const TYPE_PORT: &str = "PipeWire:Interface:Port";
pub const TYPE_LINK: &str = "PipeWire:Interface:Link";
pub const TYPE_METADATA: &str = "PipeWire:Interface:Metadata";
pub const VERSION_REGISTRY: u32 = 3;
pub const VERSION_NODE: u32 = 3;
pub const VERSION_CLIENT: u32 = 3;
pub const VERSION_METADATA: u32 = 3;

// --- Exported functions ------------------------------------------------------------------------

macro_rules! syms {
    ($($name:ident : $ty:ty;)*) => {
        /// The loaded library. Fields are the exported C functions of the same name.
        pub struct Lib {
            _lib: Library,
            $(pub $name: $ty,)*
        }
        impl Lib {
            /// `None` when libpipewire-0.3 (or one of the symbols) is missing: the feature is hidden.
            fn load_from(path: &str) -> Option<Lib> {
                unsafe {
                    let lib = Library::new(path).ok()?;
                    $(let $name: $ty = *lib.get::<$ty>(concat!(stringify!($name), "\0").as_bytes()).ok()?;)*
                    let api = Lib { _lib: lib, $($name,)* };
                    supported(&cstr((api.pw_get_library_version)())).then_some(api)
                }
            }
        }
    };
}

type P = *mut c_void;
syms! {
    pw_init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char);
    pw_get_library_version: unsafe extern "C" fn() -> *const c_char;
    pw_thread_loop_new: unsafe extern "C" fn(*const c_char, *const SpaDict) -> P;
    pw_thread_loop_get_loop: unsafe extern "C" fn(P) -> P;
    pw_thread_loop_start: unsafe extern "C" fn(P) -> c_int;
    pw_thread_loop_stop: unsafe extern "C" fn(P);
    pw_thread_loop_destroy: unsafe extern "C" fn(P);
    pw_thread_loop_lock: unsafe extern "C" fn(P);
    pw_thread_loop_unlock: unsafe extern "C" fn(P);
    pw_context_new: unsafe extern "C" fn(P, *mut PwProperties, usize) -> P;
    pw_context_destroy: unsafe extern "C" fn(P);
    pw_context_connect: unsafe extern "C" fn(P, *mut PwProperties, usize) -> P;
    pw_context_find_factory: unsafe extern "C" fn(P, *const c_char) -> P;
    pw_core_disconnect: unsafe extern "C" fn(P) -> c_int;
    pw_core_export: unsafe extern "C" fn(P, *const c_char, *const SpaDict, P, usize) -> P;
    pw_impl_factory_create_object: unsafe extern "C" fn(P, P, *const c_char, u32, *mut PwProperties, u32) -> P;
    pw_impl_node_update_properties: unsafe extern "C" fn(P, *const SpaDict) -> c_int;
    pw_impl_node_destroy: unsafe extern "C" fn(P);
    pw_proxy_add_object_listener: unsafe extern "C" fn(P, *mut SpaHook, *const c_void, *mut c_void);
    pw_proxy_destroy: unsafe extern "C" fn(P);
    pw_properties_new_dict: unsafe extern "C" fn(*const SpaDict) -> *mut PwProperties;
    pw_properties_free: unsafe extern "C" fn(*mut PwProperties);
}

fn supported(version: &str) -> bool {
    let mut parts = version.split('.');
    let number = |x: Option<&str>| x.and_then(|s| s.parse::<u32>().ok());
    matches!(
        (number(parts.next()), number(parts.next())),
        (Some(0), Some(3)) | (Some(1), Some(_))
    ) && number(parts.next()).is_some()
        && parts.next().is_none()
}

/// The library also backs JACK. Keep it loaded and initialise it just once across reconnects.
pub fn library() -> Option<&'static Lib> {
    static API: OnceLock<Option<Lib>> = OnceLock::new();
    API.get_or_init(|| {
        let lib = Lib::load_from("libpipewire-0.3.so.0")?;
        unsafe { (lib.pw_init)(ptr::null_mut(), ptr::null_mut()) };
        Some(lib)
    })
    .as_ref()
}

/// A dict keeps user-supplied names literal, including quotes and SPA container syntax.
pub fn props(lib: &Lib, kv: &[(&str, &str)]) -> Option<*mut PwProperties> {
    let pairs = kv
        .iter()
        .map(|(k, v)| Some((CString::new(*k).ok()?, CString::new(*v).ok()?)))
        .collect::<Option<Vec<_>>>()?;
    let items: Vec<_> = pairs
        .iter()
        .map(|(k, v)| SpaDictItem {
            key: k.as_ptr(),
            value: v.as_ptr(),
        })
        .collect();
    let dict = SpaDict {
        flags: 0,
        n_items: items.len().try_into().ok()?,
        items: items.as_ptr(),
    };
    // SAFETY: pw_properties_new_dict copies all entries before the strings go out of scope.
    let p = unsafe { (lib.pw_properties_new_dict)(&dict) };
    (!p.is_null()).then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn library_guard() {
        assert!(Lib::load_from("libdoes-not-exist.so").is_none());
        for v in ["0.3.74", "1.0.0", "1.6.12"] {
            assert!(supported(v));
        }
        for v in ["0.2.0", "0.4.0", "2.0.0", "1.x", "1.2", ""] {
            assert!(!supported(v));
        }
    }

    #[test]
    fn unknown_method_table_is_never_dereferenced() {
        let version = 1u32;
        let mut iface = SpaInterface {
            type_: ptr::null(),
            version: 3,
            cb: SpaCallbacks {
                funcs: ptr::from_ref(&version).cast(),
                data: ptr::null_mut(),
            },
        };
        let obj = ptr::from_mut(&mut iface).cast();
        unsafe {
            assert!(methods::<CoreMethods>(obj).is_none());
            assert!(methods::<RegistryMethods>(obj).is_none());
            assert!(methods::<MetadataMethods>(obj).is_none());
        }
    }
}
