use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuctionMarketHouse {
    Unknown,
    Alliance,
    Horde,
    Neutral,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuctionDumpScheduleMode {
    Aggregate,
    Raw,
}

/// Lua-owned timer state, available through the passive auction status stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuctionDumpScheduleState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub enabled: bool,
    pub mode: AuctionDumpScheduleMode,
    pub running: bool,
    pub finishing_in_flight: bool,
    pub interval_seconds: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_due_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_dump_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Decoded `auction.status` state from `State("domain.auction", "status")`.
///
/// Supports both the Phase 1 shell 2-element array `[flags, owned_count]` and
/// the full auction status array as well as legacy map encoding.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AuctionStatusState {
    pub open: bool,
    pub busy: bool,
    pub throttled: bool,
    pub owned_count: i64,
    pub implemented: bool,
    pub watching: bool,
    pub watch_paused: bool,
    pub replicate_ready: bool,
    pub replicate_cd_sec: i64,
    pub watch_cycle_len: i64,
    pub watch_cursor: i64,
    pub watch_round: i64,
    pub busy_op: i64,
    pub dump_phase: i64,
    pub dump_processed: i64,
    pub dump_total: i64,
    /// Older add-ons omit this field, while a current add-on can explicitly report unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub market_house: Option<AuctionMarketHouse>,
    /// Active auction house session, or zero when a session-aware add-on has no active session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auction_session: Option<u64>,
    /// Missing when the add-on predates passive timer state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dump_schedule: Option<AuctionDumpScheduleState>,
}
