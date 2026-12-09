//! Real-time combat key-dispatch engine (`combat.dispatch`).
//!
//! Runs in-process inside `wd-core` alongside `WriteArbiter`:
//! - Resolves semantic targets (`Spell`, `Item`, `Macro`, `RawKey`) against cached `character.actionbars`
//!   and Layer 1 `wb-input` allowlist validation.
//! - Extrapolates cast/GCD/cooldown timers locally with monotonic `Instant` shadow clock to hit
//!   WoW's 400ms Spell Queue Window with EWMA latency self-calibration.
//! - Enforces latest-intent preemption, in-flight anti-double-tap lock, closed-loop ACK matching,
//!   off-GCD `follow_up` chaining, `CancelGuard` hardcast/channel interrupt checks, and 6 hard guardrails.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use serde_json::Value;
use tracing::{debug, warn};
use wb_daemon::ExtensionAction;
use wb_input::validate_key_press;
use wb_types::input::{KeyModifier, KeyPressSpec, UplinkMode};
use wb_types::proto::ResponseStatus;
use wd_types::{
    AckExpectation, ActionBarSlotEntry, ActionTarget, CastEvent, CastIntent, CombatDispatchAck,
    DispatchOutcome, DispatchPolicy, DispatchReceipt, DispatcherStatus, FireTiming, KeySpec,
    CHANNEL_COMBAT_DISPATCH_RECEIPT,
};

use crate::store::{now_unix_ns, CapMask, DomainStore, StoreDelta};

const EWMA_INIT_MS: f32 = 60.0;
const EWMA_MIN_MS: f32 = 20.0;
const EWMA_MAX_MS: f32 = 200.0;
const EWMA_ALPHA: f32 = 0.2;
const ACK_WINDOW_CAP: usize = 50;
const STOPCAST_FALLBACK_MS: u64 = 30;
const MAX_STALE_REV_DRIFT: u64 = 64;

#[derive(Debug, Clone)]
struct ResolvedKey {
    key: String,
    modifiers: Vec<KeyModifier>,
    display: String,
    has_stopcasting: bool,
}

#[derive(Debug, Clone)]
struct AckBaseline {
    cast_seq: u64,
    gcd_rem_sec: f64,
    cd_rem_sec: Option<f64>,
    cd_charges: Option<i64>,
    buff_present: bool,
    buff_stacks: Option<i64>,
    buff_rem_sec: Option<f64>,
}

#[derive(Debug, Clone)]
struct ActiveIntent {
    client_id: u64,
    intent: CastIntent,
    effective_timing: FireTiming,
    sqw_fallback: bool,
    resolved: ResolvedKey,
    #[allow(dead_code)]
    submitted_at: Instant,
    submitted_at_ns: u64,
    deadline: Instant,
    scheduled_fire_at: Instant,
    scheduled_fire_at_ns: Option<u64>,
    pressed_at: Option<Instant>,
    pressed_at_ns: Option<u64>,
    last_press_sent_at: Option<Instant>,
    wait_ms_at_press: u64,
    retries_used: u8,
    baseline: Option<AckBaseline>,
}

#[derive(Debug, Clone)]
struct PendingNext {
    client_id: u64,
    intent: CastIntent,
    #[allow(dead_code)]
    submitted_at: Instant,
    submitted_at_ns: u64,
}

#[derive(Debug, Clone)]
enum EngineState {
    Idle,
    Scheduled(ActiveIntent),
    PressingStopCast {
        active: ActiveIntent,
        local_req_id: u64,
    },
    AwaitingStopCast {
        active: ActiveIntent,
        sent_at: Instant,
    },
    Pressing {
        active: ActiveIntent,
        local_req_id: u64,
    },
    AwaitingAck {
        active: ActiveIntent,
    },
}

/// Real-time in-process combat dispatcher owned by `WowDomainsExtension`.
#[derive(Debug)]
pub struct CombatDispatcher {
    policy: DispatchPolicy,
    actionbars: Vec<ActionBarSlotEntry>,
    state: EngineState,
    next_pending: Option<PendingNext>,

    // Shadow-clock anchors updated on every relevant DomainStore mutation
    casting_updated_at: Option<Instant>,
    cooldowns_updated_at: Option<Instant>,
    player_cast_seq: u64,
    last_player_cast_kind: String,
    last_player_cast_spell_id: i64,
    last_player_cast_spell_name: String,

    // Live Layer 1 safety signals (chat/command box open, foreground focus)
    chat_or_cmd_open: bool,
    foreground_ok: bool,
    foreground_known: bool,

    // Sliding-window OS key rate limiter (1s window)
    recent_presses: VecDeque<Instant>,

    // EWMA latency & telemetry
    ewma_latency_ms: f32,
    ack_samples_ms: VecDeque<f32>,
    sqw_total: u64,
    sqw_hits: u64,
    total_submitted: u64,
    total_confirmed: u64,
    total_rejected: u64,
    total_aborted: u64,
}

impl Default for CombatDispatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl CombatDispatcher {
    pub fn new() -> Self {
        Self {
            policy: DispatchPolicy::default(),
            actionbars: Vec::new(),
            state: EngineState::Idle,
            next_pending: None,
            casting_updated_at: None,
            cooldowns_updated_at: None,
            player_cast_seq: 0,
            last_player_cast_kind: String::new(),
            last_player_cast_spell_id: 0,
            last_player_cast_spell_name: String::new(),
            chat_or_cmd_open: false,
            foreground_ok: true,
            foreground_known: false,
            recent_presses: VecDeque::with_capacity(16),
            ewma_latency_ms: EWMA_INIT_MS,
            ack_samples_ms: VecDeque::with_capacity(ACK_WINDOW_CAP),
            sqw_total: 0,
            sqw_hits: 0,
            total_submitted: 0,
            total_confirmed: 0,
            total_rejected: 0,
            total_aborted: 0,
        }
    }

    pub fn policy(&self) -> &DispatchPolicy {
        &self.policy
    }

    pub fn configure(
        &mut self,
        mut policy: DispatchPolicy,
        actionbars: Option<Vec<ActionBarSlotEntry>>,
    ) {
        policy.max_keys_per_sec = policy.max_keys_per_sec.clamp(1, 10);
        if policy.min_lead_ms > policy.max_lead_ms {
            policy.max_lead_ms = policy.min_lead_ms;
        }
        self.policy = policy;
        if let Some(slots) = actionbars {
            self.actionbars = slots;
        }
    }

    pub fn set_actionbars(&mut self, slots: Vec<ActionBarSlotEntry>) {
        self.actionbars = slots;
    }

    /// Parse `slots` from a `character.actionbars` `actionbars.snapshot` JSON response.
    pub fn update_actionbars_from_json(&mut self, data: &Value) {
        let Some(slots_val) = data.get("slots") else {
            return;
        };
        if let Ok(slots) = serde_json::from_value::<Vec<ActionBarSlotEntry>>(slots_val.clone()) {
            debug!(count = slots.len(), "synced actionbars into CombatDispatcher");
            self.actionbars = slots;
        }
    }

    pub fn status(&self) -> DispatcherStatus {
        let (state_name, active_intent_id) = match &self.state {
            EngineState::Idle => ("idle", None),
            EngineState::Scheduled(a) => ("scheduled", Some(a.intent.intent_id)),
            EngineState::PressingStopCast { active, .. }
            | EngineState::AwaitingStopCast { active, .. }
            | EngineState::Pressing { active, .. } => ("pressing", Some(active.intent.intent_id)),
            EngineState::AwaitingAck { active } => ("awaiting_ack", Some(active.intent.intent_id)),
        };

        let (p50, p95) = compute_percentiles(&self.ack_samples_ms);
        let queue_hit_rate = if self.sqw_total > 0 {
            self.sqw_hits as f32 / self.sqw_total as f32
        } else {
            0.0
        };

        DispatcherStatus {
            state: state_name.to_string(),
            active_intent_id,
            pending_next_intent_id: self.next_pending.as_ref().map(|p| p.intent.intent_id),
            ewma_latency_ms: self.ewma_latency_ms,
            p50_ack_ms: p50,
            p95_ack_ms: p95,
            queue_hit_rate,
            total_submitted: self.total_submitted,
            total_confirmed: self.total_confirmed,
            total_rejected: self.total_rejected,
            total_aborted: self.total_aborted,
            actionbar_slots_cached: self.actionbars.len(),
            policy: self.policy.clone(),
        }
    }

    pub fn is_local_press_req(&self, local_req_id: u64) -> bool {
        matches!(
            &self.state,
            EngineState::Pressing {
                local_req_id: id,
                ..
            } | EngineState::PressingStopCast {
                local_req_id: id,
                ..
            } if *id == local_req_id
        )
    }

