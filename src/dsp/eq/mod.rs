//! RL-EQ. Settings are plain editable data. Filter design uses stack storage so the
//! audio thread can redesign a moving band without touching the allocator.
mod dynamics;
mod filter;
mod settings;
pub use settings::*;
mod response;
mod runtime;
pub use response::Response;
pub use runtime::{Engine, Prepared};
