//! Core Layer 2 game-domain engine implementing `wb_daemon::DaemonExtension`.

pub mod cache;
pub mod clients;
pub mod combat_dispatch;
pub mod decoder;
pub mod extension;
pub mod store;
pub mod subscriptions;
pub mod write_arbiter;

pub use cache::{build_cache_key, default_ttl_ms, QueryWaiter, SharedQueryCache};
pub use clients::ClientTracker;
pub use combat_dispatch::CombatDispatcher;
pub use extension::WowDomainsExtension;
pub use store::{CapMask, DomainStore, StoreDelta};
pub use subscriptions::SubscriptionManager;
pub use write_arbiter::{WriteArbiter, WriteRequest};
