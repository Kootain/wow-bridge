//! Local Loopback TCP (`127.0.0.1`) + atomic `daemon.json` + Token auth + Length-Prefixed
//! MessagePack IPC Hub (`wb-ipc`).

pub mod codec;
pub mod discovery;
pub mod hub;

pub use codec::{encode_frame, read_frame, write_frame};
pub use discovery::{generate_token_hex, resolve_discovery_path, DiscoveryGuard};
pub use hub::{IpcConfig, IpcHub};
