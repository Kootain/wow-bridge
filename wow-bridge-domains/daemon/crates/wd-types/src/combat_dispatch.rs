//! Data contracts for the `combat.dispatch` real-time execution capability.

use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

fn default_ttl_ms() -> u32 {
    1200
}

fn default_retry_interval_ms() -> u16 {
    100
}

fn default_hold_ms() -> u16 {
    30
}

fn default_sqw_window_ms() -> u16 {
    400
}

fn default_sqw_target_offset_ms() -> u16 {
    180
}

fn default_min_lead_ms() -> u16 {
    80
}

fn default_max_lead_ms() -> u16 {
    340
}

fn default_max_keys_per_sec() -> u8 {
    8
}

/// Physical key + modifiers specification aligned with `wb-input`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct KeySpec {
    pub key: String,
    pub modifiers: Vec<String>,
}

/// Normalized keybinding entry from `character.actionbars`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActionBarKeyBinding {
    pub raw: String,
    pub key: String,
    pub modifiers: Vec<String>,
    #[serde(default = "default_true")]
    pub dispatchable: bool,
    #[serde(default)]
    pub reject_reason: Option<String>,
}

impl Default for ActionBarKeyBinding {
    fn default() -> Self {
        Self {
            raw: String::new(),
            key: String::new(),
            modifiers: Vec::new(),
            dispatchable: true,
            reject_reason: None,
        }
    }
}

/// Action bar slot snapshot entry consumed by `CombatDispatcher` for key resolution.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ActionBarSlotEntry {
    pub slot: u16,
    pub kind: String,
    pub id: Option<u32>,
    pub name: String,
    pub resolved_spell_id: Option<u32>,
    pub resolved_item_id: Option<u32>,
    pub macro_body: Option<String>,
    pub has_stopcasting: bool,
    pub bindings: Vec<ActionBarKeyBinding>,
    pub page_or_bar: String,
}

/// Target action to execute (resolved against `character.actionbars` or validated directly for `RawKey`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionTarget {
    Spell {
        spell_id: u32,
        #[serde(default)]
        spell_name: Option<String>,
    },
    Item {
        item_id: u32,
        #[serde(default)]
        item_name: Option<String>,
    },
    Macro {
        macro_name: String,
    },
    RawKey {
        key: String,
        #[serde(default)]
        modifiers: Vec<String>,
    },
}

/// Scheduling strategy for a [`CastIntent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FireTiming {
    #[default]
    Immediate,
    SpellQueueWindow,
    InterruptAndCast,
}

/// Last-millisecond verification guard for `FireTiming::InterruptAndCast`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CancelGuard {
    pub expected_casting_spell_id: Option<u32>,
    pub max_elapsed_ms: Option<u32>,
    pub min_remaining_ms: Option<u32>,
    pub is_channel_cancel: bool,
    pub fallback_to_sqw_if_too_late: bool,
}

/// Closed-loop confirmation condition checked against live in-process `DomainStore` state.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AckExpectation {
    #[default]
    CastOrGcd,
    CooldownStarted {
        id: u32,
    },
    PlayerBuffChanged {
        aura_name: String,
    },
    KeySentOnly,
}

/// Semantic cast intent submitted by a Layer 3 application to `combat.dispatch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CastIntent {
    pub intent_id: u64,
    pub target: ActionTarget,
    #[serde(default)]
    pub timing: FireTiming,
    #[serde(default)]
    pub ack: AckExpectation,
    #[serde(default)]
    pub cancel_guard: Option<CancelGuard>,
    #[serde(default)]
    pub follow_up: Option<Box<CastIntent>>,
    #[serde(default = "default_true")]
    pub preempt_pending: bool,
    #[serde(default)]
    pub expected_state_rev: Option<u64>,
    #[serde(default = "default_ttl_ms")]
    pub ttl_ms: u32,
    #[serde(default)]
    pub max_retries: u8,
    #[serde(default = "default_retry_interval_ms")]
    pub retry_interval_ms: u16,
    #[serde(default = "default_hold_ms")]
    pub hold_ms: u16,
    #[serde(default)]
    pub trace_tag: Option<String>,
}

/// Session-level safety and timing policy for `combat.dispatch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DispatchPolicy {
    #[serde(default = "default_true")]
    pub require_target_exists: bool,
    #[serde(default = "default_true")]
    pub require_target_hostile: bool,
    #[serde(default = "default_true")]
    pub require_target_alive: bool,
    #[serde(default = "default_true")]
    pub require_player_alive: bool,
    #[serde(default = "default_true")]
    pub require_glyph_complete: bool,
    #[serde(default)]
    pub allowed_target_names: Vec<String>,
    #[serde(default = "default_sqw_window_ms")]
    pub sqw_window_ms: u16,
    #[serde(default = "default_sqw_target_offset_ms")]
    pub sqw_target_offset_ms: u16,
    #[serde(default = "default_min_lead_ms")]
    pub min_lead_ms: u16,
    #[serde(default = "default_max_lead_ms")]
    pub max_lead_ms: u16,
    #[serde(default)]
    pub stopcasting_key: Option<KeySpec>,
    #[serde(default = "default_max_keys_per_sec")]
    pub max_keys_per_sec: u8,
}

