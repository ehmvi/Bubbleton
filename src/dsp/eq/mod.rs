//! RL-EQ. Settings are plain editable data. Filter design uses stack storage so the
//! audio thread can redesign a moving band without touching the allocator.
mod analyzer;
mod dynamics;
mod filter;
mod hq;
mod linear;
mod response;
mod runtime;
mod settings;
mod spectral;
pub use analyzer::{Analyzer, Measurements};
pub use response::Response;
pub use runtime::{Engine, Prepared};
pub use settings::*;
