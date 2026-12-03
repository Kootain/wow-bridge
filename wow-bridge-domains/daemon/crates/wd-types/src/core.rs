use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Open WoW UI panel flags from `domain.core` hub state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPanelsState {
    pub ah: bool,
    pub mail: bool,
    pub bank: bool,
    pub warband_bank: bool,
    pub guild_bank: bool,
    pub merchant: bool,
    pub profession: bool,
    pub trade: bool,
}

/// Summary status for a single registered WoW domain app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSummary {
    pub state: String,
    pub deps_ok: bool,
}

impl Default for AppSummary {
    fn default() -> Self {
        Self {
            state: "STOPPED".to_string(),
            deps_ok: true,
        }
    }
}

/// Unified `domain.core` hub state (combining `State("hub")` + `Stream("registry")`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HubState {
    pub schema_ver: u32,
    pub character: String,
    pub realm: String,
    pub combat: bool,
    pub ui: UiPanelsState,
    pub loaded_domains: Vec<String>,
    pub apps: BTreeMap<String, AppSummary>,
    pub active_caps: Vec<String>,
}

impl Default for HubState {
    fn default() -> Self {
        Self {
            schema_ver: 1,
            character: String::new(),
            realm: String::new(),
            combat: false,
            ui: UiPanelsState::default(),
            loaded_domains: Vec::new(),
            apps: BTreeMap::new(),
            active_caps: Vec::new(),
        }
    }
}

/// Detailed app descriptor returned by `domain.core` `apps.list` query.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub state: String,
    pub deps: Vec<String>,
    pub missing_deps: Vec<String>,
    pub custom_status: String,
    pub last_error: String,
}

/// Single capability descriptor inside `DomainCatalogEntry`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CapabilityCatalogEntry {
    pub id: String,
    pub name: String,
    pub tier: String,
    pub active: bool,
    pub mounted: bool,
    pub ref_count: u32,
}

/// Single domain descriptor returned by `domain.core` `domains.catalog` query.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DomainCatalogEntry {
    pub name: String,
    pub namespace: String,
    pub addon_name: String,
    pub version: u32,
    pub pending_rebuild: bool,
    pub capabilities: Vec<CapabilityCatalogEntry>,
}

/// Live metadata for a connected external IPC client tracked by `wd-core`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalClientInfo {
    pub client_id: u64,
    pub client_name: String,
    pub sdk_version: String,
    pub role: String,
    pub bound_apps: Vec<String>,
    pub subscribed_domains: Vec<String>,
    pub interactive_leases: u32,
    pub connected_at_ns: u64,
}

/// Observable state of the global write lock & Interactive lease reference counter.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WriteLockStatus {
    pub holder_client_id: Option<u64>,
    pub holder_name: Option<String>,
    pub holder_method: Option<String>,
    pub queue_len: usize,
    pub interactive_refs: u32,
}

/// Decoded payload for `domain.core` `app.changed` event (`core.app_changed`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CoreAppChangedEvent {
    pub app_id: String,
    pub from: String,
    pub to: String,
    pub reason: String,
    pub error: String,
    pub seq: u16,
    pub lost: u16,
}
