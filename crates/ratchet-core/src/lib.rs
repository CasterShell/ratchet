//! ratchet-core: pure logic. No IO, clocks, environment or threads.
//!
//! FROZEN after the skeleton step (with `types.rs` and `stop.rs`): owners may
//! only ADD here, and must say so in their report.
//!
//! File owners: `action.rs` Owner A; `artifact.rs`, `freshness.rs`,
//! `render.rs` Owner B; `types.rs`, `stop.rs`, `lib.rs` shared/frozen.
#![forbid(unsafe_code)]

pub mod action;
pub mod artifact;
pub mod freshness;
pub mod render;
pub mod skill;
pub mod stop;
pub mod testoutput;
pub mod types;

pub use types::*;
