//! VST 2.4 binary interface written from public documentation of the ABI: the `AEffect`
//! layout, opcodes, flags, `VstEvents`/`VstMidiEvent`, `ERect`. Only what the host uses.
//! Spec: `plugins-vst2-scan` sections 3.4 and 3.5. Layout is for Linux and macOS
//! (LP64, `extern "C"`).
use std::ffi::c_void;

/// `AEffect::magic`: the four bytes 'VstP' read as a big-endian integer.
pub const MAGIC: i32 = 0x5673_7450;

/// Plugin-to-host callback; same shape as the dispatcher.
pub type HostCallback = unsafe extern "C" fn(
    effect: *mut AEffect,
    opcode: i32,
    index: i32,
    value: isize,
    ptr: *mut c_void,
    opt: f32,
) -> isize;
/// Entry symbol (`VSTPluginMain` / `main_macho` / `main`): returns the effect, or NULL.
pub type EntryFn = unsafe extern "C" fn(host: HostCallback) -> *mut AEffect;
pub type DispatcherFn = unsafe extern "C" fn(
    effect: *mut AEffect,
    opcode: i32,
    index: i32,
    value: isize,
    ptr: *mut c_void,
    opt: f32,
) -> isize;
pub type ProcessFn =
    unsafe extern "C" fn(effect: *mut AEffect, inputs: *mut *mut f32, outputs: *mut *mut f32, frames: i32);
pub type ProcessDoubleFn =
    unsafe extern "C" fn(effect: *mut AEffect, inputs: *mut *mut f64, outputs: *mut *mut f64, frames: i32);
pub type SetParameterFn = unsafe extern "C" fn(effect: *mut AEffect, index: i32, value: f32);
pub type GetParameterFn = unsafe extern "C" fn(effect: *mut AEffect, index: i32) -> f32;

/// The effect object a plugin returns from its entry point. Function pointers are `Option`
/// because a plugin may leave any of them NULL.
#[repr(C)]
pub struct AEffect {
    pub magic: i32,
    pub dispatcher: Option<DispatcherFn>,
    /// Deprecated accumulating process; never called.
    pub process: Option<ProcessFn>,
    pub set_parameter: Option<SetParameterFn>,
    pub get_parameter: Option<GetParameterFn>,
    pub num_programs: i32,
    pub num_params: i32,
    pub num_inputs: i32,
    pub num_outputs: i32,
    pub flags: i32,
    pub resvd1: isize,
    pub resvd2: isize,
    pub initial_delay: i32,
    pub real_qualities: i32,
    pub off_qualities: i32,
    pub io_ratio: f32,
    /// Owned by the plugin.
    pub object: *mut c_void,
    /// Owned by the host.
    pub user: *mut c_void,
    pub unique_id: i32,
    pub version: i32,
    pub process_replacing: Option<ProcessFn>,
    pub process_double_replacing: Option<ProcessDoubleFn>,
    pub future: [u8; 56],
}

// Flags (`AEffect::flags`).
pub const FLAG_HAS_EDITOR: i32 = 1 << 0;
pub const FLAG_CAN_REPLACING: i32 = 1 << 4;
pub const FLAG_PROGRAM_CHUNKS: i32 = 1 << 5;
pub const FLAG_IS_SYNTH: i32 = 1 << 8;

// Dispatcher opcodes (host to plugin).
pub const EFF_OPEN: i32 = 0;
pub const EFF_CLOSE: i32 = 1;
pub const EFF_SET_SAMPLE_RATE: i32 = 10;
pub const EFF_SET_BLOCK_SIZE: i32 = 11;
pub const EFF_MAINS_CHANGED: i32 = 12;
pub const EFF_EDIT_GET_RECT: i32 = 13;
pub const EFF_EDIT_OPEN: i32 = 14;
pub const EFF_EDIT_CLOSE: i32 = 15;
pub const EFF_EDIT_IDLE: i32 = 19;
pub const EFF_GET_CHUNK: i32 = 23;
pub const EFF_SET_CHUNK: i32 = 24;
pub const EFF_PROCESS_EVENTS: i32 = 25;
pub const EFF_GET_EFFECT_NAME: i32 = 45;
pub const EFF_START_PROCESS: i32 = 71;
pub const EFF_STOP_PROCESS: i32 = 72;