    /// Submit a new [`CastIntent`] from `client_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn submit(
        &mut self,
        client_id: u64,
        intent: CastIntent,
        store: &DomainStore,
        now: Instant,
        uplink_mode: UplinkMode,
        has_interactive_lease: bool,
        write_arbiter_busy: bool,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) -> CombatDispatchAck {
        self.total_submitted = self.total_submitted.saturating_add(1);
        let submitted_at_ns = now_unix_ns();
        let intent_id = intent.intent_id;

        // Guardrail 1: Explicit Interactive lease required (never silent auto_interactive).
        if !has_interactive_lease || uplink_mode != UplinkMode::Interactive {
            let reason = if !has_interactive_lease {
                "INTERACTIVE_LEASE_REQUIRED"
            } else {
                "UPLINK_READONLY"
            };
            return self.reject_immediately(
                client_id,
                &intent,
                submitted_at_ns,
                DispatchOutcome::RejectedGuardrail,
                reason,
                actions,
            );
        }

        // Guardrail 2: Live chat box / window focus safety check.
        if self.chat_or_cmd_open {
            self.total_aborted = self.total_aborted.saturating_add(1);
            return self.reject_immediately(
                client_id,
                &intent,
                submitted_at_ns,
                DispatchOutcome::AbortedSafety,
                "CHAT_BOX_OPEN",
                actions,
            );
        }
        if self.foreground_known && !self.foreground_ok {
            self.total_aborted = self.total_aborted.saturating_add(1);
            return self.reject_immediately(
                client_id,
                &intent,
                submitted_at_ns,
                DispatchOutcome::AbortedSafety,
                "WINDOW_NOT_FOREGROUND",
                actions,
            );
        }

        // Structural validation: follow_up supports at most 1 level (off-GCD + main cast).
        if intent
            .follow_up
            .as_ref()
            .and_then(|f| f.follow_up.as_ref())
            .is_some()
        {
            return self.reject_immediately(
                client_id,
                &intent,
                submitted_at_ns,
                DispatchOutcome::RejectedGuardrail,
                "FOLLOW_UP_DEPTH_EXCEEDED",
                actions,
            );
        }

        // WriteArbiter slow-write mutual exclusion.
        if write_arbiter_busy {
            return self.reject_immediately(
                client_id,
                &intent,
                submitted_at_ns,
                DispatchOutcome::BusyWriteLock,
                "WriteArbiter active on /wb9 call",
                actions,
            );
        }

        // Guardrail 5: Stale state_rev rejection.
        if let Some(expected_rev) = intent.expected_state_rev {
            let cur_rev = store.rev();
            if expected_rev > cur_rev.saturating_add(1)
                || cur_rev.saturating_sub(expected_rev) > MAX_STALE_REV_DRIFT
            {
                return self.reject_immediately(
                    client_id,
                    &intent,
                    submitted_at_ns,
                    DispatchOutcome::RejectedStaleRev,
                    &format!("stale expected_state_rev={expected_rev} vs store_rev={cur_rev}"),
                    actions,
                );
            }
        }

        // Guardrail 4: Target & player vitals check.
        if let Err(reason) = self.check_vitals_guardrails(store) {
            return self.reject_immediately(
                client_id,
                &intent,
                submitted_at_ns,
                DispatchOutcome::RejectedGuardrail,
                &reason,
                actions,
            );
        }

        // Key resolution check (fail fast on missing/unallowlisted binding).
        let prefer_stopcasting = intent.timing == FireTiming::InterruptAndCast;
        let resolved = match self.resolve_target(&intent.target, prefer_stopcasting, intent.hold_ms) {
            Ok(r) => r,
            Err(reason) => {
                return self.reject_immediately(
                    client_id,
                    &intent,
                    submitted_at_ns,
                    DispatchOutcome::RejectedNoBinding,
                    &reason,
                    actions,
                );
            }
        };

        // For InterruptAndCast Path B (no /stopcasting macro), verify stopcasting_key exists.
        if intent.timing == FireTiming::InterruptAndCast && !resolved.has_stopcasting {
            let need_stop_key = store
                .casting
                .as_ref()
                .is_some_and(|c| c.casting || c.channeling);
            if need_stop_key {
                if let Some(ref stop_spec) = self.policy.stopcasting_key {
                    if let Err(err) = validate_key_spec(stop_spec, intent.hold_ms) {
                        return self.reject_immediately(
                            client_id,
                            &intent,
                            submitted_at_ns,
                            DispatchOutcome::RejectedNoBinding,
                            &format!("invalid stopcasting_key: {err}"),
                            actions,
                        );
                    }
                } else {
                    return self.reject_immediately(
                        client_id,
                        &intent,
                        submitted_at_ns,
                        DispatchOutcome::RejectedNoBinding,
                        "InterruptAndCast requires a /stopcasting macro or policy.stopcasting_key",
                        actions,
                    );
                }
            }
        }

        // Handle in-flight lock vs scheduled preemption.
        match &self.state {
            EngineState::Pressing { active, .. }
            | EngineState::PressingStopCast { active, .. }
            | EngineState::AwaitingStopCast { active, .. }
            | EngineState::AwaitingAck { active } => {
                // Anti-double-tap: deduplicate identical intent ID or identical target already in-flight.
                if active.intent.intent_id == intent.intent_id
                    || active.intent.target == intent.target
                {
                    return CombatDispatchAck {
                        ok: true,
                        accepted: false,
                        intent_id: Some(intent_id),
                        detail: Some("in-flight lock active for same target".to_string()),
                        receipt: None,
                    };
                }
                // Buffer latest high-priority intent in single-slot `next_pending`.
                if let Some(old) = self.next_pending.replace(PendingNext {
                    client_id,
                    intent,
                    submitted_at: now,
                    submitted_at_ns,
                }) {
                    self.emit_receipt(
                        old.client_id,
                        DispatchReceipt {
                            intent_id: old.intent.intent_id,
                            trace_tag: old.intent.trace_tag,
                            outcome: DispatchOutcome::Preempted,
                            detail: Some("replaced in pending slot by newer intent".to_string()),
                            submitted_at_ns: old.submitted_at_ns,
                            estimated_latency_ms: self.ewma_latency_ms,
                            ..DispatchReceipt::default()
                        },
                        store.rev(),
                        actions,
                    );
                }
                return CombatDispatchAck {
                    ok: true,
                    accepted: true,
                    intent_id: Some(intent_id),
                    detail: Some("queued as next_pending behind in-flight intent".to_string()),
                    receipt: None,
                };
            }
            EngineState::Scheduled(existing) => {
                if !intent.preempt_pending {
                    return CombatDispatchAck {
                        ok: true,
                        accepted: false,
                        intent_id: Some(intent_id),
                        detail: Some(format!(
                            "intent {} already scheduled and preempt_pending=false",
                            existing.intent.intent_id
                        )),
                        receipt: None,
                    };
                }
                let prev = match std::mem::replace(&mut self.state, EngineState::Idle) {
                    EngineState::Scheduled(a) => a,
                    _ => unreachable!(),
                };
                self.emit_receipt(
                    prev.client_id,
                    DispatchReceipt {
                        intent_id: prev.intent.intent_id,
                        trace_tag: prev.intent.trace_tag,
                        outcome: DispatchOutcome::Preempted,
                        detail: Some(format!("preempted by intent {intent_id}")),
                        resolved_key: Some(prev.resolved.display),
                        submitted_at_ns: prev.submitted_at_ns,
                        scheduled_fire_at_ns: prev.scheduled_fire_at_ns,
                        estimated_latency_ms: self.ewma_latency_ms,
                        retries_used: prev.retries_used,
                        ..DispatchReceipt::default()
                    },
                    store.rev(),
                    actions,
                );
            }
            EngineState::Idle => {}
        }

        // Schedule the new intent and immediately poll if it is due right now.
        match self.install_scheduled(
            client_id,
            intent,
            resolved,
            now,
            now,
            submitted_at_ns,
            store,
            actions,
        ) {
            Ok(()) => {
                self.poll_state(
                    store,
                    now,
                    uplink_mode,
                    write_arbiter_busy,
                    alloc_req_id,
                    actions,
                );
                CombatDispatchAck {
                    ok: true,
                    accepted: true,
                    intent_id: Some(intent_id),
                    detail: None,
                    receipt: None,
                }
            }
            Err(receipt) => CombatDispatchAck {
                ok: false,
                accepted: false,
                intent_id: Some(intent_id),
                detail: receipt.detail.clone(),
                receipt: Some(receipt),
            },
        }
    }

    /// Cancel a specific scheduled or pending intent by `intent_id`.
    pub fn cancel(
        &mut self,
        client_id: u64,
        intent_id: u64,
        store_rev: u64,
        actions: &mut Vec<ExtensionAction>,
    ) -> CombatDispatchAck {
        if let Some(pending) = &self.next_pending {
            if pending.intent.intent_id == intent_id && pending.client_id == client_id {
                let removed = self.next_pending.take().unwrap();
                let receipt = DispatchReceipt {
                    intent_id: removed.intent.intent_id,
                    trace_tag: removed.intent.trace_tag,
                    outcome: DispatchOutcome::Canceled,
                    detail: Some("canceled by client".to_string()),
                    submitted_at_ns: removed.submitted_at_ns,
                    estimated_latency_ms: self.ewma_latency_ms,
                    ..DispatchReceipt::default()
                };
                self.emit_receipt(client_id, receipt.clone(), store_rev, actions);
                return CombatDispatchAck {
                    ok: true,
                    accepted: true,
                    intent_id: Some(intent_id),
                    detail: Some("canceled pending intent".to_string()),
                    receipt: Some(receipt),
                };
            }
        }

        if let EngineState::Scheduled(active) = &self.state {
            if active.intent.intent_id == intent_id && active.client_id == client_id {
                let removed = match std::mem::replace(&mut self.state, EngineState::Idle) {
                    EngineState::Scheduled(a) => a,
                    _ => unreachable!(),
                };
                let receipt = DispatchReceipt {
                    intent_id: removed.intent.intent_id,
                    trace_tag: removed.intent.trace_tag,
                    outcome: DispatchOutcome::Canceled,
                    detail: Some("canceled by client".to_string()),
                    resolved_key: Some(removed.resolved.display),
                    submitted_at_ns: removed.submitted_at_ns,
                    scheduled_fire_at_ns: removed.scheduled_fire_at_ns,
                    estimated_latency_ms: self.ewma_latency_ms,
                    ..DispatchReceipt::default()
                };
                self.emit_receipt(client_id, receipt.clone(), store_rev, actions);
                return CombatDispatchAck {
                    ok: true,
                    accepted: true,
                    intent_id: Some(intent_id),
                    detail: Some("canceled scheduled intent".to_string()),
                    receipt: Some(receipt),
                };
            }
        }

        CombatDispatchAck {
            ok: true,
            accepted: false,
            intent_id: Some(intent_id),
            detail: Some("intent not found or already in-flight".to_string()),
            receipt: None,
        }
    }

    /// Immediately abort active and pending intents (safety stop, kill switch, ReadOnly, `/reload`).
    pub fn abort_all(
        &mut self,
        outcome: DispatchOutcome,
        reason: &str,
        store_rev: u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if let Some(pending) = self.next_pending.take() {
            if outcome == DispatchOutcome::AbortedSafety {
                self.total_aborted = self.total_aborted.saturating_add(1);
            }
            self.emit_receipt(
                pending.client_id,
                DispatchReceipt {
                    intent_id: pending.intent.intent_id,
                    trace_tag: pending.intent.trace_tag,
                    outcome,
                    detail: Some(reason.to_string()),
                    submitted_at_ns: pending.submitted_at_ns,
                    estimated_latency_ms: self.ewma_latency_ms,
                    ..DispatchReceipt::default()
                },
                store_rev,
                actions,
            );
        }

        let prev = std::mem::replace(&mut self.state, EngineState::Idle);
        let maybe_active = match prev {
            EngineState::Idle => None,
            EngineState::Scheduled(a)
            | EngineState::PressingStopCast { active: a, .. }
            | EngineState::AwaitingStopCast { active: a, .. }
            | EngineState::Pressing { active: a, .. }
            | EngineState::AwaitingAck { active: a } => Some(a),
        };
        if let Some(active) = maybe_active {
            if outcome == DispatchOutcome::AbortedSafety {
                self.total_aborted = self.total_aborted.saturating_add(1);
            }
            self.emit_receipt(
                active.client_id,
                DispatchReceipt {
                    intent_id: active.intent.intent_id,
                    trace_tag: active.intent.trace_tag,
                    outcome,
                    detail: Some(reason.to_string()),
                    resolved_key: Some(active.resolved.display),
                    submitted_at_ns: active.submitted_at_ns,
                    scheduled_fire_at_ns: active.scheduled_fire_at_ns,
                    pressed_at_ns: active.pressed_at_ns,
                    estimated_latency_ms: self.ewma_latency_ms,
                    retries_used: active.retries_used,
                    ..DispatchReceipt::default()
                },
                store_rev,
                actions,
            );
        }
    }

    /// Abort all active/pending intents belonging to a specific client (e.g. `abort_all` or lease release).
    pub fn abort_client(
        &mut self,
        client_id: u64,
        outcome: DispatchOutcome,
        reason: &str,
        store_rev: u64,
        actions: &mut Vec<ExtensionAction>,
    ) -> usize {
        let mut aborted = 0usize;
        if self
            .next_pending
            .as_ref()
            .is_some_and(|p| p.client_id == client_id)
        {
            let pending = self.next_pending.take().unwrap();
            aborted += 1;
            if outcome == DispatchOutcome::AbortedSafety {
                self.total_aborted = self.total_aborted.saturating_add(1);
            }
            self.emit_receipt(
                pending.client_id,
                DispatchReceipt {
                    intent_id: pending.intent.intent_id,
                    trace_tag: pending.intent.trace_tag,
                    outcome,
                    detail: Some(reason.to_string()),
                    submitted_at_ns: pending.submitted_at_ns,
                    estimated_latency_ms: self.ewma_latency_ms,
                    ..DispatchReceipt::default()
                },
                store_rev,
                actions,
            );
        }

        let owned = match &self.state {
            EngineState::Idle => false,
            EngineState::Scheduled(a)
            | EngineState::PressingStopCast { active: a, .. }
            | EngineState::AwaitingStopCast { active: a, .. }
            | EngineState::Pressing { active: a, .. }
            | EngineState::AwaitingAck { active: a } => a.client_id == client_id,
        };
        if owned {
            let prev = std::mem::replace(&mut self.state, EngineState::Idle);
            let active = match prev {
                EngineState::Scheduled(a)
                | EngineState::PressingStopCast { active: a, .. }
                | EngineState::AwaitingStopCast { active: a, .. }
                | EngineState::Pressing { active: a, .. }
                | EngineState::AwaitingAck { active: a } => a,
                EngineState::Idle => unreachable!(),
            };
            aborted += 1;
            if outcome == DispatchOutcome::AbortedSafety {
                self.total_aborted = self.total_aborted.saturating_add(1);
            }
            self.emit_receipt(
                active.client_id,
                DispatchReceipt {
                    intent_id: active.intent.intent_id,
                    trace_tag: active.intent.trace_tag,
                    outcome,
                    detail: Some(reason.to_string()),
                    resolved_key: Some(active.resolved.display),
                    submitted_at_ns: active.submitted_at_ns,
                    scheduled_fire_at_ns: active.scheduled_fire_at_ns,
                    pressed_at_ns: active.pressed_at_ns,
                    estimated_latency_ms: self.ewma_latency_ms,
                    retries_used: active.retries_used,
                    ..DispatchReceipt::default()
                },
                store_rev,
                actions,
            );
        }
        aborted
    }

    /// Observe live Layer 1 safety signals (chat/command box open, foreground focus loss).
    pub fn on_safety_signal(
        &mut self,
        chat_or_cmd_open: Option<bool>,
        foreground_ok: Option<bool>,
        store_rev: u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if let Some(open) = chat_or_cmd_open {
            self.chat_or_cmd_open = open;
            if open {
                self.abort_all(
                    DispatchOutcome::AbortedSafety,
                    "CHAT_BOX_OPEN",
                    store_rev,
                    actions,
                );
            }
        }
        if let Some(fg) = foreground_ok {
            self.foreground_known = true;
            self.foreground_ok = fg;
            if !fg {
                self.abort_all(
                    DispatchOutcome::AbortedSafety,
                    "WINDOW_NOT_FOREGROUND",
                    store_rev,
                    actions,
                );
            }
        }
    }

    /// Clean up any intents owned by a disconnected external client.
    pub fn on_client_disconnected(
        &mut self,
        client_id: u64,
        store_rev: u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if self
            .next_pending
            .as_ref()
            .is_some_and(|p| p.client_id == client_id)
        {
            self.next_pending = None;
            self.total_aborted = self.total_aborted.saturating_add(1);
        }
        let owned = match &self.state {
            EngineState::Idle => false,
            EngineState::Scheduled(a)
            | EngineState::PressingStopCast { active: a, .. }
            | EngineState::AwaitingStopCast { active: a, .. }
            | EngineState::Pressing { active: a, .. }
            | EngineState::AwaitingAck { active: a } => a.client_id == client_id,
        };
        if owned {
            // Client is already disconnected, so clear state cleanly without pushing dead ExtEvents.
            self.state = EngineState::Idle;
            self.total_aborted = self.total_aborted.saturating_add(1);
            let _ = (store_rev, actions);
        }
    }

    /// Called whenever `DomainStore` updates from `StateFrame` / `GlyphSnapshot` / `GlyphDelta`.
    #[allow(clippy::too_many_arguments)]
    pub fn on_store_updated(
        &mut self,
        store: &DomainStore,
        delta: StoreDelta,
        now: Instant,
        uplink_mode: UplinkMode,
        write_arbiter_busy: bool,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if delta.changed.contains(CapMask::COMBAT_CASTING) {
            self.casting_updated_at = Some(now);
        }
        if delta.changed.contains(CapMask::COMBAT_COOLDOWNS) {
            self.cooldowns_updated_at = Some(now);
        }

        // Dynamic recompute of `t_fire` if Scheduled and casting/cooldowns changed (e.g. haste or pushback)
        if delta
            .changed
            .intersects(CapMask::COMBAT_CASTING.union(CapMask::COMBAT_COOLDOWNS))
        {
            self.recompute_scheduled_fire_time(store, now, actions);
        }

        // Check ACK if AwaitingAck
        self.check_ack_from_store(store, now, uplink_mode, write_arbiter_busy, alloc_req_id, actions);

        // Poll due timers
        self.poll_state(
            store,
            now,
            uplink_mode,
            write_arbiter_busy,
            alloc_req_id,
            actions,
        );
    }

    /// Called zero-copy whenever a `domain.combat` `"cast"` event arrives.
    #[allow(clippy::too_many_arguments)]
    pub fn on_cast_event(
        &mut self,
        ev: &CastEvent,
        store: &DomainStore,
        now: Instant,
        uplink_mode: UplinkMode,
        write_arbiter_busy: bool,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if ev.unit != "player" {
            return;
        }
        self.player_cast_seq = self.player_cast_seq.saturating_add(1);
        self.last_player_cast_kind = ev.kind.clone();
        self.last_player_cast_spell_id = ev.spell_id;
        self.last_player_cast_spell_name = ev.spell_name.clone();

        // If awaiting stopcast confirmation (Path B), fire target spell immediately on interrupt/channel_stop!
        if matches!(ev.kind.as_str(), "interrupted" | "channel_stop" | "stop") {
            if matches!(&self.state, EngineState::AwaitingStopCast { .. }) {
                let active = match std::mem::replace(&mut self.state, EngineState::Idle) {
                    EngineState::AwaitingStopCast { active, .. } => active,
                    _ => unreachable!(),
                };
                self.dispatch_main_key(
                    active,
                    store,
                    now,
                    uplink_mode,
                    write_arbiter_busy,
                    alloc_req_id,
                    actions,
                );
                return;
            }
        }

        self.check_ack_from_store(store, now, uplink_mode, write_arbiter_busy, alloc_req_id, actions);
    }

    /// Called when `wb-daemon` returns `ServerMsg::PressKeyResult` for one of our `LocalPressKey` actions.
    #[allow(clippy::too_many_arguments)]
    pub fn on_press_key_result(
        &mut self,
        local_req_id: u64,
        status: ResponseStatus,
        error: Option<String>,
        store: &DomainStore,
        now: Instant,
        uplink_mode: UplinkMode,
        write_arbiter_busy: bool,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) -> bool {
        if !self.is_local_press_req(local_req_id) {
            return false;
        }

        let prev = std::mem::replace(&mut self.state, EngineState::Idle);
        match prev {
            EngineState::PressingStopCast { active, .. } => {
                if status == ResponseStatus::Ok {
                    self.state = EngineState::AwaitingStopCast {
                        active,
                        sent_at: now,
                    };
                } else {
                    self.handle_press_failure(active, status, error, store, now, uplink_mode, write_arbiter_busy, alloc_req_id, actions);
                }
            }
            EngineState::Pressing { mut active, .. } => {
                if status == ResponseStatus::Ok {
                    if matches!(active.intent.ack, AckExpectation::KeySentOnly) {
                        self.total_confirmed = self.total_confirmed.saturating_add(1);
                        let ack_at_ns = now_unix_ns();
                        self.emit_receipt(
                            active.client_id,
                            DispatchReceipt {
                                intent_id: active.intent.intent_id,
                                trace_tag: active.intent.trace_tag.clone(),
                                outcome: DispatchOutcome::KeySent,
                                detail: None,
                                resolved_key: Some(active.resolved.display.clone()),
                                ack_source: Some("key_sent".to_string()),
                                submitted_at_ns: active.submitted_at_ns,
                                scheduled_fire_at_ns: active.scheduled_fire_at_ns,
                                pressed_at_ns: active.pressed_at_ns,
                                ack_at_ns: Some(ack_at_ns),
                                estimated_latency_ms: self.ewma_latency_ms,
                                retries_used: active.retries_used,
                            },
                            store.rev(),
                            actions,
                        );
                        self.advance_after_confirm(
                            active,
                            store,
                            now,
                            uplink_mode,
                            write_arbiter_busy,
                            alloc_req_id,
                            actions,
                        );
                    } else {
                        active.last_press_sent_at = Some(now);
                        self.state = EngineState::AwaitingAck { active };
                        // Check immediately in case state already transitioned during press RTT
                        self.check_ack_from_store(
                            store,
                            now,
                            uplink_mode,
                            write_arbiter_busy,
                            alloc_req_id,
                            actions,
                        );
                    }
                } else {
                    self.handle_press_failure(active, status, error, store, now, uplink_mode, write_arbiter_busy, alloc_req_id, actions);
                }
            }
            other => {
                self.state = other;
            }
        }
        true
    }

    /// Periodic high-precision tick driven by `wb-daemon`'s capture loop (`on_tick`).
    #[allow(clippy::too_many_arguments)]
    pub fn on_tick(
        &mut self,
        store: &DomainStore,
        now: Instant,
        uplink_mode: UplinkMode,
        write_arbiter_busy: bool,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        self.poll_state(
            store,
            now,
            uplink_mode,
            write_arbiter_busy,
            alloc_req_id,
            actions,
        );
    }

    // -------------------------------------------------------------------------
    // Internal scheduling, guardrails, key resolution, and ACK matching
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn handle_press_failure(
        &mut self,
        active: ActiveIntent,
        status: ResponseStatus,
        error: Option<String>,
        store: &DomainStore,
        now: Instant,
        uplink_mode: UplinkMode,
        write_arbiter_busy: bool,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        let outcome = match status {
            ResponseStatus::Expired => DispatchOutcome::Expired,
            _ => {
                self.total_aborted = self.total_aborted.saturating_add(1);
                DispatchOutcome::AbortedSafety
            }
        };
        self.emit_receipt(
            active.client_id,
            DispatchReceipt {
                intent_id: active.intent.intent_id,
                trace_tag: active.intent.trace_tag,
                outcome,
                detail: error.or_else(|| Some(format!("PressKeyResult::{status:?}"))),
                resolved_key: Some(active.resolved.display),
                submitted_at_ns: active.submitted_at_ns,
                scheduled_fire_at_ns: active.scheduled_fire_at_ns,
                pressed_at_ns: active.pressed_at_ns,
                estimated_latency_ms: self.ewma_latency_ms,
                retries_used: active.retries_used,
                ..DispatchReceipt::default()
            },
            store.rev(),
            actions,
        );
        if outcome != DispatchOutcome::AbortedSafety {
            self.promote_next_pending(store, now, uplink_mode, write_arbiter_busy, alloc_req_id, actions);
        } else {
            // Safety abort (F10 / focus loss / chat box open): drop pending slot too!
            self.abort_all(
                DispatchOutcome::AbortedSafety,
                "safety gate rejected key press",
                store.rev(),
                actions,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn poll_state(
        &mut self,
        store: &DomainStore,
        now: Instant,
        uplink_mode: UplinkMode,
        write_arbiter_busy: bool,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if uplink_mode != UplinkMode::Interactive {
            if !matches!(self.state, EngineState::Idle) || self.next_pending.is_some() {
                self.abort_all(
                    DispatchOutcome::AbortedSafety,
                    "uplink reverted to ReadOnly",
                    store.rev(),
                    actions,
                );
            }
            return;
        }

        if self.chat_or_cmd_open {
            if !matches!(self.state, EngineState::Idle) || self.next_pending.is_some() {
                self.abort_all(
                    DispatchOutcome::AbortedSafety,
                    "CHAT_BOX_OPEN",
                    store.rev(),
                    actions,
                );
            }
            return;
        }
        if self.foreground_known && !self.foreground_ok {
            if !matches!(self.state, EngineState::Idle) || self.next_pending.is_some() {
                self.abort_all(
                    DispatchOutcome::AbortedSafety,
                    "WINDOW_NOT_FOREGROUND",
                    store.rev(),
                    actions,
                );
            }
            return;
        }

        // 1. Check Scheduled due / expiry
        if let EngineState::Scheduled(active) = &self.state {
            if now >= active.deadline {
                let expired = match std::mem::replace(&mut self.state, EngineState::Idle) {
                    EngineState::Scheduled(a) => a,
                    _ => unreachable!(),
                };
                self.emit_receipt(
                    expired.client_id,
                    DispatchReceipt {
                        intent_id: expired.intent.intent_id,
                        trace_tag: expired.intent.trace_tag,
                        outcome: DispatchOutcome::Expired,
                        detail: Some("intent TTL expired before firing".to_string()),
                        resolved_key: Some(expired.resolved.display),
                        submitted_at_ns: expired.submitted_at_ns,
                        scheduled_fire_at_ns: expired.scheduled_fire_at_ns,
                        estimated_latency_ms: self.ewma_latency_ms,
                        retries_used: expired.retries_used,
                        ..DispatchReceipt::default()
                    },
                    store.rev(),
                    actions,
                );
                self.promote_next_pending(store, now, uplink_mode, write_arbiter_busy, alloc_req_id, actions);
                return;
            }

            // If target dies / disappears while queued in SQW, drop the stale intent immediately
            // rather than firing it at a newly-tabbed target or waiting until fire time.
            if let Err(reason) = self.check_vitals_guardrails(store) {
                self.abort_all(
                    DispatchOutcome::Canceled,
                    &format!("target_guardrail_lost:{reason}"),
                    store.rev(),
                    actions,
                );
                return;
            }

            if now >= active.scheduled_fire_at {
                // Optical completeness hold (Guardrail 3): wait for complete frame until TTL expires.
                if self.policy.require_glyph_complete && !is_optical_complete(store) {
                    return;
                }

                let mut active = match std::mem::replace(&mut self.state, EngineState::Idle) {
                    EngineState::Scheduled(a) => a,
                    _ => unreachable!(),
                };

                // Re-verify vitals guardrails in the exact firing millisecond.
                if let Err(reason) = self.check_vitals_guardrails(store) {
                    self.total_rejected = self.total_rejected.saturating_add(1);
                    self.emit_receipt(
                        active.client_id,
                        DispatchReceipt {
                            intent_id: active.intent.intent_id,
                            trace_tag: active.intent.trace_tag,
                            outcome: DispatchOutcome::RejectedGuardrail,
                            detail: Some(reason),
                            resolved_key: Some(active.resolved.display),
                            submitted_at_ns: active.submitted_at_ns,
                            scheduled_fire_at_ns: active.scheduled_fire_at_ns,
                            estimated_latency_ms: self.ewma_latency_ms,
                            ..DispatchReceipt::default()
                        },
                        store.rev(),
                        actions,
                    );
                    self.promote_next_pending(store, now, uplink_mode, write_arbiter_busy, alloc_req_id, actions);
                    return;
                }

                // Re-verify CancelGuard in the exact firing millisecond for InterruptAndCast!
                if active.effective_timing == FireTiming::InterruptAndCast {
                    match self.evaluate_cancel_guard(&active.intent, store, now) {
                        CancelVerdict::Proceed => {}
                        CancelVerdict::FallbackToSqw => {
                            active.effective_timing = FireTiming::SpellQueueWindow;
                            active.sqw_fallback = true;
                            let (fire_at, wait_ms) =
                                self.compute_sqw_fire_time(&active.intent.target, store, now);
                            active.scheduled_fire_at = fire_at;
                            active.scheduled_fire_at_ns = Some(instant_to_unix_ns(now, fire_at));
                            active.wait_ms_at_press = wait_ms;
                            if fire_at > now {
                                self.state = EngineState::Scheduled(active);
                                return;
                            }
                        }
                        CancelVerdict::Reject(reason) => {
                            self.total_rejected = self.total_rejected.saturating_add(1);
                            self.emit_receipt(
                                active.client_id,
                                DispatchReceipt {
                                    intent_id: active.intent.intent_id,
                                    trace_tag: active.intent.trace_tag,
                                    outcome: DispatchOutcome::RejectedGuardrail,
                                    detail: Some(reason),
                                    resolved_key: Some(active.resolved.display),
                                    submitted_at_ns: active.submitted_at_ns,
                                    scheduled_fire_at_ns: active.scheduled_fire_at_ns,
                                    estimated_latency_ms: self.ewma_latency_ms,
                                    ..DispatchReceipt::default()
                                },
                                store.rev(),
                                actions,
                            );
                            self.promote_next_pending(store, now, uplink_mode, write_arbiter_busy, alloc_req_id, actions);
                            return;
                        }
                    }
                }

                // Choose Path A (single atomic /stopcasting macro) vs Path B (two-step stopcasting_key -> target)
                let currently_casting = store
                    .casting
                    .as_ref()
                    .is_some_and(|c| c.casting || c.channeling);
                if active.effective_timing == FireTiming::InterruptAndCast
                    && currently_casting
                    && !active.resolved.has_stopcasting
                {
                    self.dispatch_stopcast_key(
                        active,
                        store,
                        now,
                        write_arbiter_busy,
                        alloc_req_id,
                        actions,
                    );
                } else {
                    self.dispatch_main_key(
                        active,
                        store,
                        now,
                        uplink_mode,
                        write_arbiter_busy,
                        alloc_req_id,
                        actions,
                    );
                }
            }
            return;
        }

        // 2. Check AwaitingStopCast fallback timer (30ms if cast.interrupted hasn't arrived yet)
        if let EngineState::AwaitingStopCast { sent_at, .. } = &self.state {
            if now.saturating_duration_since(*sent_at) >= Duration::from_millis(STOPCAST_FALLBACK_MS)
            {
                let active = match std::mem::replace(&mut self.state, EngineState::Idle) {
                    EngineState::AwaitingStopCast { active, .. } => active,
                    _ => unreachable!(),
                };
                self.dispatch_main_key(
                    active,
                    store,
                    now,
                    uplink_mode,
                    write_arbiter_busy,
                    alloc_req_id,
                    actions,
                );
            }
            return;
        }

        // 3. Check AwaitingAck target guardrails, retry, and timeout
        if let EngineState::AwaitingAck { .. } = &self.state {
            // If target died / disappeared / became non-hostile mid-flight, release AwaitingAck
            // immediately instead of retrying on a dead mob or blocking target switches for 1.4s.
            if let Err(reason) = self.check_vitals_guardrails(store) {
                self.abort_all(
                    DispatchOutcome::Canceled,
                    &format!("target_guardrail_lost:{reason}"),
                    store.rev(),
                    actions,
                );
                return;
            }
        }
        if let EngineState::AwaitingAck { active } = &self.state {
            let retry_interval =
                Duration::from_millis(u64::from(active.intent.retry_interval_ms.max(40)));
            let sqw_grace = if active.retries_used == 0 {
                Duration::from_millis(active.wait_ms_at_press)
            } else {
                Duration::ZERO
            };
            let since_press = active
                .last_press_sent_at
                .map(|t| now.saturating_duration_since(t))
                .unwrap_or_default();

            if since_press >= sqw_grace + retry_interval
                && active.retries_used < active.intent.max_retries
                && now < active.deadline
            {
                let mut active = match std::mem::replace(&mut self.state, EngineState::Idle) {
                    EngineState::AwaitingAck { active } => active,
                    _ => unreachable!(),
                };
                active.retries_used = active.retries_used.saturating_add(1);
                self.dispatch_main_key(
                    active,
                    store,
                    now,
                    uplink_mode,
                    write_arbiter_busy,
                    alloc_req_id,
                    actions,
                );
                return;
            }

            if now >= active.deadline {
                let timed_out = match std::mem::replace(&mut self.state, EngineState::Idle) {
                    EngineState::AwaitingAck { active } => active,
                    _ => unreachable!(),
                };
                self.emit_receipt(
                    timed_out.client_id,
                    DispatchReceipt {
                        intent_id: timed_out.intent.intent_id,
                        trace_tag: timed_out.intent.trace_tag,
                        outcome: DispatchOutcome::RetryExhausted,
                        detail: Some("no in-game ACK observed before TTL".to_string()),
                        resolved_key: Some(timed_out.resolved.display),
                        submitted_at_ns: timed_out.submitted_at_ns,
                        scheduled_fire_at_ns: timed_out.scheduled_fire_at_ns,
                        pressed_at_ns: timed_out.pressed_at_ns,
                        estimated_latency_ms: self.ewma_latency_ms,
                        retries_used: timed_out.retries_used,
                        ..DispatchReceipt::default()
                    },
                    store.rev(),
                    actions,
                );
                self.promote_next_pending(store, now, uplink_mode, write_arbiter_busy, alloc_req_id, actions);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_stopcast_key(
        &mut self,
        active: ActiveIntent,
        store: &DomainStore,
        now: Instant,
        write_arbiter_busy: bool,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if write_arbiter_busy {
            self.emit_receipt(
                active.client_id,
                DispatchReceipt {
                    intent_id: active.intent.intent_id,
                    trace_tag: active.intent.trace_tag,
                    outcome: DispatchOutcome::BusyWriteLock,
                    detail: Some("WriteArbiter active on /wb9 call".to_string()),
                    resolved_key: Some(active.resolved.display),
                    submitted_at_ns: active.submitted_at_ns,
                    estimated_latency_ms: self.ewma_latency_ms,
                    ..DispatchReceipt::default()
                },
                store.rev(),
                actions,
            );
            return;
        }
        if !self.try_consume_rate_token(now) {
            self.total_rejected = self.total_rejected.saturating_add(1);
            self.emit_receipt(
                active.client_id,
                DispatchReceipt {
                    intent_id: active.intent.intent_id,
                    trace_tag: active.intent.trace_tag,
                    outcome: DispatchOutcome::RejectedGuardrail,
                    detail: Some("RATE_LIMIT".to_string()),
                    resolved_key: Some(active.resolved.display),
                    submitted_at_ns: active.submitted_at_ns,
                    estimated_latency_ms: self.ewma_latency_ms,
                    ..DispatchReceipt::default()
                },
                store.rev(),
                actions,
            );
            return;
        }
        let Some(ref stop_spec) = self.policy.stopcasting_key else {
            return;
        };
        let Ok(validated) = validate_key_spec(stop_spec, active.intent.hold_ms) else {
            return;
        };
        let local_req_id = alloc_req_id();
        actions.push(ExtensionAction::LocalPressKey {
            local_req_id,
            key: validated.key,
            modifiers: validated.modifiers,
            hold_ms: active.intent.hold_ms.clamp(1, 500),
            ttl_ms: active
                .deadline
                .saturating_duration_since(now)
                .as_millis()
                .max(100) as u32,
        });
        self.state = EngineState::PressingStopCast {
            active,
            local_req_id,
        };
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_main_key(
        &mut self,
        mut active: ActiveIntent,
        store: &DomainStore,
        now: Instant,
        uplink_mode: UplinkMode,
        write_arbiter_busy: bool,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if uplink_mode != UplinkMode::Interactive {
            self.total_aborted = self.total_aborted.saturating_add(1);
            self.emit_receipt(
                active.client_id,
                DispatchReceipt {
                    intent_id: active.intent.intent_id,
                    trace_tag: active.intent.trace_tag,
                    outcome: DispatchOutcome::AbortedSafety,
                    detail: Some("uplink not Interactive at fire time".to_string()),
                    resolved_key: Some(active.resolved.display),
                    submitted_at_ns: active.submitted_at_ns,
                    estimated_latency_ms: self.ewma_latency_ms,
                    ..DispatchReceipt::default()
                },
                store.rev(),
                actions,
            );
            return;
        }

        if write_arbiter_busy {
            self.emit_receipt(
                active.client_id,
                DispatchReceipt {
                    intent_id: active.intent.intent_id,
                    trace_tag: active.intent.trace_tag,
                    outcome: DispatchOutcome::BusyWriteLock,
                    detail: Some("WriteArbiter active on /wb9 call".to_string()),
                    resolved_key: Some(active.resolved.display),
                    submitted_at_ns: active.submitted_at_ns,
                    estimated_latency_ms: self.ewma_latency_ms,
                    ..DispatchReceipt::default()
                },
                store.rev(),
                actions,
            );
            return;
        }

        if !self.try_consume_rate_token(now) {
            self.total_rejected = self.total_rejected.saturating_add(1);
            self.emit_receipt(
                active.client_id,
                DispatchReceipt {
                    intent_id: active.intent.intent_id,
                    trace_tag: active.intent.trace_tag,
                    outcome: DispatchOutcome::RejectedGuardrail,
                    detail: Some("RATE_LIMIT".to_string()),
                    resolved_key: Some(active.resolved.display),
                    submitted_at_ns: active.submitted_at_ns,
                    estimated_latency_ms: self.ewma_latency_ms,
                    ..DispatchReceipt::default()
                },
                store.rev(),
                actions,
            );
            return;
        }

        // Capture ACK baseline before the first press
        if active.baseline.is_none() {
            active.baseline = Some(self.capture_baseline(&active.intent.ack, store));
        }
        if active.pressed_at.is_none() {
            active.pressed_at = Some(now);
            active.pressed_at_ns = Some(now_unix_ns());
            let is_hardcast_cancel = active.effective_timing == FireTiming::InterruptAndCast
                && !active
                    .intent
                    .cancel_guard
                    .as_ref()
                    .is_some_and(|g| g.is_channel_cancel);
            let cur_wait = if is_hardcast_cancel {
                // Hardcast cancel rolls back GCD immediately; never inherit the interrupted
                // cast's 1500ms remaining time into `sqw_grace` or retries will starve past TTL.
                0
            } else {
                self.compute_sqw_fire_time(&active.intent.target, store, now).1
            };
            active.wait_ms_at_press = cur_wait;
            if active.effective_timing == FireTiming::SpellQueueWindow {
                self.sqw_total = self.sqw_total.saturating_add(1);
                if cur_wait <= u64::from(self.policy.sqw_window_ms) {
                    self.sqw_hits = self.sqw_hits.saturating_add(1);
                }
            }
        }

        let local_req_id = alloc_req_id();
        let remaining_ttl = active
            .deadline
            .saturating_duration_since(now)
            .as_millis()
            .max(100) as u32;
        actions.push(ExtensionAction::LocalPressKey {
            local_req_id,
            key: active.resolved.key.clone(),
            modifiers: active.resolved.modifiers.clone(),
            hold_ms: active.intent.hold_ms.clamp(1, 500),
            ttl_ms: remaining_ttl,
        });
        self.state = EngineState::Pressing {
            active,
            local_req_id,
        };
    }

    #[allow(clippy::too_many_arguments)]
    fn check_ack_from_store(
        &mut self,
        store: &DomainStore,
        now: Instant,
        uplink_mode: UplinkMode,
        write_arbiter_busy: bool,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        // Track lowest GCD observed while awaiting ACK so a hardcast cancel's GCD rollback
        // (e.g. 1.5s -> 0.0s -> 1.5s for the new spell) is cleanly recognized by `gcd_refresh`.
        if let Some(cur_gcd) = store.cooldowns.as_ref().and_then(|c| c.gcd_remaining_sec) {
            if let EngineState::AwaitingAck { active } = &mut self.state {
                if let Some(ref mut baseline) = active.baseline {
                    if cur_gcd < baseline.gcd_rem_sec {
                        baseline.gcd_rem_sec = cur_gcd;
                    }
                }
            }
        }
        let EngineState::AwaitingAck { active } = &self.state else {
            return;
        };
        let Some(ref baseline) = active.baseline else {
            return;
        };
        let Some(mut ack_source) =
            self.match_ack(&active.intent.ack, &active.intent.target, baseline, store)
        else {
            return;
        };
        if active.sqw_fallback {
            ack_source = "sqw_fallback".to_string();
        }

        let confirmed = match std::mem::replace(&mut self.state, EngineState::Idle) {
            EngineState::AwaitingAck { active } => active,
            _ => unreachable!(),
        };

        self.total_confirmed = self.total_confirmed.saturating_add(1);
        let ack_at_ns = now_unix_ns();
        if let Some(pressed_at) = confirmed.pressed_at {
            let raw_ack_ms = now.saturating_duration_since(pressed_at).as_secs_f32() * 1000.0;
            if self.ack_samples_ms.len() >= ACK_WINDOW_CAP {
                self.ack_samples_ms.pop_front();
            }
            self.ack_samples_ms.push_back(raw_ack_ms);

            // EWMA calibration strictly from non-queued immediate presses (wait_ms <= 30ms)
            if confirmed.wait_ms_at_press <= 30 {
                let sample = (raw_ack_ms - f32::from(confirmed.intent.hold_ms))
                    .clamp(EWMA_MIN_MS, EWMA_MAX_MS);
                self.ewma_latency_ms =
                    (1.0 - EWMA_ALPHA) * self.ewma_latency_ms + EWMA_ALPHA * sample;
            }
        }

        self.emit_receipt(
            confirmed.client_id,
            DispatchReceipt {
                intent_id: confirmed.intent.intent_id,
                trace_tag: confirmed.intent.trace_tag.clone(),
                outcome: DispatchOutcome::Confirmed,
                detail: None,
                resolved_key: Some(confirmed.resolved.display.clone()),
                ack_source: Some(ack_source),
                submitted_at_ns: confirmed.submitted_at_ns,
                scheduled_fire_at_ns: confirmed.scheduled_fire_at_ns,
                pressed_at_ns: confirmed.pressed_at_ns,
                ack_at_ns: Some(ack_at_ns),
                estimated_latency_ms: self.ewma_latency_ms,
                retries_used: confirmed.retries_used,
            },
            store.rev(),
            actions,
        );

        self.advance_after_confirm(
            confirmed,
            store,
            now,
            uplink_mode,
            write_arbiter_busy,
            alloc_req_id,
            actions,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn advance_after_confirm(
        &mut self,
        confirmed: ActiveIntent,
        store: &DomainStore,
        now: Instant,
        uplink_mode: UplinkMode,
        write_arbiter_busy: bool,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if let Some(follow_up) = confirmed.intent.follow_up {
            let client_id = confirmed.client_id;
            let fu = *follow_up;
            let fu_ns = now_unix_ns();
            let prefer_sc = fu.timing == FireTiming::InterruptAndCast;
            match self.resolve_target(&fu.target, prefer_sc, fu.hold_ms) {
                Ok(resolved) => {
                    if self
                        .install_scheduled(client_id, fu, resolved, now, now, fu_ns, store, actions)
                        .is_ok()
                    {
                        self.poll_state(
                            store,
                            now,
                            uplink_mode,
                            write_arbiter_busy,
                            alloc_req_id,
                            actions,
                        );
                    }
                }
                Err(reason) => {
                    self.total_rejected = self.total_rejected.saturating_add(1);
                    self.emit_receipt(
                        client_id,
                        DispatchReceipt {
                            intent_id: fu.intent_id,
                            trace_tag: fu.trace_tag,
                            outcome: DispatchOutcome::RejectedNoBinding,
                            detail: Some(reason),
                            submitted_at_ns: fu_ns,
                            estimated_latency_ms: self.ewma_latency_ms,
                            ..DispatchReceipt::default()
                        },
                        store.rev(),
                        actions,
                    );
                }
            }
            return;
        }

        self.promote_next_pending(
            store,
            now,
            uplink_mode,
            write_arbiter_busy,
            alloc_req_id,
            actions,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn promote_next_pending(
        &mut self,
        store: &DomainStore,
        now: Instant,
        uplink_mode: UplinkMode,
        write_arbiter_busy: bool,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if !matches!(self.state, EngineState::Idle) {
            return;
        }
        let Some(pending) = self.next_pending.take() else {
            return;
        };
        let deadline = pending.submitted_at
            + Duration::from_millis(u64::from(pending.intent.ttl_ms.max(100)));
        if now >= deadline {
            self.emit_receipt(
                pending.client_id,
                DispatchReceipt {
                    intent_id: pending.intent.intent_id,
                    trace_tag: pending.intent.trace_tag,
                    outcome: DispatchOutcome::Expired,
                    detail: Some("pending intent expired before slot became free".to_string()),
                    submitted_at_ns: pending.submitted_at_ns,
                    estimated_latency_ms: self.ewma_latency_ms,
                    ..DispatchReceipt::default()
                },
                store.rev(),
                actions,
            );
            return;
        }
        let prefer_sc = pending.intent.timing == FireTiming::InterruptAndCast;
        match self.resolve_target(&pending.intent.target, prefer_sc, pending.intent.hold_ms) {
            Ok(resolved) => {
                if self
                    .install_scheduled(
                        pending.client_id,
                        pending.intent,
                        resolved,
                        pending.submitted_at,
                        now,
                        pending.submitted_at_ns,
                        store,
                        actions,
                    )
                    .is_ok()
                {
                    self.poll_state(
                        store,
                        now,
                        uplink_mode,
                        write_arbiter_busy,
                        alloc_req_id,
                        actions,
                    );
                }
            }
            Err(reason) => {
                self.total_rejected = self.total_rejected.saturating_add(1);
                self.emit_receipt(
                    pending.client_id,
                    DispatchReceipt {
                        intent_id: pending.intent.intent_id,
                        trace_tag: pending.intent.trace_tag,
                        outcome: DispatchOutcome::RejectedNoBinding,
                        detail: Some(reason),
                        submitted_at_ns: pending.submitted_at_ns,
                        estimated_latency_ms: self.ewma_latency_ms,
                        ..DispatchReceipt::default()
                    },
                    store.rev(),
                    actions,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn install_scheduled(
        &mut self,
        client_id: u64,
        intent: CastIntent,
        resolved: ResolvedKey,
        submitted_at: Instant,
        now: Instant,
        submitted_at_ns: u64,
        store: &DomainStore,
        actions: &mut Vec<ExtensionAction>,
    ) -> Result<(), DispatchReceipt> {
        let now = now.max(submitted_at);
        let deadline = submitted_at + Duration::from_millis(u64::from(intent.ttl_ms.max(100)));
        let mut effective_timing = intent.timing;
        let mut sqw_fallback = false;

        let (fire_at, wait_ms) = match effective_timing {
            FireTiming::Immediate => (now, 0),
            FireTiming::SpellQueueWindow => self.compute_sqw_fire_time(&intent.target, store, now),
            FireTiming::InterruptAndCast => match self.evaluate_cancel_guard(&intent, store, now) {
                CancelVerdict::Proceed => {
                    let is_channel = intent
                        .cancel_guard
                        .as_ref()
                        .is_some_and(|g| g.is_channel_cancel);
                    if is_channel {
                        let rem_gcd = self.extrapolated_gcd_ms(store, now);
                        let lead = self.effective_lead_ms();
                        let delay = rem_gcd.saturating_sub(lead);
                        (now + Duration::from_millis(delay), rem_gcd)
                    } else {
                        // Hardcast cancel rolls back GCD immediately!
                        (now, 0)
                    }
                }
                CancelVerdict::FallbackToSqw => {
                    effective_timing = FireTiming::SpellQueueWindow;
                    sqw_fallback = true;
                    self.compute_sqw_fire_time(&intent.target, store, now)
                }
                CancelVerdict::Reject(reason) => {
                    self.total_rejected = self.total_rejected.saturating_add(1);
                    let receipt = DispatchReceipt {
                        intent_id: intent.intent_id,
                        trace_tag: intent.trace_tag,
                        outcome: DispatchOutcome::RejectedGuardrail,
                        detail: Some(reason),
                        resolved_key: Some(resolved.display),
                        submitted_at_ns,
                        estimated_latency_ms: self.ewma_latency_ms,
                        ..DispatchReceipt::default()
                    };
                    self.emit_receipt(client_id, receipt.clone(), store.rev(), actions);
                    return Err(receipt);
                }
            },
        };

        let scheduled_fire_at_ns = Some(instant_to_unix_ns(now, fire_at));
        self.state = EngineState::Scheduled(ActiveIntent {
            client_id,
            intent,
            effective_timing,
            sqw_fallback,
            resolved,
            submitted_at,
            submitted_at_ns,
            deadline,
            scheduled_fire_at: fire_at,
            scheduled_fire_at_ns,
            pressed_at: None,
            pressed_at_ns: None,
            last_press_sent_at: None,
            wait_ms_at_press: wait_ms,
            retries_used: 0,
            baseline: None,
        });
        Ok(())
    }

    fn recompute_scheduled_fire_time(
        &mut self,
        store: &DomainStore,
        now: Instant,
        actions: &mut Vec<ExtensionAction>,
    ) {
        let EngineState::Scheduled(active) = &self.state else {
            return;
        };
        let timing = active.effective_timing;
        let target = active.intent.target.clone();
        let intent_clone = active.intent.clone();

        match timing {
            FireTiming::Immediate => {}
            FireTiming::SpellQueueWindow => {
                let (fire_at, wait_ms) = self.compute_sqw_fire_time(&target, store, now);
                if let EngineState::Scheduled(a) = &mut self.state {
                    a.scheduled_fire_at = fire_at;
                    a.scheduled_fire_at_ns = Some(instant_to_unix_ns(now, fire_at));
                    a.wait_ms_at_press = wait_ms;
                }
            }
            FireTiming::InterruptAndCast => match self.evaluate_cancel_guard(&intent_clone, store, now) {
                CancelVerdict::Proceed => {
                    let is_channel = intent_clone
                        .cancel_guard
                        .as_ref()
                        .is_some_and(|g| g.is_channel_cancel);
                    let fire_at = if is_channel {
                        let rem_gcd = self.extrapolated_gcd_ms(store, now);
                        let delay = rem_gcd.saturating_sub(self.effective_lead_ms());
                        now + Duration::from_millis(delay)
                    } else {
                        now
                    };
                    if let EngineState::Scheduled(a) = &mut self.state {
                        a.scheduled_fire_at = fire_at;
                        a.scheduled_fire_at_ns = Some(instant_to_unix_ns(now, fire_at));
                    }
                }
                CancelVerdict::FallbackToSqw => {
                    let (fire_at, wait_ms) = self.compute_sqw_fire_time(&target, store, now);
                    if let EngineState::Scheduled(a) = &mut self.state {
                        a.effective_timing = FireTiming::SpellQueueWindow;
                        a.sqw_fallback = true;
                        a.scheduled_fire_at = fire_at;
                        a.scheduled_fire_at_ns = Some(instant_to_unix_ns(now, fire_at));
                        a.wait_ms_at_press = wait_ms;
                    }
                }
                CancelVerdict::Reject(reason) => {
                    let rejected = match std::mem::replace(&mut self.state, EngineState::Idle) {
                        EngineState::Scheduled(a) => a,
                        _ => unreachable!(),
                    };
                    self.total_rejected = self.total_rejected.saturating_add(1);
                    self.emit_receipt(
                        rejected.client_id,
                        DispatchReceipt {
                            intent_id: rejected.intent.intent_id,
                            trace_tag: rejected.intent.trace_tag,
                            outcome: DispatchOutcome::RejectedGuardrail,
                            detail: Some(reason),
                            resolved_key: Some(rejected.resolved.display),
                            submitted_at_ns: rejected.submitted_at_ns,
                            scheduled_fire_at_ns: rejected.scheduled_fire_at_ns,
                            estimated_latency_ms: self.ewma_latency_ms,
                            ..DispatchReceipt::default()
                        },
                        store.rev(),
                        actions,
                    );
                }
            },
        }
    }

    fn effective_lead_ms(&self) -> u64 {
        let sqw_cap = self
            .policy
            .sqw_window_ms
            .saturating_sub(60)
            .max(self.policy.min_lead_ms);
        let max_lead = self.policy.max_lead_ms.min(sqw_cap).max(self.policy.min_lead_ms);
        let raw = f32::from(self.policy.sqw_target_offset_ms) + self.ewma_latency_ms;
        raw.clamp(f32::from(self.policy.min_lead_ms), f32::from(max_lead))
            .round() as u64
    }

    fn extrapolated_cast_ms(&self, store: &DomainStore, now: Instant) -> (u64, u64) {
        let Some(c) = store.casting.as_ref() else {
            return (0, 0);
        };
        if !c.casting && !c.channeling && !c.empowered {
            return (0, 0);
        }
        let dt = self
            .casting_updated_at
            .map(|t| now.saturating_duration_since(t).as_millis() as u64)
            .unwrap_or(0);
        let total = c.duration_ms().max(0) as u64;
        let base_rem = if c.remaining_ms > 0 {
            c.remaining_ms as u64
        } else if total > 0 && c.elapsed_ms >= 0 {
            total.saturating_sub(c.elapsed_ms as u64)
        } else {
            0
        };
        let rem = base_rem.saturating_sub(dt);
        let elapsed = (c.elapsed_ms.max(0) as u64).saturating_add(dt);
        let elapsed = if total > 0 { elapsed.min(total) } else { elapsed };
        (elapsed, rem)
    }

    fn extrapolated_gcd_ms(&self, store: &DomainStore, now: Instant) -> u64 {
        let Some(cd) = store.cooldowns.as_ref() else {
            return 0;
        };
        let Some(gcd_sec) = cd.gcd_remaining_sec else {
            return 0;
        };
        if gcd_sec <= 0.0 {
            return 0;
        }
        let dt = self
            .cooldowns_updated_at
            .map(|t| now.saturating_duration_since(t).as_millis() as u64)
            .unwrap_or(0);
        ((gcd_sec * 1000.0).round() as u64).saturating_sub(dt)
    }

    fn extrapolated_target_cd_ms(
        &self,
        target: &ActionTarget,
        store: &DomainStore,
        now: Instant,
    ) -> u64 {
        let Some(cd) = store.cooldowns.as_ref() else {
            return 0;
        };
        let rem_sec = match target {
            ActionTarget::Spell { spell_id, .. } => cd
                .spells
                .iter()
                .find(|e| e.kind == "spell" && e.spell_id == Some(i64::from(*spell_id)))
                .and_then(|e| e.remaining_sec),
            ActionTarget::Item { item_id, .. } => cd
                .spells
                .iter()
                .find(|e| e.kind == "item" && e.item_id == Some(i64::from(*item_id)))
                .and_then(|e| e.remaining_sec),
            _ => None,
        };
        let Some(sec) = rem_sec else {
            return 0;
        };
        if sec <= 0.0 {
            return 0;
        }
        let dt = self
            .cooldowns_updated_at
            .map(|t| now.saturating_duration_since(t).as_millis() as u64)
            .unwrap_or(0);
        ((sec * 1000.0).round() as u64).saturating_sub(dt)
    }

    fn compute_sqw_fire_time(
        &self,
        target: &ActionTarget,
        store: &DomainStore,
        now: Instant,
    ) -> (Instant, u64) {
        let (_, rem_cast) = self.extrapolated_cast_ms(store, now);
        let rem_gcd = self.extrapolated_gcd_ms(store, now);
        let rem_cd = self.extrapolated_target_cd_ms(target, store, now);
        let wait_ms = rem_cast.max(rem_gcd).max(rem_cd);
        let lead = self.effective_lead_ms();
        let delay = wait_ms.saturating_sub(lead);
        (now + Duration::from_millis(delay), wait_ms)
    }

    fn evaluate_cancel_guard(
        &self,
        intent: &CastIntent,
        store: &DomainStore,
        now: Instant,
    ) -> CancelVerdict {
        let Some(ref guard) = intent.cancel_guard else {
            return CancelVerdict::Proceed;
        };
        let Some(casting) = store.casting.as_ref() else {
            return CancelVerdict::Proceed;
        };
        if !casting.casting && !casting.channeling && !casting.empowered {
            return CancelVerdict::Proceed;
        }
        if let Some(exp_sid) = guard.expected_casting_spell_id {
            if casting.spell_id > 0 && casting.spell_id != i64::from(exp_sid) {
                return if guard.fallback_to_sqw_if_too_late {
                    CancelVerdict::FallbackToSqw
                } else {
                    CancelVerdict::Reject("CANCEL_WRONG_SPELL".to_string())
                };
            }
        }
        let (elapsed_ms, rem_ms) = self.extrapolated_cast_ms(store, now);
        if let Some(max_el) = guard.max_elapsed_ms {
            if elapsed_ms > u64::from(max_el) {
                return if guard.fallback_to_sqw_if_too_late {
                    CancelVerdict::FallbackToSqw
                } else {
                    CancelVerdict::Reject("CANCEL_WINDOW_MISSED".to_string())
                };
            }
        }
        if let Some(min_rem) = guard.min_remaining_ms {
            if rem_ms < u64::from(min_rem) {
                return if guard.fallback_to_sqw_if_too_late {
                    CancelVerdict::FallbackToSqw
                } else {
                    CancelVerdict::Reject("CANCEL_WINDOW_MISSED".to_string())
                };
            }
        }
        CancelVerdict::Proceed
    }

    fn capture_baseline(&self, ack: &AckExpectation, store: &DomainStore) -> AckBaseline {
        let gcd_rem_sec = store
            .cooldowns
            .as_ref()
            .and_then(|c| c.gcd_remaining_sec)
            .unwrap_or(0.0);

        let (cd_rem_sec, cd_charges) = match ack {
            AckExpectation::CooldownStarted { id } => {
                let hit = store.cooldowns.as_ref().and_then(|cd| {
                    cd.spells.iter().find(|e| {
                        e.spell_id == Some(i64::from(*id)) || e.item_id == Some(i64::from(*id))
                    })
                });
                (
                    hit.and_then(|e| e.remaining_sec),
                    hit.and_then(|e| e.charges),
                )
            }
            _ => (None, None),
        };

        let (buff_present, buff_stacks, buff_rem_sec) = match ack {
            AckExpectation::PlayerBuffChanged { aura_name } => {
                let needle = aura_name.trim().to_lowercase();
                let hit = store.auras.as_ref().and_then(|a| {
                    a.player_buffs.entries.iter().find(|e| {
                        let n = e.name.trim().to_lowercase();
                        n == needle || n.contains(&needle)
                    })
                });
                match hit {
                    Some(e) => (true, e.stacks, e.remaining_sec),
                    None => (false, None, None),
                }
            }
            _ => (false, None, None),
        };

        AckBaseline {
            cast_seq: self.player_cast_seq,
            gcd_rem_sec,
            cd_rem_sec,
            cd_charges,
            buff_present,
            buff_stacks,
            buff_rem_sec,
        }
    }

    fn cast_event_matches_target(&self, target: &ActionTarget) -> bool {
        match target {
            ActionTarget::Spell {
                spell_id,
                spell_name,
            } => {
                if self.last_player_cast_spell_id > 0
                    && self.last_player_cast_spell_id == i64::from(*spell_id)
                {
                    return true;
                }
                let ev_name = self.last_player_cast_spell_name.trim();
                if let Some(exp) = spell_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if !ev_name.is_empty() && ev_name.to_lowercase() == exp.to_lowercase() {
                        return true;
                    }
                }
                // If the event carries no spell identity at all, fall back to allowing it.
                self.last_player_cast_spell_id <= 0 && ev_name.is_empty()
            }
            ActionTarget::Item { .. }
            | ActionTarget::Macro { .. }
            | ActionTarget::RawKey { .. } => true,
        }
    }

    fn match_ack(
        &self,
        ack: &AckExpectation,
        target: &ActionTarget,
        base: &AckBaseline,
        store: &DomainStore,
    ) -> Option<String> {
        match ack {
            AckExpectation::KeySentOnly => Some("key_sent".to_string()),
            AckExpectation::CastOrGcd => {
                if self.player_cast_seq > base.cast_seq && self.cast_event_matches_target(target) {
                    match self.last_player_cast_kind.as_str() {
                        "start" | "channel_start" | "empower_start" => {
                            return Some("cast_start".to_string());
                        }
                        "succeeded" => return Some("cast_succeeded".to_string()),
                        _ => {}
                    }
                }
                if let Some(cd) = store.cooldowns.as_ref() {
                    if let Some(cur_gcd) = cd.gcd_remaining_sec {
                        if cur_gcd > base.gcd_rem_sec + 0.3 {
                            return Some("gcd_refresh".to_string());
                        }
                    }
                }
                None
            }
            AckExpectation::CooldownStarted { id } => {
                let cd = store.cooldowns.as_ref()?;
                let hit = cd.spells.iter().find(|e| {
                    e.spell_id == Some(i64::from(*id)) || e.item_id == Some(i64::from(*id))
                })?;
                if base.cd_rem_sec.is_none() {
                    return Some("cd_started".to_string());
                }
                if let (Some(new_r), Some(old_r)) = (hit.remaining_sec, base.cd_rem_sec) {
                    if new_r > old_r + 0.5 {
                        return Some("cd_started".to_string());
                    }
                }
                if let (Some(new_c), Some(old_c)) = (hit.charges, base.cd_charges) {
                    if new_c < old_c {
                        return Some("cd_started".to_string());
                    }
                }
                None
            }
            AckExpectation::PlayerBuffChanged { aura_name } => {
                let auras = store.auras.as_ref()?;
                let needle = aura_name.trim().to_lowercase();
                let hit = auras.player_buffs.entries.iter().find(|e| {
                    let n = e.name.trim().to_lowercase();
                    n == needle || n.contains(&needle)
                });
                match hit {
                    Some(e) => {
                        if !base.buff_present {
                            return Some("aura_changed".to_string());
                        }
                        if e.stacks != base.buff_stacks {
                            return Some("aura_changed".to_string());
                        }
                        if let (Some(new_r), Some(old_r)) = (e.remaining_sec, base.buff_rem_sec) {
                            if new_r > old_r + 0.5 {
                                return Some("aura_changed".to_string());
                            }
                        }
                        None
                    }
                    None if base.buff_present => Some("aura_changed".to_string()),
                    None => None,
                }
            }
        }
    }

    fn check_vitals_guardrails(&self, store: &DomainStore) -> Result<(), String> {
        let p = &self.policy;
        let needs_vitals = p.require_player_alive
            || p.require_target_exists
            || p.require_target_hostile
            || p.require_target_alive
            || !p.allowed_target_names.is_empty();
        if !needs_vitals {
            return Ok(());
        }
        let Some(v) = store.vitals.as_ref() else {
            return Err("VITALS_UNAVAILABLE".to_string());
        };
        if p.require_player_alive && v.player_dead {
            return Err("PLAYER_DEAD".to_string());
        }
        if p.require_target_exists && !v.target_exists {
            return Err("NO_TARGET".to_string());
        }
        if p.require_target_hostile && !v.target_hostile {
            return Err("TARGET_NOT_HOSTILE".to_string());
        }
        if p.require_target_alive && v.target_dead {
            return Err("TARGET_DEAD".to_string());
        }
        if !p.allowed_target_names.is_empty() {
            let cur = v.target_name.trim().to_lowercase();
            let allowed = !cur.is_empty()
                && p.allowed_target_names.iter().any(|allow| {
                    let a = allow.trim().to_lowercase();
                    !a.is_empty() && (cur == a || cur.contains(&a))
                });
            if !allowed {
                return Err(format!("TARGET_NOT_ALLOWED('{}')", v.target_name));
            }
        }
        Ok(())
    }

    fn try_consume_rate_token(&mut self, now: Instant) -> bool {
        let window = Duration::from_secs(1);
        while let Some(&front) = self.recent_presses.front() {
            if now.saturating_duration_since(front) >= window {
                self.recent_presses.pop_front();
            } else {
                break;
            }
        }
        let limit = usize::from(self.policy.max_keys_per_sec.clamp(1, 10));
        if self.recent_presses.len() >= limit {
            warn!(limit, "combat.dispatch rate limit reached");
            return false;
        }
        self.recent_presses.push_back(now);
        true
    }

    fn resolve_target(
        &self,
        target: &ActionTarget,
        prefer_stopcasting: bool,
        hold_ms: u16,
    ) -> Result<ResolvedKey, String> {
        match target {
            ActionTarget::RawKey { key, modifiers } => {
                let spec = KeySpec {
                    key: key.clone(),
                    modifiers: modifiers.clone(),
                };
                validate_key_spec(&spec, hold_ms)
            }
            ActionTarget::Spell {
                spell_id,
                spell_name,
            } => {
                let name_lower = spell_name.as_deref().map(|s| s.trim().to_lowercase());
                let mut candidates: Vec<(u8, &ActionBarSlotEntry)> = Vec::new();
                for slot in &self.actionbars {
                    let id_match = slot.kind == "spell" && slot.id == Some(*spell_id);
                    let macro_match = slot.resolved_spell_id == Some(*spell_id);
                    let name_match = name_lower.as_ref().is_some_and(|n| {
                        !n.is_empty() && slot.name.trim().to_lowercase() == *n
                    });

                    if prefer_stopcasting && slot.has_stopcasting && (id_match || macro_match || name_match) {
                        candidates.push((0, slot));
                    } else if id_match {
                        candidates.push((1, slot));
                    } else if macro_match {
                        candidates.push((2, slot));
                    } else if name_match {
                        candidates.push((3, slot));
                    }
                }
                candidates.sort_by_key(|(prio, _)| *prio);
                pick_best_binding(&candidates, hold_ms)
                    .ok_or_else(|| format!("no dispatchable binding for spell_id={spell_id}"))
            }
            ActionTarget::Item { item_id, item_name } => {
                let name_lower = item_name.as_deref().map(|s| s.trim().to_lowercase());
                let mut candidates: Vec<(u8, &ActionBarSlotEntry)> = Vec::new();
                for slot in &self.actionbars {
                    if slot.kind == "item" && slot.id == Some(*item_id) {
                        candidates.push((1, slot));
                    } else if slot.resolved_item_id == Some(*item_id) {
                        candidates.push((2, slot));
                    } else if name_lower.as_ref().is_some_and(|n| {
                        !n.is_empty() && slot.name.trim().to_lowercase() == *n
                    }) {
                        candidates.push((3, slot));
                    }
                }
                candidates.sort_by_key(|(prio, _)| *prio);
                pick_best_binding(&candidates, hold_ms)
                    .ok_or_else(|| format!("no dispatchable binding for item_id={item_id}"))
            }
            ActionTarget::Macro { macro_name } => {
                let needle = macro_name.trim().to_lowercase();
                let mut candidates: Vec<(u8, &ActionBarSlotEntry)> = Vec::new();
                for slot in &self.actionbars {
                    if slot.kind == "macro" && slot.name.trim().to_lowercase() == needle {
                        candidates.push((1, slot));
                    }
                }
                pick_best_binding(&candidates, hold_ms)
                    .ok_or_else(|| format!("no dispatchable binding for macro '{macro_name}'"))
            }
        }
    }

    fn reject_immediately(
        &mut self,
        client_id: u64,
        intent: &CastIntent,
        submitted_at_ns: u64,
        outcome: DispatchOutcome,
        detail: &str,
        actions: &mut Vec<ExtensionAction>,
    ) -> CombatDispatchAck {
        self.total_rejected = self.total_rejected.saturating_add(1);
        let receipt = DispatchReceipt {
            intent_id: intent.intent_id,
            trace_tag: intent.trace_tag.clone(),
            outcome,
            detail: Some(detail.to_string()),
            submitted_at_ns,
            estimated_latency_ms: self.ewma_latency_ms,
            ..DispatchReceipt::default()
        };
        self.emit_receipt(client_id, receipt.clone(), 0, actions);
        CombatDispatchAck {
            ok: false,
            accepted: false,
            intent_id: Some(intent.intent_id),
            detail: Some(detail.to_string()),
            receipt: Some(receipt),
        }
    }

    fn emit_receipt(
        &self,
        client_id: u64,
        receipt: DispatchReceipt,
        rev: u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        let payload = rmp_serde::to_vec_named(&receipt).unwrap_or_default();
        actions.push(ExtensionAction::SendExtEvent {
            client_id,
            channel: CHANNEL_COMBAT_DISPATCH_RECEIPT.to_string(),
            rev,
            payload,
        });
    }
}

enum CancelVerdict {
    Proceed,
    FallbackToSqw,
    Reject(String),
}

fn is_optical_complete(store: &DomainStore) -> bool {
    if let Some(v) = store.vitals.as_ref() {
        if !v.available || !v.complete {
            return false;
        }
    }
    if let Some(a) = store.auras.as_ref() {
        if !a.available || !a.complete {
            return false;
        }
    }
    if let Some(cd) = store.cooldowns.as_ref() {
        if !cd.available || !cd.complete {
            return false;
        }
    }
    true
}

fn parse_modifiers(mods: &[String]) -> Result<Vec<KeyModifier>, String> {
    let mut out = Vec::with_capacity(3);
    for raw in mods {
        let m = match raw.trim().to_ascii_lowercase().as_str() {
            "shift" => KeyModifier::Shift,
            "ctrl" | "control" => KeyModifier::Ctrl,
            "alt" => KeyModifier::Alt,
            other => return Err(format!("unsupported modifier '{other}'")),
        };
        if !out.contains(&m) {
            out.push(m);
        }
    }
    Ok(out)
}

fn format_key_display(key: &str, mods: &[KeyModifier]) -> String {
    if mods.is_empty() {
        return key.to_string();
    }
    let mut parts: Vec<&str> = mods
        .iter()
        .map(|m| match m {
            KeyModifier::Shift => "shift",
            KeyModifier::Ctrl => "ctrl",
            KeyModifier::Alt => "alt",
        })
        .collect();
    parts.push(key);
    parts.join("+")
}

fn validate_key_spec(spec: &KeySpec, hold_ms: u16) -> Result<ResolvedKey, String> {
    let modifiers = parse_modifiers(&spec.modifiers)?;
    let press_spec = KeyPressSpec {
        key: spec.key.clone(),
        modifiers,
        hold_ms: hold_ms.clamp(1, 500),
    };
    let validated = validate_key_press(&press_spec).map_err(|e| e.to_string())?;
    let display = format_key_display(validated.key.canonical, &validated.modifiers);
    Ok(ResolvedKey {
        key: validated.key.canonical.to_string(),
        modifiers: validated.modifiers,
        display,
        has_stopcasting: false,
    })
}

fn pick_best_binding(
    candidates: &[(u8, &ActionBarSlotEntry)],
    hold_ms: u16,
) -> Option<ResolvedKey> {
    let mut by_prio: HashMap<u8, Vec<&ActionBarSlotEntry>> = HashMap::new();
    let mut prios: Vec<u8> = Vec::new();
    for &(prio, slot) in candidates {
        if !by_prio.contains_key(&prio) {
            prios.push(prio);
        }
        by_prio.entry(prio).or_default().push(slot);
    }
    prios.sort_unstable();

    for prio in prios {
        let mut best: Option<(usize, ResolvedKey)> = None;
        for slot in &by_prio[&prio] {
            for b in &slot.bindings {
                if !b.dispatchable {
                    continue;
                }
                let spec = KeySpec {
                    key: b.key.clone(),
                    modifiers: b.modifiers.clone(),
                };
                if let Ok(mut rk) = validate_key_spec(&spec, hold_ms) {
                    rk.has_stopcasting = slot.has_stopcasting;
                    let mod_count = rk.modifiers.len();
                    if best.as_ref().is_none_or(|(best_mods, _)| mod_count < *best_mods) {
                        best = Some((mod_count, rk));
                    }
                }
            }
        }
        if let Some((_, rk)) = best {
            return Some(rk);
        }
    }
    None
}

fn instant_to_unix_ns(now: Instant, target: Instant) -> u64 {
    let base = now_unix_ns();
    if target >= now {
        base.saturating_add(target.saturating_duration_since(now).as_nanos() as u64)
    } else {
        base.saturating_sub(now.saturating_duration_since(target).as_nanos() as u64)
    }
}

fn compute_percentiles(samples: &VecDeque<f32>) -> (f32, f32) {
    if samples.is_empty() {
        return (0.0, 0.0);
    }
    let mut sorted: Vec<f32> = samples.iter().copied().collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let p50 = sorted[(n - 1) / 2];
    let p95_idx = ((n as f32 * 0.95).ceil() as usize).saturating_sub(1).min(n - 1);
    let p95 = sorted[p95_idx];
    (p50, p95)
}
