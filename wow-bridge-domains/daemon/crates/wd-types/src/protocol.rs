use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::auction::AuctionStatusState;
use crate::combat::{
    AurasState, BossesState, CastingState, CombatLogState, CooldownsState, MeterState, VitalsState,
};
use crate::core::{ExternalClientInfo, HubState, WriteLockStatus};
use crate::inventory::SummaryState;
use crate::social::GroupState;
use crate::world::{NavState, ZoneState};

pub const CHANNEL_DOMAIN_SUBSCRIBE: &str = "domain.subscribe";
pub const CHANNEL_DOMAIN_UNSUBSCRIBE: &str = "domain.unsubscribe";
pub const CHANNEL_DOMAIN_GET: &str = "domain.get";
pub const CHANNEL_DOMAIN_ACTION: &str = "domain.action";
pub const CHANNEL_DOMAIN_SESSION: &str = "domain.session";
pub const CHANNEL_DOMAIN_INFO: &str = "domain.info";
pub const CHANNEL_DOMAIN_SNAPSHOT: &str = "domain.snapshot";
pub const CHANNEL_DOMAIN_DELTA: &str = "domain.delta";
pub const CHANNEL_DOMAIN_EVENT: &str = "domain.event";
pub const CHANNEL_COMBAT_DISPATCH: &str = "combat.dispatch";
pub const CHANNEL_COMBAT_DISPATCH_RECEIPT: &str = "combat.dispatch.receipt";

fn default_true() -> bool {
    true
}

fn default_domains_all() -> Vec<String> {
    vec!["*".to_string()]
}

fn default_empty_object() -> Value {
    Value::Object(Map::new())
}

fn default_get_timeout_ms() -> u32 {
    10_000
}

fn default_action_timeout_ms() -> u32 {
    8_000
}

fn default_lock_timeout_ms() -> u64 {
    5_000
}

/// Request payload for `ClientMsg::Ext(channel = "domain.subscribe")`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubscribeRequest {
    #[serde(default = "default_domains_all")]
    pub domains: Vec<String>,
    #[serde(default = "default_true")]
    pub include_events: bool,
    #[serde(default)]
    pub push_min_interval_ms: u64,
}

impl Default for SubscribeRequest {
    fn default() -> Self {
        Self {
            domains: default_domains_all(),
            include_events: true,
            push_min_interval_ms: 0,
        }
    }
}

/// Response payload for `domain.subscribe`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SubscribeResponse {
    pub subscribed: Vec<String>,
    pub rev: u64,
}

/// Request payload for `ClientMsg::Ext(channel = "domain.unsubscribe")`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UnsubscribeRequest {
    /// Empty list unsubscribes all domains/capabilities for this client.
    pub domains: Vec<String>,
}

/// Response payload for `domain.unsubscribe`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UnsubscribeResponse {
    pub subscribed: Vec<String>,
}

/// Cache lookup strategy for `domain.get`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CachePolicy {
    #[default]
    Default,
    Refresh,
    CacheOnly,
}

/// Request payload for `ClientMsg::Ext(channel = "domain.get")`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DomainGetRequest {
    pub domain: String,
    pub capability: String,
    pub method: String,
    #[serde(default = "default_empty_object")]
    pub params: Value,
    #[serde(default)]
    pub cache_policy: CachePolicy,
    #[serde(default)]
    pub max_age_ms: Option<u64>,
    #[serde(default = "default_get_timeout_ms")]
    pub timeout_ms: u32,
    #[serde(default)]
    pub auto_interactive: bool,
    #[serde(default = "default_true")]
    pub require_active: bool,
}

impl Default for DomainGetRequest {
    fn default() -> Self {
        Self {
            domain: String::new(),
            capability: String::new(),
            method: String::new(),
            params: default_empty_object(),
            cache_policy: CachePolicy::Default,
            max_age_ms: None,
            timeout_ms: default_get_timeout_ms(),
            auto_interactive: false,
            require_active: true,
        }
    }
}

/// Response payload for `domain.get`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DomainGetResponse {
    pub data: Value,
    pub from_cache: bool,
    pub age_ms: u64,
    pub rtt_ms: f64,
}

impl Default for DomainGetResponse {
    fn default() -> Self {
        Self {
            data: Value::Null,
            from_cache: false,
            age_ms: 0,
            rtt_ms: 0.0,
        }
    }
}

/// Request payload for `ClientMsg::Ext(channel = "domain.action")`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DomainActionRequest {
    pub domain: String,
    pub capability: String,
    pub method: String,
    #[serde(default = "default_empty_object")]
    pub params: Value,
    #[serde(default = "default_true")]
    pub auto_interactive: bool,
    #[serde(default)]
    pub allow_hardware_click: bool,
    #[serde(default = "default_action_timeout_ms")]
    pub timeout_ms: u32,
    #[serde(default = "default_lock_timeout_ms")]
    pub lock_timeout_ms: u64,
}

impl Default for DomainActionRequest {
    fn default() -> Self {
        Self {
            domain: String::new(),
            capability: String::new(),
            method: String::new(),
            params: default_empty_object(),
            auto_interactive: true,
            allow_hardware_click: false,
            timeout_ms: default_action_timeout_ms(),
            lock_timeout_ms: default_lock_timeout_ms(),
        }
    }
}

