//! Suite 6: Comprehensive offline unit tests for `combat.dispatch` (`CombatDispatcher` + `WowDomainsExtension`):
//! - ActionBar key resolution & wb-input allowlist filtering
//! - Spell Queue Window (SQW) scheduling, shadow-clock extrapolation & dynamic pushback recalculation
//! - Latest-intent preemption, in-flight lock & single-slot `next_pending` buffering
//! - Closed-loop ACK state machine (CastOrGcd, CooldownStarted, PlayerBuffChanged, KeySentOnly)
//! - `follow_up` atomic combo chaining (PoM -> Arcane Wrath)
//! - `InterruptAndCast` + `CancelGuard` (Path A atomic macro, Path B two-step stopcasting, SQW fallback, channel GCD)
//! - Retries, `RetryExhausted`, `Expired`, and EWMA latency calibration + telemetry
//! - All 6 safety guardrails, rolling 1s rate limiter, and `WriteArbiter` mutual exclusion

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::json;
use wb_daemon::{DaemonExtension, ExtensionAction, ExtensionContext};
use wb_proto::minipack::{self, MpValue};
use wb_types::input::{KeyModifier, UplinkMode};
use wb_types::ipc::{
    ClientLifecycleEvent, DaemonStatusPayload, GlyphModuleState, ServerMsg, StateSlotEntry,
};
use wb_types::proto::{CodecKind, ResponseStatus};
use wd_core::{CombatDispatcher, DomainStore, StoreDelta, WowDomainsExtension};
use wd_types::{
    AckExpectation, ActionBarKeyBinding, ActionBarSlotEntry, ActionTarget, CancelGuard, CastEvent,
    CastIntent, CombatDispatchAck, CombatDispatchRequest, DispatchOutcome, DispatchPolicy,
    DispatchReceipt, DispatcherStatus, DomainActionRequest, DomainSessionRequest, FireTiming,
    KeySpec, SessionOp, CHANNEL_COMBAT_DISPATCH, CHANNEL_COMBAT_DISPATCH_RECEIPT,
    CHANNEL_DOMAIN_ACTION, CHANNEL_DOMAIN_SESSION,
};

fn binding(key: &str, mods: &[&str]) -> ActionBarKeyBinding {
    ActionBarKeyBinding {
        raw: if mods.is_empty() {
            key.to_string()
        } else {
            format!("{}-{}", mods.join("-"), key)
        },
        key: key.to_string(),
        modifiers: mods.iter().map(|s| (*s).to_string()).collect(),
        dispatchable: true,
        reject_reason: None,
    }
}

fn mage_actionbars() -> Vec<ActionBarSlotEntry> {
    vec![
        ActionBarSlotEntry {
            slot: 1,
            kind: "spell".into(),
            id: Some(1239700),
            name: "奥术冲击".into(),
            resolved_spell_id: Some(1239700),
            bindings: vec![binding("1", &["shift"]), binding("1", &[])],
            page_or_bar: "ACTIONBUTTON".into(),
            ..Default::default()
        },
        ActionBarSlotEntry {
            slot: 2,
            kind: "spell".into(),
            id: Some(10199),
            name: "火焰冲击".into(),
            resolved_spell_id: Some(10199),
            bindings: vec![binding("2", &["shift"])],
            page_or_bar: "ACTIONBUTTON".into(),
            ..Default::default()
        },
        ActionBarSlotEntry {
            slot: 3,
            kind: "macro".into(),
            id: Some(10),
            name: "打断飞弹".into(),
            resolved_spell_id: Some(10212),
            macro_body: Some("#showtooltip\n/stopcasting\n/cast 奥术飞弹".into()),
            has_stopcasting: true,
            bindings: vec![binding("3", &[])],
            page_or_bar: "ACTIONBUTTON".into(),
            ..Default::default()
        },
        ActionBarSlotEntry {
            slot: 4,
            kind: "spell".into(),
            id: Some(12043),
            name: "气定神闲".into(),
            resolved_spell_id: Some(12043),
            bindings: vec![binding("q", &[])],
            page_or_bar: "ACTIONBUTTON".into(),
            ..Default::default()
        },
        ActionBarSlotEntry {
            slot: 5,
            kind: "spell".into(),
            id: Some(1326082),
            name: "奥术之怒".into(),
            resolved_spell_id: Some(1326082),
            bindings: vec![binding("e", &[])],
            page_or_bar: "ACTIONBUTTON".into(),
            ..Default::default()
        },
        ActionBarSlotEntry {
            slot: 6,
            kind: "item".into(),
            id: Some(13937),
            name: "院长之杖".into(),
            resolved_item_id: Some(13937),
            bindings: vec![binding("r", &[])],
            page_or_bar: "ACTIONBUTTON".into(),
            ..Default::default()
        },
        // Unallowlisted / dangerous binding slot (should be skipped)
        ActionBarSlotEntry {
            slot: 7,
            kind: "spell".into(),
            id: Some(99999),
            name: "危险键位".into(),
            bindings: vec![
                binding("f10", &[]),
                binding("f4", &["alt"]),
                binding("button4", &[]),
            ],
            page_or_bar: "ACTIONBUTTON".into(),
            ..Default::default()
        },
    ]
}

fn ready_combat_store(target_name: &str) -> DomainStore {
    let mut store = DomainStore::new();
    // Plan A 10-element vitals_meta:
    // [flags, power_type, p_hp_max, p_pw_max, t_hp_max, shapeshift, sec_type, sec_cur, sec_max, target_name]
    let vitals_meta = minipack::encode(
        &MpValue::Array(vec![
            MpValue::UInt(21),
            MpValue::UInt(0),
            MpValue::UInt(10000),
            MpValue::UInt(10000),
            MpValue::UInt(50000),
            MpValue::UInt(0),
            MpValue::int(-1),
            MpValue::int(-1),
            MpValue::int(0),
            MpValue::Str(target_name.into()),
        ]),
        true,
    );
    store.apply_state_slots(&[StateSlotEntry {
        ns: "domain.combat".into(),
        name: "vitals_meta".into(),
        ns_id: 2,
        slot_id: 1,
        codec: CodecKind::MiniPack,
        payload: vitals_meta,
    }]);

    let mut mods = BTreeMap::new();
    mods.insert(
        "dom_v".into(),
        GlyphModuleState {
            complete: true,
            rows: vec![
                vec![
                    Some("p".into()),
                    Some("10000".into()),
                    Some("10000".into()),
                    Some("9000".into()),
                    Some("10000".into()),
                ],
                vec![
                    Some("t".into()),
                    Some("50000".into()),
                    Some("50000".into()),
                    Some("0".into()),
                    Some("0".into()),
                ],
            ],
        },
    );
    mods.insert(
        "dom_cd".into(),
        GlyphModuleState {
            complete: true,
            rows: vec![vec![
                Some("gcd".into()),
                Some("".into()),
                Some("0".into()),
                Some("".into()),
            ]],
        },
    );
    for m in ["dom_pb", "dom_pd", "dom_tb", "dom_td", "dom_tdp"] {
        mods.insert(
            m.into(),
            GlyphModuleState {
                complete: true,
                rows: vec![],
            },
        );
    }
    store.apply_glyph_snapshot(true, &mods);
    store
}

