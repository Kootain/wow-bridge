"""Offline unit tests for `wow_domains.combat.dispatch` Python SDK facade & DTO contracts."""

from __future__ import annotations

from typing import Any

from wow_bridge.types import ExtResponse
from wow_domains import CombatDispatch, CombatDomain
from wow_domains.combat.dispatch import (
    CHANNEL_COMBAT_DISPATCH,
    CHANNEL_COMBAT_DISPATCH_RECEIPT,
    AckExpectation,
    ActionBarKeyBinding,
    ActionBarSlotEntry,
    ActionTarget,
    CancelGuard,
    CastIntent,
    DispatchOutcome,
    DispatchPolicy,
    DispatchReceipt,
    FireTiming,
    KeySpec,
)

from helpers import FakeExtBridgeClient


class _DispatchFakeBridge(FakeExtBridgeClient):
    def ext_request(self, channel: str, payload: Any = None, *, timeout: float = 10.0) -> ExtResponse:
        if channel == CHANNEL_COMBAT_DISPATCH:
            self.recorded_ext_requests.append((channel, payload))
            op = payload["op"]
            if op in ("configure", "update_actionbars", "status"):
                return ExtResponse(
                    ok=True,
                    data={
                        "state": "idle",
                        "active_intent_id": None,
                        "pending_next_intent_id": None,
                        "ewma_latency_ms": 58.5,
                        "p50_ack_ms": 62.0,
                        "p95_ack_ms": 94.0,
                        "queue_hit_rate": 0.95,
                        "total_submitted": 3,
                        "total_confirmed": 3,
                        "total_rejected": 0,
                        "total_aborted": 0,
                        "actionbar_slots_cached": 2,
                        "policy": payload.get("policy", DispatchPolicy().to_payload()),
                    },
                )
            if op == "submit":
                return ExtResponse(
                    ok=True,
                    data={
                        "ok": True,
                        "accepted": True,
                        "intent_id": payload["intent"]["intent_id"],
                        "detail": None,
                        "receipt": None,
                    },
                )
            if op == "cancel":
                return ExtResponse(
                    ok=True,
                    data={
                        "ok": True,
                        "accepted": True,
                        "intent_id": payload["intent_id"],
                        "detail": "canceled scheduled intent",
                        "receipt": None,
                    },
                )
            if op == "abort_all":
                return ExtResponse(
                    ok=True,
                    data={
                        "ok": True,
                        "accepted": True,
                        "intent_id": None,
                        "detail": "aborted 1 intent(s)",
                        "receipt": None,
                    },
                )
        return super().ext_request(channel, payload, timeout=timeout)


def test_cast_intent_and_policy_payload_encoding() -> None:
    intent = CastIntent(
        intent_id=102,
        target=ActionTarget.spell(12043, "气定神闲"),
        timing=FireTiming.IMMEDIATE,
        ack=AckExpectation.player_buff_changed("气定神闲"),
        max_retries=0,
        follow_up=CastIntent(
            intent_id=103,
            target=ActionTarget.spell(1326082),
            timing=FireTiming.IMMEDIATE,
            ack=AckExpectation.CAST_OR_GCD,
            max_retries=1,
            trace_tag="priority 4 > step 2",
        ),
        cancel_guard=CancelGuard(
            expected_casting_spell_id=1239700,
            max_elapsed_ms=450,
            min_remaining_ms=800,
            is_channel_cancel=False,
            fallback_to_sqw_if_too_late=True,
        ),
        trace_tag="priority 4 > step 1",
    )
    payload = intent.to_payload()
    assert payload["intent_id"] == 102
    assert payload["target"] == {"kind": "spell", "spell_id": 12043, "spell_name": "气定神闲"}
    assert payload["timing"] == "immediate"
    assert payload["ack"] == {"kind": "player_buff_changed", "aura_name": "气定神闲"}
    assert payload["follow_up"]["intent_id"] == 103
    assert payload["follow_up"]["ack"] == {"kind": "cast_or_gcd"}
    assert payload["cancel_guard"]["fallback_to_sqw_if_too_late"] is True

    policy = DispatchPolicy(
        allowed_target_names=["训练假人", "Training Dummy"],
        sqw_target_offset_ms=180,
        stopcasting_key=KeySpec("x", ("shift",)),
        max_keys_per_sec=8,
    )
    pp = policy.to_payload()
    assert pp["allowed_target_names"] == ["训练假人", "Training Dummy"]
    assert pp["stopcasting_key"] == {"key": "x", "modifiers": ["shift"]}


def test_combat_dispatch_facade_and_receipt_events() -> None:
    bridge = _DispatchFakeBridge()
    combat = CombatDomain(bridge, check_on_init=False)
    assert isinstance(combat.dispatch, CombatDispatch)

    receipts: list[DispatchReceipt] = []
    combat.dispatch.on_receipt(receipts.append)

    st = combat.dispatch.configure(
        DispatchPolicy(allowed_target_names=["训练假人"], max_keys_per_sec=8),
        actionbars=[
            ActionBarSlotEntry(
                slot=1,
                kind="spell",
                id=10199,
                name="火焰冲击",
                resolved_spell_id=10199,
                bindings=(ActionBarKeyBinding(key="2", modifiers=("shift",)),),
                page_or_bar="ACTIONBUTTON",
            ),
        ],
    )
    assert st.state == "idle"
    assert st.ewma_latency_ms == 58.5
    assert st.queue_hit_rate == 0.95
    assert st.policy.allowed_target_names == ("训练假人",)

    ack = combat.dispatch.submit(
        CastIntent(
            intent_id=101,
            target=ActionTarget.spell(10199),
            timing=FireTiming.SPELL_QUEUE_WINDOW,
            ack=AckExpectation.CAST_OR_GCD,
            ttl_ms=1500,
            max_retries=1,
            trace_tag="priority 2",
        )
    )
    assert ack.ok and ack.accepted and ack.intent_id == 101

    # Also accepts raw dict payload (matching wow-sim DecisionDispatcher output)
    ack_raw = combat.dispatch.submit({
        "intent_id": 102,
        "target": {"kind": "raw_key", "key": "1", "modifiers": []},
        "timing": "immediate",
        "ack": {"kind": "key_sent_only"},
    })
    assert ack_raw.accepted and ack_raw.intent_id == 102

    bridge._emit_ext(
        CHANNEL_COMBAT_DISPATCH_RECEIPT,
        {
            "intent_id": 101,
            "trace_tag": "priority 2",
            "outcome": "confirmed",
            "resolved_key": "shift+2",
            "ack_source": "cast_succeeded",
            "submitted_at_ns": 1000,
            "scheduled_fire_at_ns": 1500,
            "pressed_at_ns": 1505,
            "ack_at_ns": 1560,
            "estimated_latency_ms": 55.0,
            "retries_used": 0,
        },
    )
    assert len(receipts) == 1
    assert receipts[0].outcome is DispatchOutcome.CONFIRMED
    assert receipts[0].resolved_key == "shift+2"
    assert receipts[0].ack_source == "cast_succeeded"

    assert combat.dispatch.cancel(101).accepted
    assert combat.dispatch.abort_all().ok
    assert combat.dispatch.status().p95_ack_ms == 94.0