/// Response payload for `domain.action`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DomainActionResponse {
    pub ok: bool,
    pub status: String,
    pub code: String,
    pub data: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub rtt_ms: f64,
}

impl Default for DomainActionResponse {
    fn default() -> Self {
        Self {
            ok: false,
            status: "failed".to_string(),
            code: "ADDON_ERROR".to_string(),
            data: Value::Null,
            error: None,
            rtt_ms: 0.0,
        }
    }
}

/// Operations supported by `domain.session`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOp {
    Register,
    BindApp,
    UnbindApp,
    AcquireInteractive,
    ReleaseInteractive,
}

/// Request payload for `ClientMsg::Ext(channel = "domain.session")`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainSessionRequest {
    pub op: SessionOp,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub auto_stop_on_disconnect: bool,
}

/// Response payload for `domain.session`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DomainSessionResponse {
    pub ok: bool,
    pub client_id: u64,
    pub interactive_refs: u32,
    pub bound_apps: Vec<String>,
}

/// Cache telemetry exposed via `domain.info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheMetrics {
    pub hits: u64,
    pub misses: u64,
    pub coalesced: u64,
    pub invalidations: u64,
    pub entries: usize,
}

/// Response payload for `ClientMsg::Ext(channel = "domain.info")`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DomainInfoResponse {
    pub daemon_version: String,
    pub epoch_id: u64,
    pub rev: u64,
    pub uplink_mode: String,
    pub loaded_domains: Vec<String>,
    pub active_caps: Vec<String>,
    pub external_clients: Vec<ExternalClientInfo>,
    pub write_lock: WriteLockStatus,
    pub cache: CacheMetrics,
}

/// `core` section inside `domain.snapshot` / `domain.delta`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CoreStateSection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub: Option<HubState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_clients: Option<Vec<ExternalClientInfo>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write_lock: Option<WriteLockStatus>,
}

impl CoreStateSection {
    pub fn is_empty(&self) -> bool {
        self.hub.is_none() && self.external_clients.is_none() && self.write_lock.is_none()
    }
}

/// `combat` section inside `domain.snapshot` / `domain.delta`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CombatStateSection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vitals: Option<VitalsState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auras: Option<AurasState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub casting: Option<CastingState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cooldowns: Option<CooldownsState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<CombatLogState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meter: Option<MeterState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boss: Option<BossesState>,
}

impl CombatStateSection {
    pub fn is_empty(&self) -> bool {
        self.vitals.is_none()
            && self.auras.is_none()
            && self.casting.is_none()
            && self.cooldowns.is_none()
            && self.log.is_none()
            && self.meter.is_none()
            && self.boss.is_none()
    }
}

/// `world` section inside `domain.snapshot` / `domain.delta`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorldStateSection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<ZoneState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nav: Option<NavState>,
}

impl WorldStateSection {
    pub fn is_empty(&self) -> bool {
        self.zone.is_none() && self.nav.is_none()
    }
}

/// `inventory` section inside `domain.snapshot` / `domain.delta`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InventoryStateSection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<SummaryState>,
}

impl InventoryStateSection {
    pub fn is_empty(&self) -> bool {
        self.summary.is_none()
    }
}

/// `auction` section inside `domain.snapshot` / `domain.delta`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AuctionStateSection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<AuctionStatusState>,
}

impl AuctionStateSection {
    pub fn is_empty(&self) -> bool {
        self.status.is_none()
    }
}

/// `social` section inside `domain.snapshot` / `domain.delta`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SocialStateSection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupState>,
}

impl SocialStateSection {
    pub fn is_empty(&self) -> bool {
        self.group.is_none()
    }
}

/// Shared payload format for `ExtEvent("domain.snapshot")` and `ExtEvent("domain.delta")`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DomainStatePayload {
    pub epoch_id: u64,
    pub rev: u64,
    pub updated_at_ns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub core: Option<CoreStateSection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub combat: Option<CombatStateSection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub world: Option<WorldStateSection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inventory: Option<InventoryStateSection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auction: Option<AuctionStateSection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub social: Option<SocialStateSection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
}

impl DomainStatePayload {
    pub fn has_changes(&self) -> bool {
        self.core.as_ref().is_some_and(|s| !s.is_empty())
            || self.combat.as_ref().is_some_and(|s| !s.is_empty())
            || self.world.as_ref().is_some_and(|s| !s.is_empty())
            || self.inventory.as_ref().is_some_and(|s| !s.is_empty())
            || self.auction.as_ref().is_some_and(|s| !s.is_empty())
            || self.social.as_ref().is_some_and(|s| !s.is_empty())
            || !self.removed.is_empty()
    }
}

/// Typed envelope pushed on `ExtEvent(channel = "domain.event")`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DomainEventEnvelope {
    pub event: String,
    pub domain: String,
    pub capability: String,
    pub seq: u16,
    pub lost: u16,
    pub received_at_ns: u64,
    pub data: Value,
}