fn set_casting(
    store: &mut DomainStore,
    casting: bool,
    channeling: bool,
    spell_id: i64,
    elapsed_ms: i64,
    remaining_ms: i64,
    total_ms: i64,
) -> StoreDelta {
    let mut flags = 0u64;
    if casting {
        flags |= 1;
    }
    if channeling {
        flags |= 2;
    }
    let payload = minipack::encode(
        &MpValue::Array(vec![
            MpValue::UInt(flags),
            MpValue::int(spell_id),
            MpValue::Str("test_spell".into()),
            MpValue::int(1000),
            MpValue::int(1000 + total_ms),
            MpValue::int(0),
            MpValue::Str(String::new()),
            MpValue::int(elapsed_ms),
            MpValue::int(remaining_ms),
            MpValue::int(total_ms),
        ]),
        true,
    );
    store.apply_state_slots(&[StateSlotEntry {
        ns: "domain.combat".into(),
        name: "casting".into(),
        ns_id: 2,
        slot_id: 2,
        codec: CodecKind::MiniPack,
        payload,
    }])
}

fn extract_receipts(actions: &[ExtensionAction]) -> Vec<DispatchReceipt> {
    actions
        .iter()
        .filter_map(|a| match a {
            ExtensionAction::SendExtEvent {
                channel, payload, ..
            } if channel == CHANNEL_COMBAT_DISPATCH_RECEIPT => {
                rmp_serde::from_slice::<DispatchReceipt>(payload).ok()
            }
            _ => None,
        })
        .collect()
}

fn extract_presses(actions: &[ExtensionAction]) -> Vec<(u64, String, Vec<KeyModifier>)> {
    actions
        .iter()
        .filter_map(|a| match a {
            ExtensionAction::LocalPressKey {
                local_req_id,
                key,
                modifiers,
                ..
            } => Some((*local_req_id, key.clone(), modifiers.clone())),
            _ => None,
        })
        .collect()
}

fn simple_intent(id: u64, target: ActionTarget, timing: FireTiming, ack: AckExpectation) -> CastIntent {
    CastIntent {
        intent_id: id,
        target,
        timing,
        ack,
        cancel_guard: None,
        follow_up: None,
        preempt_pending: true,
        expected_state_rev: None,
        ttl_ms: 1500,
        max_retries: 0,
        retry_interval_ms: 100,
        hold_ms: 30,
        trace_tag: Some(format!("tag-{id}")),
    }
}

