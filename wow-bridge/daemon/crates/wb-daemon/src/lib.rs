//! Wave 2 (`wb-daemon`): Full orchestration runtime combining `wb-capture`, `wb-proto`,
//! `wb-input`, `wb-ipc`, and `wb-tray`.

pub mod config;
pub mod extension;
pub mod lock;
pub mod logging;
pub mod manifest;
pub mod metrics;
pub mod optical;
pub mod runtime;
pub mod synthetic_sim;
pub mod uplink;
pub mod uplink_worker;

pub use config::{parse_args, usage_text, CliAction, DaemonConfig};
pub use extension::{DaemonExtension, ExtensionAction, ExtensionContext};
pub use lock::SingleInstanceLock;
pub use runtime::{run_daemon, run_daemon_with_extension, StartedDaemonInfo};
