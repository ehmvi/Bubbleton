//! CLAP 1.2 C interface for LP64 Linux and macOS, from the public headers in
//! <https://github.com/free-audio/clap/tree/main/include/clap>. Unused function
//! slots are opaque. Nullable plugin callbacks use the C function pointer niche.
use std::ffi::{c_char, c_void};

type Str = *const c_char;
type Opaque = *const c_void;
pub type P = *const Plugin;
pub type H = *const Host;
type Id = u32;
type Version = [u32; 3];
pub const VERSION: Version = [1, 2, 0];

#[repr(C)]
pub struct Entry {
    pub version: Version,
    pub init: Option<unsafe extern "C" fn(Str) -> bool>,
    pub deinit: Opaque,
    pub get_factory: Option<unsafe extern "C" fn(Str) -> Opaque>,
}

#[repr(C)]
pub struct Factory {
    pub count: Option<unsafe extern "C" fn(*const Factory) -> u32>,
    pub descriptor: Option<unsafe extern "C" fn(*const Factory, u32) -> *const Descriptor>,
    pub create: Option<unsafe extern "C" fn(*const Factory, H, Str) -> P>,
}

#[repr(C)]
pub struct Descriptor {
    pub version: Version,
    pub id: Str,
    pub name: Str,
    pub vendor: Str,
    pub url: Str,
    pub manual_url: Str,
    pub support_url: Str,
    pub plugin_version: Str,
    pub description: Str,
    pub features: *const Str,
}

#[repr(C)]
pub struct Host {
    pub version: Version,
    pub data: *mut c_void,
    pub name: Str,
    pub vendor: Str,
    pub url: Str,
    pub host_version: Str,
    pub get_extension: unsafe extern "C" fn(H, Str) -> Opaque,
    pub request_restart: unsafe extern "C" fn(H),
    pub request_process: unsafe extern "C" fn(H),
    pub request_callback: unsafe extern "C" fn(H),
}

#[repr(C)]
pub struct Plugin {
    pub desc: *const Descriptor,
    pub data: *mut c_void,
    pub init: Option<unsafe extern "C" fn(P) -> bool>,
    pub destroy: Option<unsafe extern "C" fn(P)>,
    pub activate: Option<unsafe extern "C" fn(P, f64, u32, u32) -> bool>,
    pub deactivate: Option<unsafe extern "C" fn(P)>,
    pub start: Option<unsafe extern "C" fn(P) -> bool>,
    pub stop: Option<unsafe extern "C" fn(P)>,
    pub reset: Opaque,
    pub process: Option<unsafe extern "C" fn(P, *const Process) -> i32>,
    pub get_extension: Option<unsafe extern "C" fn(P, Str) -> Opaque>,
    pub on_main_thread: Option<unsafe extern "C" fn(P)>,
}

#[repr(C)]
pub struct AudioPorts {
    pub count: Option<unsafe extern "C" fn(P, bool) -> u32>,
    pub get: Option<unsafe extern "C" fn(P, u32, bool, *mut PortInfo) -> bool>,
}

#[repr(C)]
pub struct PortInfo {
    pub id: Id,
    pub name: [c_char; 256],
    pub flags: u32,
    pub channel_count: u32,
    pub port_type: Str,
    pub in_place_pair: Id,
}

#[derive(Default)]
#[repr(C)]
pub struct Buffer {
    pub data32: *mut *mut f32,
    pub data64: *mut *mut f64,
    pub channel_count: u32,
    pub latency: u32,
    pub constant_mask: u64,
}