impl Default for DispatchPolicy {
    fn default() -> Self {
        Self {
            require_target_exists: true,
            require_target_hostile: true,
            require_target_alive: true,
            require_player_alive: true,
            require_glyph_complete: true,
            allowed_target_names: Vec::new(),
            sqw_window_ms: default_sqw_window_ms(),
            sqw_target_offset_ms: default_sqw_target_offset_ms(),
            min_lead_ms: default_min_lead_ms(),
            max_lead_ms: default_max_lead_ms(),
            stopcasting_key: None,
            max_keys_per_sec: default_max_keys_per_sec(),
        }
    }
}

/// Terminal outcome of a dispatched [`CastIntent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchOutcome {
    Confirmed,
    KeySent,
    Preempted,
    Canceled,
    Expired,
    RetryExhausted,
    RejectedGuardrail,
    RejectedNoBinding,
    RejectedStaleRev,
    AbortedSafety,
    BusyWriteLock,
}

/// Structured audit receipt pushed asynchronously on `ExtEvent("combat.dispatch.receipt")`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DispatchReceipt {
    pub intent_id: u64,
    pub trace_tag: Option<String>,
    pub outcome: DispatchOutcome,
    pub detail: Option<String>,
    pub resolved_key: Option<String>,
    pub ack_source: Option<String>,
    pub submitted_at_ns: u64,
    pub scheduled_fire_at_ns: Option<u64>,
    pub pressed_at_ns: Option<u64>,
    pub ack_at_ns: Option<u64>,
    pub estimated_latency_ms: f32,
    pub retries_used: u8,
}

impl Default for DispatchReceipt {
    fn default() -> Self {
        Self {
            intent_id: 0,
            trace_tag: None,
            outcome: DispatchOutcome::Canceled,
            detail: None,
            resolved_key: None,
            ack_source: None,
            submitted_at_ns: 0,
            scheduled_fire_at_ns: None,
            pressed_at_ns: None,
            ack_at_ns: None,
            estimated_latency_ms: 60.0,
            retries_used: 0,
        }
    }
}

/// Runtime telemetry snapshot returned by `combat.dispatch` `op: "status"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DispatcherStatus {
    pub state: String,
    pub active_intent_id: Option<u64>,
    pub pending_next_intent_id: Option<u64>,
    pub ewma_latency_ms: f32,
    pub p50_ack_ms: f32,
    pub p95_ack_ms: f32,
    pub queue_hit_rate: f32,
    pub total_submitted: u64,
    pub total_confirmed: u64,
    pub total_rejected: u64,
    pub total_aborted: u64,
    pub actionbar_slots_cached: usize,
    pub policy: DispatchPolicy,
}

impl Default for DispatcherStatus {
    fn default() -> Self {
        Self {
            state: "idle".to_string(),
            active_intent_id: None,
            pending_next_intent_id: None,
            ewma_latency_ms: 60.0,
            p50_ack_ms: 0.0,
            p95_ack_ms: 0.0,
            queue_hit_rate: 0.0,
            total_submitted: 0,
            total_confirmed: 0,
            total_rejected: 0,
            total_aborted: 0,
            actionbar_slots_cached: 0,
            policy: DispatchPolicy::default(),
        }
    }
}

/// Request payload for `ClientMsg::Ext(channel = "combat.dispatch")`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CombatDispatchRequest {
    Configure {
        #[serde(default)]
        policy: DispatchPolicy,
        #[serde(default)]
        actionbars: Option<Vec<ActionBarSlotEntry>>,
    },
    UpdateActionbars {
        slots: Vec<ActionBarSlotEntry>,
    },
    Submit {
        intent: CastIntent,
    },
    Cancel {
        intent_id: u64,
    },
    AbortAll,
    Status,
}

/// Synchronous acknowledgment payload for `combat.dispatch` control/submit RPCs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CombatDispatchAck {
    pub ok: bool,
    pub accepted: bool,
    pub intent_id: Option<u64>,
    pub detail: Option<String>,
    pub receipt: Option<DispatchReceipt>,
}

impl Default for CombatDispatchAck {
    fn default() -> Self {
        Self {
            ok: true,
            accepted: true,
            intent_id: None,
            detail: None,
            receipt: None,
        }
    }
}
