//! Strip devices and desktop programs. Only Linux talks to PipeWire.
#[cfg(target_os = "linux")]
mod server;
#[cfg(target_os = "linux")]
pub use server::{Connection, Snap};
