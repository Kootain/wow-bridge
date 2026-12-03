//! Shared compiler-enforced contracts for all `wow-bridge` Rust crates.
//!
//! Collaborator crates (`wb-capture`, `wb-input`, `wb-tray`, `wb-ipc`) MUST treat
//! this crate as read-only and compile directly against its types and traits.

pub mod capture;
pub mod error;
pub mod input;
pub mod ipc;
pub mod proto;
pub mod tray;

pub use error::{WbError, WbResult};
