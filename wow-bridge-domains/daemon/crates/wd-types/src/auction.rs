use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuctionMarketHouse {
    Unknown,
    Alliance,
    Horde,
    Neutral,
}

/// Decoded `auction.status` state from `State("domain.auction", "status")`.
///
/// Supports both the Phase 1 shell 2-element array `[flags, owned_count]` and
/// the full auction status array as well as legacy map encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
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
}