#[repr(C)]
pub struct Process {
    pub steady_time: i64,
    pub frames_count: u32,
    pub transport: Opaque,
    pub inputs: *const Buffer,
    pub outputs: *mut Buffer,
    pub input_count: u32,
    pub output_count: u32,
    pub in_events: *const InputEvents,
    pub out_events: *const OutputEvents,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct Header {
    pub size: u32,
    pub time: u32,
    pub space_id: u16,
    pub kind: u16,
    pub flags: u32,
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Note {
    pub header: Header,
    pub note_id: i32,
    pub port: i16,
    pub channel: i16,
    pub key: i16,
    pub velocity: f64,
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Midi {
    pub header: Header,
    pub port: u16,
    pub data: [u8; 3],
}

#[repr(C)]
pub union Event {
    pub note: Note,
    pub midi: Midi,
}

#[repr(C)]
pub struct InputEvents {
    pub ctx: Opaque,
    pub size: unsafe extern "C" fn(*const Self) -> u32,
    pub get: unsafe extern "C" fn(*const Self, u32) -> *const Header,
}

#[repr(C)]
pub struct OutputEvents {
    pub ctx: Opaque,
    pub try_push: unsafe extern "C" fn(*const Self, *const Header) -> bool,
}

#[repr(C)]
pub struct Params {
    pub count: Opaque,
    pub get_info: Opaque,
    pub get_value: Opaque,
    pub value_to_text: Opaque,
    pub text_to_value: Opaque,
    pub flush: Option<unsafe extern "C" fn(P, *const InputEvents, *const OutputEvents)>,
}

#[repr(C)]
pub struct Latency {
    pub get: Option<unsafe extern "C" fn(P) -> u32>,
}

#[repr(C)]
pub struct InputStream {
    pub ctx: *mut c_void,
    pub read: unsafe extern "C" fn(*const Self, *mut c_void, u64) -> i64,
}

#[repr(C)]
pub struct OutputStream {
    pub ctx: *mut c_void,
    pub write: unsafe extern "C" fn(*const Self, Opaque, u64) -> i64,
}

#[repr(C)]
pub struct State {
    pub save: Option<unsafe extern "C" fn(P, *const OutputStream) -> bool>,
    pub load: Option<unsafe extern "C" fn(P, *const InputStream) -> bool>,
}

#[repr(C)]
pub struct Window {
    pub api: Str,
    // Both X11's unsigned long and Cocoa's NSView pointer occupy one word.
    pub parent: *mut c_void,
}

#[repr(C)]
pub struct Gui {
    pub supported: Option<unsafe extern "C" fn(P, Str, bool) -> bool>,
    pub preferred: Opaque,
    pub create: Option<unsafe extern "C" fn(P, Str, bool) -> bool>,
    pub destroy: Option<unsafe extern "C" fn(P)>,
    pub set_scale: Opaque,
    pub get_size: Option<unsafe extern "C" fn(P, *mut u32, *mut u32) -> bool>,
    pub can_resize: Option<unsafe extern "C" fn(P) -> bool>,
    pub resize_hints: Opaque,
    pub adjust_size: Option<unsafe extern "C" fn(P, *mut u32, *mut u32) -> bool>,
    pub set_size: Option<unsafe extern "C" fn(P, u32, u32) -> bool>,
    pub set_parent: Option<unsafe extern "C" fn(P, *const Window) -> bool>,
    pub set_transient: Opaque,
    pub suggest_title: Opaque,
    pub show: Option<unsafe extern "C" fn(P) -> bool>,
    pub hide: Option<unsafe extern "C" fn(P) -> bool>,
}

#[repr(C)]
pub struct HostGui {
    pub resize_hints_changed: unsafe extern "C" fn(H),
    pub request_resize: unsafe extern "C" fn(H, u32, u32) -> bool,
    pub request_show: unsafe extern "C" fn(H) -> bool,
    pub request_hide: unsafe extern "C" fn(H) -> bool,
    pub closed: unsafe extern "C" fn(H, bool),
}

#[repr(C)]
pub struct HostParams {
    pub rescan: unsafe extern "C" fn(H, u32),
    pub clear: unsafe extern "C" fn(H, Id, u32),
    pub request_flush: unsafe extern "C" fn(H),
}

#[repr(C)]
pub struct ThreadCheck {
    pub is_main: unsafe extern "C" fn(H) -> bool,
    pub is_audio: unsafe extern "C" fn(H) -> bool,
}

#[repr(C)]
pub struct HostLog {
    pub log: unsafe extern "C" fn(H, i32, Str),
}

#[repr(C)]
pub struct HostState {
    pub mark_dirty: unsafe extern "C" fn(H),
}

#[repr(C)]
pub struct HostLatency {
    pub changed: unsafe extern "C" fn(H),
}

#[cfg(target_os = "linux")]
#[repr(C)]
pub struct HostTimer {
    pub register: unsafe extern "C" fn(H, u32, *mut Id) -> bool,
    pub unregister: unsafe extern "C" fn(H, Id) -> bool,
}

#[cfg(target_os = "linux")]
#[repr(C)]
pub struct Timer {
    pub on_timer: Option<unsafe extern "C" fn(P, Id)>,
}

#[cfg(target_os = "linux")]
#[repr(C)]
pub struct HostFd {
    pub register: unsafe extern "C" fn(H, i32, u32) -> bool,
    pub modify: unsafe extern "C" fn(H, i32, u32) -> bool,
    pub unregister: unsafe extern "C" fn(H, i32) -> bool,
}

#[cfg(target_os = "linux")]
#[repr(C)]
pub struct Fd {
    pub on_fd: Option<unsafe extern "C" fn(P, i32, u32)>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn lp64_layout() {
        assert_eq!(size_of::<Entry>(), 40);
        assert_eq!(offset_of!(Entry, init), 16);
        assert_eq!(size_of::<Descriptor>(), 88);
        assert_eq!(offset_of!(Descriptor, id), 16);
        assert_eq!(size_of::<Factory>(), 24);
        assert_eq!(size_of::<Host>(), 88);
        assert_eq!(offset_of!(Host, get_extension), 56);
        assert_eq!(size_of::<Plugin>(), 96);
        assert_eq!(offset_of!(Plugin, process), 72);
        assert_eq!(offset_of!(Plugin, on_main_thread), 88);
        assert_eq!(size_of::<PortInfo>(), 288);
        assert_eq!(offset_of!(PortInfo, channel_count), 264);
        assert_eq!(size_of::<Buffer>(), 32);
        assert_eq!(offset_of!(Buffer, constant_mask), 24);
        assert_eq!(size_of::<Process>(), 64);
        assert_eq!(offset_of!(Process, inputs), 24);
        assert_eq!(offset_of!(Process, out_events), 56);
        assert_eq!(size_of::<Header>(), 16);
        assert_eq!(size_of::<Event>(), 40);
        assert_eq!(offset_of!(Note, velocity), 32);
        assert_eq!(size_of::<Midi>(), 24);
        assert_eq!(offset_of!(Midi, data), 18);
        assert_eq!(size_of::<InputEvents>(), 24);
        assert_eq!(size_of::<OutputEvents>(), 16);
        assert_eq!(offset_of!(Params, flush), 40);
        assert_eq!(size_of::<Gui>(), 120);
        assert_eq!(offset_of!(Gui, set_parent), 80);
        assert_eq!(offset_of!(Gui, hide), 112);
        assert_eq!(size_of::<Window>(), 16);
        assert_eq!(size_of::<HostGui>(), 40);
    }
}