#[test]
fn sqw_timing_preempt_and_dynamic_recalculation() {
    let mut disp = CombatDispatcher::new();
    disp.configure(
        DispatchPolicy {
            allowed_target_names: vec!["训练假人".into()],
            sqw_window_ms: 400,
            sqw_target_offset_ms: 180,
            min_lead_ms: 80,
            max_lead_ms: 340,
            ..Default::default()
        },
        Some(mage_actionbars()),
    );

    let t0 = Instant::now();
    let mut store = ready_combat_store("训练假人");
    let mut actions = Vec::new();
    let mut req_id = 1u64;
    let mut alloc = || {
        let id = req_id;
        req_id += 1;
        id
    };

    // Casting Arcane Blast: 1000ms remaining.
    // Initial EWMA = 60ms, sqw_target_offset = 180ms -> lead = 240ms -> fire at t0 + 760ms.
    let delta = set_casting(&mut store, true, false, 1239700, 500, 1000, 1500);
    disp.on_store_updated(
        &store,
        delta,
        t0,
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    // Submit filler Arcane Blast (prefers unmodified "1" over "shift+1")
    let ack1 = disp.submit(
        1,
        simple_intent(
            101,
            ActionTarget::Spell {
                spell_id: 1239700,
                spell_name: None,
            },
            FireTiming::SpellQueueWindow,
            AckExpectation::CastOrGcd,
        ),
        &store,
        t0,
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(ack1.accepted);
    assert!(extract_presses(&actions).is_empty(), "must wait until SQW window");

    // Mid-cast proc at t0 + 300ms: Fire Blast preempts pending Arcane Blast!
    let t_preempt = t0 + Duration::from_millis(300);
    actions.clear();
    let ack2 = disp.submit(
        1,
        simple_intent(
            102,
            ActionTarget::Spell {
                spell_id: 10199,
                spell_name: None,
            },
            FireTiming::SpellQueueWindow,
            AckExpectation::CastOrGcd,
        ),
        &store,
        t_preempt,
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(ack2.accepted);
    let receipts = extract_receipts(&actions);
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].intent_id, 101);
    assert_eq!(receipts[0].outcome, DispatchOutcome::Preempted);
    assert_eq!(receipts[0].resolved_key.as_deref(), Some("1"));

    // At t0 + 700ms (300ms remaining > 240ms lead), STILL must not fire
    actions.clear();
    disp.on_tick(
        &store,
        t0 + Duration::from_millis(700),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(extract_presses(&actions).is_empty());

    // At t0 + 765ms (235ms remaining <= 240ms lead), MUST fire Fire Blast (shift+2)!
    actions.clear();
    disp.on_tick(
        &store,
        t0 + Duration::from_millis(765),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let presses = extract_presses(&actions);
    assert_eq!(presses.len(), 1);
    assert_eq!(presses[0].1, "2");
    assert_eq!(presses[0].2, vec![KeyModifier::Shift]);

    // PressKeyResult::Ok -> AwaitingAck -> cast.succeeded confirms!
    let press_req = presses[0].0;
    actions.clear();
    assert!(disp.on_press_key_result(
        press_req,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(780),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    ));
    assert_eq!(disp.status().state, "awaiting_ack");

    let ev = CastEvent {
        unit: "player".into(),
        kind: "succeeded".into(),
        spell_id: 10199,
        spell_name: "火焰冲击".into(),
        seq: 1,
        lost: 0,
        received_at_ns: 0,
    };
    disp.on_cast_event(
        &ev,
        &store,
        t0 + Duration::from_millis(1020),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let receipts = extract_receipts(&actions);
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].intent_id, 102);
    assert_eq!(receipts[0].outcome, DispatchOutcome::Confirmed);
    assert_eq!(receipts[0].ack_source.as_deref(), Some("cast_succeeded"));
    assert_eq!(disp.status().state, "idle");
    assert!((disp.status().queue_hit_rate - 1.0).abs() < 1e-5);
}

#[test]
fn follow_up_atomic_combo_pom_to_arcane_wrath_and_ewma_update() {
    let mut disp = CombatDispatcher::new();
    disp.configure(DispatchPolicy::default(), Some(mage_actionbars()));
    let mut store = ready_combat_store("Training Dummy");
    let t0 = Instant::now();
    let mut actions = Vec::new();
    let mut req_id = 1u64;
    let mut alloc = || {
        let id = req_id;
        req_id += 1;
        id
    };

    let mut pom = simple_intent(
        201,
        ActionTarget::Spell {
            spell_id: 12043,
            spell_name: Some("气定神闲".into()),
        },
        FireTiming::Immediate,
        AckExpectation::PlayerBuffChanged {
            aura_name: "气定神闲".into(),
        },
    );
    pom.follow_up = Some(Box::new(simple_intent(
        202,
        ActionTarget::Spell {
            spell_id: 1326082,
            spell_name: Some("奥术之怒".into()),
        },
        FireTiming::Immediate,
        AckExpectation::CastOrGcd,
    )));

    let ack = disp.submit(
        1,
        pom,
        &store,
        t0,
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(ack.accepted);
    let presses = extract_presses(&actions);
    assert_eq!(presses.len(), 1);
    assert_eq!(presses[0].1, "q");

    // OS confirms 'q' press
    let req1 = presses[0].0;
    actions.clear();
    disp.on_press_key_result(
        req1,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(10),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    // Player gains "气定神闲" buff 110ms after press -> confirms 201 AND immediately fires follow_up 202 ('e')!
    let mut upd = BTreeMap::new();
    upd.insert(
        "dom_pb".into(),
        GlyphModuleState {
            complete: true,
            rows: vec![vec![
                Some("气定神闲".into()),
                Some("1".into()),
                Some("15s".into()),
            ]],
        },
    );
    let delta = store.apply_glyph_delta(true, &upd, &[]);
    actions.clear();
    disp.on_store_updated(
        &store,
        delta,
        t0 + Duration::from_millis(110),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    let receipts = extract_receipts(&actions);
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].intent_id, 201);
    assert_eq!(receipts[0].outcome, DispatchOutcome::Confirmed);
    assert_eq!(receipts[0].ack_source.as_deref(), Some("aura_changed"));

    // Follow-up Arcane Wrath ('e') fired zero-gap in the exact same step!
    let presses2 = extract_presses(&actions);
    assert_eq!(presses2.len(), 1);
    assert_eq!(presses2[0].1, "e");

    // Verify EWMA moved from 60ms toward (110 - 30) = 80ms -> 0.8*60 + 0.2*80 = 64ms
    let ewma = disp.status().ewma_latency_ms;
    assert!((ewma - 64.0).abs() < 1.5, "expected EWMA ~64ms, got {ewma}");

    // Confirm Arcane Wrath via GCD jump
    let req2 = presses2[0].0;
    actions.clear();
    disp.on_press_key_result(
        req2,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(120),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let mut cd_upd = BTreeMap::new();
    cd_upd.insert(
        "dom_cd".into(),
        GlyphModuleState {
            complete: true,
            rows: vec![vec![
                Some("gcd".into()),
                Some("".into()),
                Some("1.4".into()),
                Some("".into()),
            ]],
        },
    );
    let cd_delta = store.apply_glyph_delta(true, &cd_upd, &[]);
    actions.clear();
    disp.on_store_updated(
        &store,
        cd_delta,
        t0 + Duration::from_millis(170),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let receipts2 = extract_receipts(&actions);
    assert_eq!(receipts2.len(), 1);
    assert_eq!(receipts2[0].intent_id, 202);
    assert_eq!(receipts2[0].outcome, DispatchOutcome::Confirmed);
    assert_eq!(receipts2[0].ack_source.as_deref(), Some("gcd_refresh"));
}

#[test]
fn interrupt_and_cast_path_a_path_b_and_sqw_fallback() {
    let mut disp = CombatDispatcher::new();
    disp.configure(
        DispatchPolicy {
            stopcasting_key: Some(KeySpec {
                key: "x".into(),
                modifiers: vec![],
            }),
            ..Default::default()
        },
        Some(mage_actionbars()),
    );
    let mut store = ready_combat_store("训练假人");
    let t0 = Instant::now();
    let mut actions = Vec::new();
    let mut req_id = 1u64;
    let mut alloc = || {
        let id = req_id;
        req_id += 1;
        id
    };

    // 1. Hardcast Arcane Blast (elapsed 180ms, remaining 1320ms) + active GCD 1.3s
    let mut cd_upd = BTreeMap::new();
    cd_upd.insert(
        "dom_cd".into(),
        GlyphModuleState {
            complete: true,
            rows: vec![vec![
                Some("gcd".into()),
                Some("".into()),
                Some("1.3".into()),
                Some("".into()),
            ]],
        },
    );
    let cd_delta = store.apply_glyph_delta(true, &cd_upd, &[]);
    disp.on_store_updated(
        &store,
        cd_delta,
        t0,
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let cast_delta = set_casting(&mut store, true, false, 1239700, 180, 1320, 1500);
    disp.on_store_updated(
        &store,
        cast_delta,
        t0,
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    // Path A: Arcane Missiles macro (slot 3) has `/stopcasting` -> single-key press immediately despite 1.3s GCD!
    let mut int_a = simple_intent(
        301,
        ActionTarget::Spell {
            spell_id: 10212,
            spell_name: None,
        },
        FireTiming::InterruptAndCast,
        AckExpectation::KeySentOnly,
    );
    int_a.cancel_guard = Some(CancelGuard {
        expected_casting_spell_id: Some(1239700),
        max_elapsed_ms: Some(450),
        min_remaining_ms: Some(800),
        is_channel_cancel: false,
        fallback_to_sqw_if_too_late: true,
    });
    actions.clear();
    let ack_a = disp.submit(
        1,
        int_a,
        &store,
        t0,
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(ack_a.accepted);
    let presses = extract_presses(&actions);
    assert_eq!(presses.len(), 1);
    assert_eq!(presses[0].1, "3");
    disp.on_press_key_result(
        presses[0].0,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(5),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    // 2. Path B: Interrupt with Fire Blast (no `/stopcasting` macro) -> sends stopcasting_key 'x', then on interrupted sends 'shift+2'!
    let mut int_b = simple_intent(
        302,
        ActionTarget::Spell {
            spell_id: 10199,
            spell_name: None,
        },
        FireTiming::InterruptAndCast,
        AckExpectation::KeySentOnly,
    );
    int_b.cancel_guard = Some(CancelGuard {
        expected_casting_spell_id: Some(1239700),
        max_elapsed_ms: Some(450),
        min_remaining_ms: Some(800),
        is_channel_cancel: false,
        fallback_to_sqw_if_too_late: false,
    });
    actions.clear();
    let ack_b = disp.submit(
        1,
        int_b,
        &store,
        t0 + Duration::from_millis(10),
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(ack_b.accepted);
    let p_stop = extract_presses(&actions);
    assert_eq!(p_stop.len(), 1);
    assert_eq!(p_stop[0].1, "x");
    actions.clear();
    disp.on_press_key_result(
        p_stop[0].0,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(15),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    // Cast interrupted event triggers target spell immediately!
    let ev_int = CastEvent {
        unit: "player".into(),
        kind: "interrupted".into(),
        spell_id: 1239700,
        spell_name: "奥术冲击".into(),
        seq: 2,
        lost: 0,
        received_at_ns: 0,
    };
    disp.on_cast_event(
        &ev_int,
        &store,
        t0 + Duration::from_millis(20),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let p_main = extract_presses(&actions);
    assert_eq!(p_main.len(), 1);
    assert_eq!(p_main[0].1, "2");
    assert_eq!(p_main[0].2, vec![KeyModifier::Shift]);
    disp.on_press_key_result(
        p_main[0].0,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(25),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    // 3. Too late to cancel (elapsed 900ms > 450ms) with fallback_to_sqw_if_too_late = true -> downgrades to SQW & marks ack_source = "sqw_fallback"!
    let t_late = t0 + Duration::from_millis(50);
    let cd_zero = store.apply_glyph_delta(
        true,
        &[(
            "dom_cd".to_string(),
            GlyphModuleState {
                complete: true,
                rows: vec![vec![
                    Some("gcd".into()),
                    Some("".into()),
                    Some("0".into()),
                    Some("".into()),
                ]],
            },
        )]
        .into_iter()
        .collect(),
        &[],
    );
    disp.on_store_updated(
        &store,
        cd_zero,
        t_late,
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let cast_late = set_casting(&mut store, true, false, 1239700, 900, 600, 1500);
    disp.on_store_updated(
        &store,
        cast_late,
        t_late,
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    let mut int_fb = simple_intent(
        303,
        ActionTarget::Spell {
            spell_id: 10212,
            spell_name: None,
        },
        FireTiming::InterruptAndCast,
        AckExpectation::CastOrGcd,
    );
    int_fb.cancel_guard = Some(CancelGuard {
        expected_casting_spell_id: Some(1239700),
        max_elapsed_ms: Some(450),
        min_remaining_ms: Some(800),
        is_channel_cancel: false,
        fallback_to_sqw_if_too_late: true,
    });
    actions.clear();
    let ack_fb = disp.submit(
        1,
        int_fb,
        &store,
        t_late,
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(ack_fb.accepted);
    assert!(
        extract_presses(&actions).is_empty(),
        "missed cancel window must wait for SQW instead of interrupting late"
    );

    // Advance 370ms -> remaining = 230ms <= 240ms lead -> fires!
    actions.clear();
    disp.on_tick(
        &store,
        t_late + Duration::from_millis(370),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let p_fb = extract_presses(&actions);
    assert_eq!(p_fb.len(), 1);
    disp.on_press_key_result(
        p_fb[0].0,
        ResponseStatus::Ok,
        None,
        &store,
        t_late + Duration::from_millis(380),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    actions.clear();
    disp.on_cast_event(
        &CastEvent {
            unit: "player".into(),
            kind: "channel_start".into(),
            spell_id: 10212,
            spell_name: "奥术飞弹".into(),
            seq: 3,
            lost: 0,
            received_at_ns: 0,
        },
        &store,
        t_late + Duration::from_millis(610),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let r_fb = extract_receipts(&actions);
    assert_eq!(r_fb.len(), 1);
    assert_eq!(r_fb[0].outcome, DispatchOutcome::Confirmed);
    assert_eq!(r_fb[0].ack_source.as_deref(), Some("sqw_fallback"));
}

#[test]
fn guardrails_rate_limiter_write_arbiter_mutex_and_safety_aborts() {
    let mut disp = CombatDispatcher::new();
    disp.configure(
        DispatchPolicy {
            allowed_target_names: vec!["训练假人".into()],
            max_keys_per_sec: 2,
            ..Default::default()
        },
        Some(mage_actionbars()),
    );
    let store = ready_combat_store("训练假人");
    let t0 = Instant::now();
    let mut actions = Vec::new();
    let mut req_id = 1u64;
    let mut alloc = || {
        let id = req_id;
        req_id += 1;
        id
    };

    // 1. Missing Interactive lease -> RejectedGuardrail("INTERACTIVE_LEASE_REQUIRED")
    let ack_no_lease = disp.submit(
        1,
        simple_intent(
            401,
            ActionTarget::RawKey {
                key: "1".into(),
                modifiers: vec![],
            },
            FireTiming::Immediate,
            AckExpectation::KeySentOnly,
        ),
        &store,
        t0,
        UplinkMode::Interactive,
        false,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(!ack_no_lease.accepted);
    assert_eq!(
        ack_no_lease.receipt.as_ref().unwrap().outcome,
        DispatchOutcome::RejectedGuardrail
    );

    // 2. WriteArbiter busy -> BusyWriteLock
    actions.clear();
    let ack_busy = disp.submit(
        1,
        simple_intent(
            402,
            ActionTarget::RawKey {
                key: "1".into(),
                modifiers: vec![],
            },
            FireTiming::Immediate,
            AckExpectation::KeySentOnly,
        ),
        &store,
        t0,
        UplinkMode::Interactive,
        true,
        true,
        &mut alloc,
        &mut actions,
    );
    assert!(!ack_busy.accepted);
    assert_eq!(
        ack_busy.receipt.as_ref().unwrap().outcome,
        DispatchOutcome::BusyWriteLock
    );

    // 3. Unallowlisted / F10 / Alt+F4 / mouse bindings -> RejectedNoBinding
    actions.clear();
    let ack_bad_key = disp.submit(
        1,
        simple_intent(
            403,
            ActionTarget::Spell {
                spell_id: 99999,
                spell_name: None,
            },
            FireTiming::Immediate,
            AckExpectation::KeySentOnly,
        ),
        &store,
        t0,
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(!ack_bad_key.accepted);
    assert_eq!(
        ack_bad_key.receipt.as_ref().unwrap().outcome,
        DispatchOutcome::RejectedNoBinding
    );

    // 4. Target name not in whitelist -> RejectedGuardrail
    let wrong_target_store = ready_combat_store("暴风城卫兵");
    actions.clear();
    let ack_wrong_target = disp.submit(
        1,
        simple_intent(
            404,
            ActionTarget::RawKey {
                key: "1".into(),
                modifiers: vec![],
            },
            FireTiming::Immediate,
            AckExpectation::KeySentOnly,
        ),
        &wrong_target_store,
        t0,
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(!ack_wrong_target.accepted);
    assert_eq!(
        ack_wrong_target.receipt.as_ref().unwrap().outcome,
        DispatchOutcome::RejectedGuardrail
    );

    // 5. Rolling 1s rate limit (max_keys_per_sec = 2): 3rd key within 1s must trigger RATE_LIMIT!
    for idx in 0..2u64 {
        actions.clear();
        let ack = disp.submit(
            1,
            simple_intent(
                410 + idx,
                ActionTarget::RawKey {
                    key: "1".into(),
                    modifiers: vec![],
                },
                FireTiming::Immediate,
                AckExpectation::KeySentOnly,
            ),
            &store,
            t0 + Duration::from_millis(idx * 50),
            UplinkMode::Interactive,
            true,
            false,
            &mut alloc,
            &mut actions,
        );
        assert!(ack.accepted);
        let p = extract_presses(&actions);
        assert_eq!(p.len(), 1);
        disp.on_press_key_result(
            p[0].0,
            ResponseStatus::Ok,
            None,
            &store,
            t0 + Duration::from_millis(idx * 50 + 5),
            UplinkMode::Interactive,
            false,
            &mut alloc,
            &mut actions,
        );
    }
    actions.clear();
    let _ack_rl = disp.submit(
        1,
        simple_intent(
            412,
            ActionTarget::RawKey {
                key: "1".into(),
                modifiers: vec![],
            },
            FireTiming::Immediate,
            AckExpectation::KeySentOnly,
        ),
        &store,
        t0 + Duration::from_millis(120),
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    let rl_receipts = extract_receipts(&actions);
    assert_eq!(rl_receipts.len(), 1);
    assert_eq!(rl_receipts[0].outcome, DispatchOutcome::RejectedGuardrail);
    assert_eq!(rl_receipts[0].detail.as_deref(), Some("RATE_LIMIT"));

    // 6. Safety abort on chat_open / focus loss via WowDomainsExtension
    let mut ext = WowDomainsExtension::new();
    let mut ext_actions = Vec::new();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut ext_actions,
        };
        ext.on_client_lifecycle(
            ClientLifecycleEvent::Connected {
                client_id: 7,
                client_name: "wow-sim".into(),
                sdk_version: "0.1.0".into(),
            },
            &mut ctx,
        );
        // Acquire Interactive lease
        let acq = rmp_serde::to_vec_named(&DomainSessionRequest {
            op: SessionOp::AcquireInteractive,
            role: None,
            app_id: None,
            auto_stop_on_disconnect: false,
        })
        .unwrap();
        ext.on_ext_request(7, 1, CHANNEL_DOMAIN_SESSION, &acq, &mut ctx);
    }

    // Configure relaxed policy (no vitals needed) & submit an awaiting-ack intent
    ext_actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut ext_actions,
        };
        let cfg = rmp_serde::to_vec_named(&CombatDispatchRequest::Configure {
            policy: DispatchPolicy {
                require_target_exists: false,
                require_target_hostile: false,
                require_target_alive: false,
                require_player_alive: false,
                require_glyph_complete: false,
                ..Default::default()
            },
            actionbars: Some(mage_actionbars()),
        })
        .unwrap();
        ext.on_ext_request(7, 2, CHANNEL_COMBAT_DISPATCH, &cfg, &mut ctx);

        let sub = rmp_serde::to_vec_named(&CombatDispatchRequest::Submit {
            intent: simple_intent(
                501,
                ActionTarget::RawKey {
                    key: "1".into(),
                    modifiers: vec![],
                },
                FireTiming::Immediate,
                AckExpectation::CastOrGcd,
            ),
        })
        .unwrap();
        ext.on_ext_request(7, 3, CHANNEL_COMBAT_DISPATCH, &sub, &mut ctx);
    }
    assert_eq!(extract_presses(&ext_actions).len(), 1);

    // Chat box opens -> immediate AbortedSafety receipt!
    ext_actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut ext_actions,
        };
        ext.on_server_msg(
            &ServerMsg::StateFrame {
                fast_seq: 2,
                captured_at_ns: 2000,
                chat_open: true,
                cmd_box_open: false,
                slots: vec![],
            },
            &mut ctx,
        );
    }
    let chat_receipts = extract_receipts(&ext_actions);
    assert_eq!(chat_receipts.len(), 1);
    assert_eq!(chat_receipts[0].intent_id, 501);
    assert_eq!(chat_receipts[0].outcome, DispatchOutcome::AbortedSafety);
    assert_eq!(chat_receipts[0].detail.as_deref(), Some("CHAT_BOX_OPEN"));

    // Clear chat_open, submit again, then lose window focus -> AbortedSafety!
    ext_actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut ext_actions,
        };
        ext.on_server_msg(
            &ServerMsg::StateFrame {
                fast_seq: 3,
                captured_at_ns: 3000,
                chat_open: false,
                cmd_box_open: false,
                slots: vec![],
            },
            &mut ctx,
        );
        let sub = rmp_serde::to_vec_named(&CombatDispatchRequest::Submit {
            intent: simple_intent(
                502,
                ActionTarget::RawKey {
                    key: "2".into(),
                    modifiers: vec![],
                },
                FireTiming::Immediate,
                AckExpectation::CastOrGcd,
            ),
        })
        .unwrap();
        ext.on_ext_request(7, 4, CHANNEL_COMBAT_DISPATCH, &sub, &mut ctx);
    }
    assert_eq!(extract_presses(&ext_actions).len(), 1);

    ext_actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut ext_actions,
        };
        ext.on_server_msg(
            &ServerMsg::Status(DaemonStatusPayload {
                uplink_mode: UplinkMode::Interactive,
                foreground_ok: false,
                ..Default::default()
            }),
            &mut ctx,
        );
    }
    let fg_receipts = extract_receipts(&ext_actions);
    assert_eq!(fg_receipts.len(), 1);
    assert_eq!(fg_receipts[0].intent_id, 502);
    assert_eq!(fg_receipts[0].outcome, DispatchOutcome::AbortedSafety);
    assert_eq!(
        fg_receipts[0].detail.as_deref(),
        Some("WINDOW_NOT_FOREGROUND")
    );

    // Check WriteArbiter active call blocks combat.dispatch via extension too
    ext_actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut ext_actions,
        };
        ext.on_server_msg(
            &ServerMsg::Status(DaemonStatusPayload {
                uplink_mode: UplinkMode::Interactive,
                foreground_ok: true,
                ..Default::default()
            }),
            &mut ctx,
        );
        // Seed hub so domain.action passes preflight
        ext.on_server_msg(
            &ServerMsg::StateFrame {
                fast_seq: 4,
                captured_at_ns: 4000,
                chat_open: false,
                cmd_box_open: false,
                slots: vec![StateSlotEntry {
                    ns: "domain.core".into(),
                    name: "hub".into(),
                    ns_id: 1,
                    slot_id: 1,
                    codec: CodecKind::MiniPack,
                    payload: minipack::encode(
                        &MpValue::Array(vec![
                            MpValue::UInt(1),
                            MpValue::Str("Mage".into()),
                            MpValue::Str("Realm".into()),
                            MpValue::UInt(0),
                        ]),
                        true,
                    ),
                }],
            },
            &mut ctx,
        );
        let act = rmp_serde::to_vec_named(&DomainActionRequest {
            domain: "core".into(),
            capability: "registry".into(),
            method: "app.stop_all".into(),
            params: json!({}),
            auto_interactive: false,
            allow_hardware_click: false,
            timeout_ms: 5000,
            lock_timeout_ms: 2000,
        })
        .unwrap();
        ext.on_ext_request(7, 5, CHANNEL_DOMAIN_ACTION, &act, &mut ctx);

        let sub = rmp_serde::to_vec_named(&CombatDispatchRequest::Submit {
            intent: simple_intent(
                503,
                ActionTarget::RawKey {
                    key: "1".into(),
                    modifiers: vec![],
                },
                FireTiming::Immediate,
                AckExpectation::KeySentOnly,
            ),
        })
        .unwrap();
        ext.on_ext_request(7, 6, CHANNEL_COMBAT_DISPATCH, &sub, &mut ctx);
    }
    let busy_receipts = extract_receipts(&ext_actions);
    assert_eq!(busy_receipts.len(), 1);
    assert_eq!(busy_receipts[0].intent_id, 503);
    assert_eq!(busy_receipts[0].outcome, DispatchOutcome::BusyWriteLock);

    // Status query roundtrip
    ext_actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut ext_actions,
        };
        let st = rmp_serde::to_vec_named(&CombatDispatchRequest::Status).unwrap();
        ext.on_ext_request(7, 7, CHANNEL_COMBAT_DISPATCH, &st, &mut ctx);
    }
    let st_payload = ext_actions
        .iter()
        .find_map(|a| match a {
            ExtensionAction::SendExtResp {
                client_req_id: 7,
                ok: true,
                payload,
                ..
            } => Some(payload.clone()),
            _ => None,
        })
        .expect("status response");
    let status: DispatcherStatus = rmp_serde::from_slice(&st_payload).unwrap();
    assert_eq!(status.state, "idle");
    assert!(status.total_aborted >= 2);
}

#[test]
fn retry_exhaustion_and_item_cooldown_ack() {
    let mut disp = CombatDispatcher::new();
    disp.configure(DispatchPolicy::default(), Some(mage_actionbars()));
    let mut store = ready_combat_store("训练假人");
    let t0 = Instant::now();
    let mut actions = Vec::new();
    let mut req_id = 1u64;
    let mut alloc = || {
        let id = req_id;
        req_id += 1;
        id
    };

    // 1. Retry + RetryExhausted when no ACK arrives
    let mut filler = simple_intent(
        601,
        ActionTarget::Spell {
            spell_id: 1239700,
            spell_name: None,
        },
        FireTiming::Immediate,
        AckExpectation::CastOrGcd,
    );
    filler.max_retries = 1;
    filler.retry_interval_ms = 100;
    filler.ttl_ms = 350;

    let ack = disp.submit(
        1,
        filler,
        &store,
        t0,
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(ack.accepted);
    let p1 = extract_presses(&actions);
    assert_eq!(p1.len(), 1);
    disp.on_press_key_result(
        p1[0].0,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(5),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    // At t0 + 120ms -> fires 1 retry!
    actions.clear();
    disp.on_tick(
        &store,
        t0 + Duration::from_millis(120),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let p2 = extract_presses(&actions);
    assert_eq!(p2.len(), 1);
    disp.on_press_key_result(
        p2[0].0,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(125),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    // Past TTL (t0 + 400ms) -> RetryExhausted with retries_used == 1
    actions.clear();
    disp.on_tick(
        &store,
        t0 + Duration::from_millis(400),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let r = extract_receipts(&actions);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].intent_id, 601);
    assert_eq!(r[0].outcome, DispatchOutcome::RetryExhausted);
    assert_eq!(r[0].retries_used, 1);

    // 2. Item target (院长之杖 13937 -> 'r') confirmed via CooldownStarted { id: 13937 }
    actions.clear();
    let item_ack = disp.submit(
        1,
        simple_intent(
            602,
            ActionTarget::Item {
                item_id: 13937,
                item_name: Some("院长之杖".into()),
            },
            FireTiming::Immediate,
            AckExpectation::CooldownStarted { id: 13937 },
        ),
        &store,
        t0 + Duration::from_millis(450),
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(item_ack.accepted);
    let pi = extract_presses(&actions);
    assert_eq!(pi.len(), 1);
    assert_eq!(pi[0].1, "r");
    disp.on_press_key_result(
        pi[0].0,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(460),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    // Item enters cooldown in dom_cd (`item:13937`)
    let mut cd_upd = BTreeMap::new();
    cd_upd.insert(
        "dom_cd".into(),
        GlyphModuleState {
            complete: true,
            rows: vec![
                vec![
                    Some("gcd".into()),
                    Some("".into()),
                    Some("0".into()),
                    Some("".into()),
                ],
                vec![
                    Some("i:13937".into()),
                    Some("院长之杖".into()),
                    Some("120s".into()),
                    Some("".into()),
                ],
            ],
        },
    );
    let cd_delta = store.apply_glyph_delta(true, &cd_upd, &[]);
    actions.clear();
    disp.on_store_updated(
        &store,
        cd_delta,
        t0 + Duration::from_millis(500),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let r_item = extract_receipts(&actions);
    assert_eq!(r_item.len(), 1);
    assert_eq!(r_item[0].intent_id, 602);
    assert_eq!(r_item[0].outcome, DispatchOutcome::Confirmed);
    assert_eq!(r_item[0].ack_source.as_deref(), Some("cd_started"));
    let _ = CombatDispatchAck::default();
}

#[test]
fn cast_or_gcd_ack_ignores_unrelated_spell_events_and_matches_target_by_id_or_name() {
    let mut disp = CombatDispatcher::new();
    disp.configure(DispatchPolicy::default(), Some(mage_actionbars()));
    let store = ready_combat_store("Training Dummy");

    let mut req_id = 1u64;
    let mut alloc = || {
        let id = req_id;
        req_id += 1;
        id
    };
    let mut actions = Vec::new();
    let t0 = Instant::now();

    // 1. Submit Arcane Missiles (10212, "奥术飞弹") with CastOrGcd ACK
    let mut am_intent = simple_intent(
        701,
        ActionTarget::Spell {
            spell_id: 10212,
            spell_name: Some("奥术飞弹".into()),
        },
        FireTiming::InterruptAndCast,
        AckExpectation::CastOrGcd,
    );
    am_intent.max_retries = 1;
    am_intent.retry_interval_ms = 100;
    let ack = disp.submit(
        1,
        am_intent,
        &store,
        t0,
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(ack.accepted);
    let p1 = extract_presses(&actions);
    assert_eq!(p1.len(), 1);
    assert_eq!(p1[0].1, "3");
    actions.clear();
    disp.on_press_key_result(
        p1[0].0,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(10),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(extract_receipts(&actions).is_empty());

    // 2. Late `start` event from the interrupted Arcane Blast (1239700) must NOT falsely ACK Arcane Missiles!
    let wrong_start = CastEvent {
        unit: "player".into(),
        kind: "start".into(),
        spell_id: 1239700,
        spell_name: "奥术冲击".into(),
        seq: 1,
        lost: 0,
        received_at_ns: 0,
    };
    disp.on_cast_event(
        &wrong_start,
        &store,
        t0 + Duration::from_millis(40),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(
        extract_receipts(&actions).is_empty(),
        "unrelated Arcane Blast start event must not confirm Arcane Missiles intent"
    );

    // 3. Because it was not falsely ACKed, retry fires cleanly at 100ms
    disp.on_tick(
        &store,
        t0 + Duration::from_millis(120),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let p2 = extract_presses(&actions);
    assert_eq!(p2.len(), 1);
    assert_eq!(p2[0].1, "3");
    actions.clear();
    disp.on_press_key_result(
        p2[0].0,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(130),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    // 4. Matching spell by localized name (even with a different rank spell_id) confirms immediately!
    let real_am = CastEvent {
        unit: "player".into(),
        kind: "channel_start".into(),
        spell_id: 25345,
        spell_name: "奥术飞弹".into(),
        seq: 2,
        lost: 0,
        received_at_ns: 0,
    };
    disp.on_cast_event(
        &real_am,
        &store,
        t0 + Duration::from_millis(160),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let r = extract_receipts(&actions);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].intent_id, 701);
    assert_eq!(r[0].outcome, DispatchOutcome::Confirmed);
    assert_eq!(r[0].ack_source.as_deref(), Some("cast_start"));
    assert_eq!(r[0].retries_used, 1);

    // 5. Previous spell's `succeeded` event (Fireball 143) must NOT falsely ACK Fire Blast (10199)
    actions.clear();
    let fb_ack = disp.submit(
        1,
        simple_intent(
            702,
            ActionTarget::Spell {
                spell_id: 10199,
                spell_name: Some("火焰冲击".into()),
            },
            FireTiming::Immediate,
            AckExpectation::CastOrGcd,
        ),
        &store,
        t0 + Duration::from_millis(200),
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(fb_ack.accepted);
    let p3 = extract_presses(&actions);
    assert_eq!(p3.len(), 1);
    actions.clear();
    disp.on_press_key_result(
        p3[0].0,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(210),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let prev_fireball_done = CastEvent {
        unit: "player".into(),
        kind: "succeeded".into(),
        spell_id: 143,
        spell_name: "火球术".into(),
        seq: 3,
        lost: 0,
        received_at_ns: 0,
    };
    disp.on_cast_event(
        &prev_fireball_done,
        &store,
        t0 + Duration::from_millis(220),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(
        extract_receipts(&actions).is_empty(),
        "previous Fireball succeeded must not confirm Fire Blast intent"
    );

    let real_fb = CastEvent {
        unit: "player".into(),
        kind: "succeeded".into(),
        spell_id: 10199,
        spell_name: "火焰冲击".into(),
        seq: 4,
        lost: 0,
        received_at_ns: 0,
    };
    disp.on_cast_event(
        &real_fb,
        &store,
        t0 + Duration::from_millis(250),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let r2 = extract_receipts(&actions);
    assert_eq!(r2.len(), 1);
    assert_eq!(r2[0].intent_id, 702);
    assert_eq!(r2[0].outcome, DispatchOutcome::Confirmed);
    assert_eq!(r2[0].ack_source.as_deref(), Some("cast_succeeded"));
}

#[test]
fn hardcast_interrupt_retry_does_not_starve_and_tracks_gcd_rollback_and_target_death_cancels_inflight() {
    let mut disp = CombatDispatcher::new();
    disp.configure(DispatchPolicy::default(), Some(mage_actionbars()));
    let mut store = ready_combat_store("Mob A");

    let mut req_id = 1u64;
    let mut alloc = || {
        let id = req_id;
        req_id += 1;
        id
    };
    let mut actions = Vec::new();
    let t0 = Instant::now();

    // 1. Simulate Arcane Blast (1239700) just started: elapsed=50ms, rem=1450ms, GCD=1.5s
    let casting_payload = minipack::encode(
        &MpValue::Array(vec![
            MpValue::UInt(1),        // flags: player casting
            MpValue::UInt(1239700),  // spell_id
            MpValue::Str("奥术冲击".into()),
            MpValue::UInt(1000),
            MpValue::UInt(2500),
            MpValue::UInt(0),
            MpValue::Str("".into()),
            MpValue::UInt(50),
            MpValue::UInt(1450),
            MpValue::UInt(1500),
        ]),
        true,
    );
    store.apply_state_slots(&[StateSlotEntry {
        ns: "domain.combat".into(),
        name: "casting".into(),
        ns_id: 2,
        slot_id: 2,
        codec: CodecKind::MiniPack,
        payload: casting_payload,
    }]);
    let mut cd_map = BTreeMap::new();
    cd_map.insert(
        "dom_cd".into(),
        GlyphModuleState {
            complete: true,
            rows: vec![vec![
                Some("gcd".into()),
                Some("GCD".into()),
                Some("1.5s".into()),
                Some("".into()),
            ]],
        },
    );
    let cd_delta = store.apply_glyph_delta(true, &cd_map, &[]);
    disp.on_store_updated(
        &store,
        cd_delta,
        t0,
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    // 2. Submit hardcast InterruptAndCast for Arcane Missiles (10212) with 1 retry @ 100ms
    actions.clear();
    let mut am_int = simple_intent(
        801,
        ActionTarget::Spell {
            spell_id: 10212,
            spell_name: Some("奥术飞弹".into()),
        },
        FireTiming::InterruptAndCast,
        AckExpectation::CastOrGcd,
    );
    am_int.max_retries = 1;
    am_int.retry_interval_ms = 100;
    am_int.cancel_guard = Some(CancelGuard {
        expected_casting_spell_id: Some(1239700),
        max_elapsed_ms: Some(450),
        min_remaining_ms: Some(800),
        is_channel_cancel: false,
        fallback_to_sqw_if_too_late: true,
    });
    let ack = disp.submit(
        1,
        am_int,
        &store,
        t0 + Duration::from_millis(5),
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(ack.accepted);
    let p1 = extract_presses(&actions);
    assert_eq!(p1.len(), 1);
    actions.clear();
    disp.on_press_key_result(
        p1[0].0,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(15),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    // Press #1 cancels Arcane Blast -> GCD rolls back from 1.5s to 0.0s
    cd_map.insert(
        "dom_cd".into(),
        GlyphModuleState {
            complete: true,
            rows: vec![vec![
                Some("gcd".into()),
                Some("GCD".into()),
                Some("0".into()),
                Some("".into()),
            ]],
        },
    );
    let cd_zero = store.apply_glyph_delta(true, &cd_map, &[]);
    disp.on_store_updated(
        &store,
        cd_zero,
        t0 + Duration::from_millis(50),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(extract_receipts(&actions).is_empty());

    // 3. Retry MUST fire promptly at ~120ms (NOT starved by 1500ms sqw_grace!)
    disp.on_tick(
        &store,
        t0 + Duration::from_millis(125),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let p2 = extract_presses(&actions);
    assert_eq!(
        p2.len(),
        1,
        "hardcast InterruptAndCast retry must fire at retry_interval_ms, not wait 1500ms"
    );
    actions.clear();
    disp.on_press_key_result(
        p2[0].0,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(135),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );

    // 4. New Arcane Missiles raises GCD from 0.0s -> 1.5s -> baseline tracked 0.0s, so gcd_refresh matches!
    cd_map.insert(
        "dom_cd".into(),
        GlyphModuleState {
            complete: true,
            rows: vec![vec![
                Some("gcd".into()),
                Some("GCD".into()),
                Some("1.5s".into()),
                Some("".into()),
            ]],
        },
    );
    let cd_new = store.apply_glyph_delta(true, &cd_map, &[]);
    disp.on_store_updated(
        &store,
        cd_new,
        t0 + Duration::from_millis(160),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    let r = extract_receipts(&actions);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].intent_id, 801);
    assert_eq!(r[0].outcome, DispatchOutcome::Confirmed);
    assert_eq!(r[0].ack_source.as_deref(), Some("gcd_refresh"));
    assert_eq!(r[0].retries_used, 1);

    // 5. Target dies while intent is in AwaitingAck -> immediately cancels to Idle instead of blocking 1.4s!
    actions.clear();
    let ack2 = disp.submit(
        1,
        simple_intent(
            802,
            ActionTarget::Spell {
                spell_id: 10199,
                spell_name: Some("火焰冲击".into()),
            },
            FireTiming::Immediate,
            AckExpectation::CastOrGcd,
        ),
        &store,
        t0 + Duration::from_millis(200),
        UplinkMode::Interactive,
        true,
        false,
        &mut alloc,
        &mut actions,
    );
    assert!(ack2.accepted);
    let p3 = extract_presses(&actions);
    assert_eq!(p3.len(), 1);
    actions.clear();
    disp.on_press_key_result(
        p3[0].0,
        ResponseStatus::Ok,
        None,
        &store,
        t0 + Duration::from_millis(210),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    assert_eq!(disp.status().state, "awaiting_ack");

    // Set target_dead flag (bit 3 => 21 | 8 = 29)
    let dead_meta = minipack::encode(
        &MpValue::Array(vec![
            MpValue::UInt(29),
            MpValue::UInt(0),
            MpValue::UInt(10000),
            MpValue::UInt(10000),
            MpValue::UInt(50000),
            MpValue::UInt(0),
            MpValue::int(-1),
            MpValue::int(-1),
            MpValue::int(0),
            MpValue::Str("Mob A".into()),
        ]),
        true,
    );
    let dead_delta = store.apply_state_slots(&[StateSlotEntry {
        ns: "domain.combat".into(),
        name: "vitals_meta".into(),
        ns_id: 2,
        slot_id: 1,
        codec: CodecKind::MiniPack,
        payload: dead_meta,
    }]);
    actions.clear();
    disp.on_store_updated(
        &store,
        dead_delta,
        t0 + Duration::from_millis(240),
        UplinkMode::Interactive,
        false,
        &mut alloc,
        &mut actions,
    );
    assert_eq!(disp.status().state, "idle");
    let r_cancel = extract_receipts(&actions);
    assert_eq!(r_cancel.len(), 1);
    assert_eq!(r_cancel[0].intent_id, 802);
    assert_eq!(r_cancel[0].outcome, DispatchOutcome::Canceled);
    assert_eq!(
        r_cancel[0].detail.as_deref(),
        Some("target_guardrail_lost:TARGET_DEAD")
    );
}