// Host callback opcodes (plugin to host) that get a non-zero answer.
pub const AM_AUTOMATE: i32 = 0;
pub const AM_VERSION: i32 = 1;
pub const AM_SIZE_WINDOW: i32 = 15;
pub const AM_GET_SAMPLE_RATE: i32 = 16;
pub const AM_GET_BLOCK_SIZE: i32 = 17;
pub const AM_GET_VENDOR_STRING: i32 = 32;
pub const AM_GET_PRODUCT_STRING: i32 = 33;
pub const AM_GET_VENDOR_VERSION: i32 = 34;
pub const AM_CAN_DO: i32 = 37;
pub const AM_GET_LANGUAGE: i32 = 38;

/// `VstEvent::type_` of a MIDI event.
pub const MIDI_TYPE: i32 = 1;
/// Language answer "English".
pub const LANG_ENGLISH: isize = 1;

/// Generic event header plus payload, 32 bytes.
#[repr(C)]
pub struct VstEvent {
    pub type_: i32,
    pub byte_size: i32,
    pub delta_frames: i32,
    pub flags: i32,
    pub data: [u8; 16],
}

/// A short MIDI message, 32 bytes.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VstMidiEvent {
    pub type_: i32,
    pub byte_size: i32,
    pub delta_frames: i32,
    pub flags: i32,
    pub note_length: i32,
    pub note_offset: i32,
    pub midi_data: [u8; 4],
    pub detune: i8,
    pub note_off_velocity: u8,
    pub reserved1: u8,
    pub reserved2: u8,
}

/// The event list passed with `effProcessEvents`; its pointer array really is `num_events`
/// long, so the host uses [`VstEventsN`] with a fixed capacity.
#[repr(C)]
pub struct VstEvents {
    pub num_events: i32,
    pub reserved: isize,
    pub events: [*mut VstEvent; 2],
}

/// Same layout as [`VstEvents`] with room for `N` event pointers.
#[repr(C)]
pub struct VstEventsN<const N: usize> {
    pub num_events: i32,
    pub reserved: isize,
    pub events: [*mut VstEvent; N],
}

/// Editor rectangle returned by `effEditGetRect`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct ERect {
    pub top: i16,
    pub left: i16,
    pub bottom: i16,
    pub right: i16,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn aeffect_layout() {
        assert_eq!(offset_of!(AEffect, magic), 0x00);
        assert_eq!(offset_of!(AEffect, dispatcher), 0x08);
        assert_eq!(offset_of!(AEffect, process), 0x10);
        assert_eq!(offset_of!(AEffect, set_parameter), 0x18);
        assert_eq!(offset_of!(AEffect, get_parameter), 0x20);
        assert_eq!(offset_of!(AEffect, num_programs), 0x28);
        assert_eq!(offset_of!(AEffect, num_params), 0x2c);
        assert_eq!(offset_of!(AEffect, num_inputs), 0x30);
        assert_eq!(offset_of!(AEffect, num_outputs), 0x34);
        assert_eq!(offset_of!(AEffect, flags), 0x38);
        assert_eq!(offset_of!(AEffect, resvd1), 0x40);
        assert_eq!(offset_of!(AEffect, io_ratio), 0x5c);
        assert_eq!(offset_of!(AEffect, object), 0x60);
        assert_eq!(offset_of!(AEffect, user), 0x68);
        assert_eq!(offset_of!(AEffect, unique_id), 0x70);
        assert_eq!(offset_of!(AEffect, process_replacing), 0x78);
        assert_eq!(offset_of!(AEffect, process_double_replacing), 0x80);
        assert_eq!(size_of::<AEffect>(), 0xc0);
    }

    #[test]
    fn event_layout() {
        assert_eq!(size_of::<VstEvent>(), 32);
        assert_eq!(size_of::<VstMidiEvent>(), 32);
        assert_eq!(offset_of!(VstMidiEvent, midi_data), 24);
        assert_eq!(offset_of!(VstMidiEvent, detune), 28);
        assert_eq!(offset_of!(VstEvents, reserved), 8);
        assert_eq!(offset_of!(VstEvents, events), 16);
        assert_eq!(size_of::<VstEvents>(), 32);
        assert_eq!(offset_of!(VstEventsN<256>, events), 16);
        assert_eq!(size_of::<ERect>(), 8);
        assert_eq!(MAGIC.to_be_bytes(), *b"VstP");
    }
}
