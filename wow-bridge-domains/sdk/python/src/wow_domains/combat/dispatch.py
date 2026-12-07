"""`combat.dispatch` — Strongly-typed Python facade for Layer 2 real-time combat execution."""

from __future__ import annotations

import logging
from collections.abc import Callable, Iterable, Mapping, Sequence
from dataclasses import dataclass
from enum import Enum
from threading import Lock
from typing import Any, ClassVar

from wow_domains.base import CapabilityBase

log = logging.getLogger(__name__)

CHANNEL_COMBAT_DISPATCH = "combat.dispatch"
CHANNEL_COMBAT_DISPATCH_RECEIPT = "combat.dispatch.receipt"


class FireTiming(str, Enum):
    IMMEDIATE = "immediate"
    SPELL_QUEUE_WINDOW = "spell_queue_window"
    INTERRUPT_AND_CAST = "interrupt_and_cast"


class DispatchOutcome(str, Enum):
    CONFIRMED = "confirmed"
    KEY_SENT = "key_sent"
    PREEMPTED = "preempted"
    CANCELED = "canceled"
    EXPIRED = "expired"
    RETRY_EXHAUSTED = "retry_exhausted"
    REJECTED_GUARDRAIL = "rejected_guardrail"
    REJECTED_NO_BINDING = "rejected_no_binding"
    REJECTED_STALE_REV = "rejected_stale_rev"
    ABORTED_SAFETY = "aborted_safety"
    BUSY_WRITE_LOCK = "busy_write_lock"


@dataclass(frozen=True, slots=True)
class KeySpec:
    key: str
    modifiers: tuple[str, ...] = ()

    def to_payload(self) -> dict[str, Any]:
        return {"key": self.key, "modifiers": list(self.modifiers)}

    @classmethod
    def from_payload(cls, data: Mapping[str, Any]) -> KeySpec:
        return cls(
            key=str(data.get("key", "")),
            modifiers=tuple(str(m) for m in (data.get("modifiers") or ())),
        )


@dataclass(frozen=True, slots=True)
class ActionBarKeyBinding:
    key: str
    modifiers: tuple[str, ...] = ()
    raw: str = ""
    dispatchable: bool = True
    reject_reason: str | None = None

    def to_payload(self) -> dict[str, Any]:
        out: dict[str, Any] = {
            "raw": self.raw or "+".join((*self.modifiers, self.key)),
            "key": self.key,
            "modifiers": list(self.modifiers),
            "dispatchable": self.dispatchable,
        }
        if self.reject_reason is not None:
            out["reject_reason"] = self.reject_reason
        return out


@dataclass(frozen=True, slots=True)
class ActionBarSlotEntry:
    slot: int
    kind: str
    name: str = ""
    id: int | None = None
    resolved_spell_id: int | None = None
    resolved_item_id: int | None = None
    macro_body: str | None = None
    has_stopcasting: bool = False
    bindings: tuple[ActionBarKeyBinding, ...] = ()
    page_or_bar: str = ""

    def to_payload(self) -> dict[str, Any]:
        return {
            "slot": int(self.slot),
            "kind": self.kind,
            "id": self.id,
            "name": self.name,
            "resolved_spell_id": self.resolved_spell_id,
            "resolved_item_id": self.resolved_item_id,
            "macro_body": self.macro_body,
            "has_stopcasting": bool(self.has_stopcasting),
            "bindings": [
                b.to_payload() if isinstance(b, ActionBarKeyBinding) else dict(b)
                for b in self.bindings
            ],
            "page_or_bar": self.page_or_bar,
        }


@dataclass(frozen=True, slots=True)
class ActionTarget:
    kind: str
    spell_id: int | None = None
    spell_name: str | None = None
    item_id: int | None = None
    item_name: str | None = None
    macro_name: str | None = None
    key: str | None = None
    modifiers: tuple[str, ...] = ()

    @classmethod
    def spell(cls, spell_id: int, spell_name: str | None = None) -> ActionTarget:
        return cls(kind="spell", spell_id=int(spell_id), spell_name=spell_name)

    @classmethod
    def item(cls, item_id: int, item_name: str | None = None) -> ActionTarget:
        return cls(kind="item", item_id=int(item_id), item_name=item_name)

    @classmethod
    def macro(cls, macro_name: str) -> ActionTarget:
        return cls(kind="macro", macro_name=macro_name)

    @classmethod
    def raw_key(cls, key: str, modifiers: Sequence[str] = ()) -> ActionTarget:
        return cls(kind="raw_key", key=key, modifiers=tuple(modifiers))

    def to_payload(self) -> dict[str, Any]:
        if self.kind == "spell":
            out: dict[str, Any] = {"kind": "spell", "spell_id": int(self.spell_id or 0)}
            if self.spell_name is not None:
                out["spell_name"] = self.spell_name
            return out
        if self.kind == "item":
            out = {"kind": "item", "item_id": int(self.item_id or 0)}
            if self.item_name is not None:
                out["item_name"] = self.item_name
            return out
        if self.kind == "macro":
            return {"kind": "macro", "macro_name": self.macro_name or ""}
        if self.kind == "raw_key":
            return {"kind": "raw_key", "key": self.key or "", "modifiers": list(self.modifiers)}
        raise ValueError(f"Unsupported ActionTarget kind: {self.kind!r}")


@dataclass(frozen=True, slots=True)
class CancelGuard:
    expected_casting_spell_id: int | None = None
    max_elapsed_ms: int | None = None
    min_remaining_ms: int | None = None
    is_channel_cancel: bool = False
    fallback_to_sqw_if_too_late: bool = False

    def to_payload(self) -> dict[str, Any]:
        return {
            "expected_casting_spell_id": self.expected_casting_spell_id,
            "max_elapsed_ms": self.max_elapsed_ms,
            "min_remaining_ms": self.min_remaining_ms,
            "is_channel_cancel": bool(self.is_channel_cancel),
            "fallback_to_sqw_if_too_late": bool(self.fallback_to_sqw_if_too_late),
        }


@dataclass(frozen=True, slots=True)
class AckExpectation:
    kind: str
    id: int | None = None
    aura_name: str | None = None

    CAST_OR_GCD: ClassVar[AckExpectation]  # populated immediately after class definition
    KEY_SENT_ONLY: ClassVar[AckExpectation]  # populated immediately after class definition

    @classmethod
    def cast_or_gcd(cls) -> AckExpectation:
        return cls(kind="cast_or_gcd")

    @classmethod
    def key_sent_only(cls) -> AckExpectation:
        return cls(kind="key_sent_only")

    @classmethod
    def cooldown_started(cls, id: int) -> AckExpectation:
        return cls(kind="cooldown_started", id=int(id))

    @classmethod
    def player_buff_changed(cls, aura_name: str) -> AckExpectation:
        return cls(kind="player_buff_changed", aura_name=aura_name)

    def to_payload(self) -> dict[str, Any]:
        if self.kind == "cast_or_gcd":
            return {"kind": "cast_or_gcd"}
        if self.kind == "key_sent_only":
            return {"kind": "key_sent_only"}
        if self.kind == "cooldown_started":
            return {"kind": "cooldown_started", "id": int(self.id or 0)}
        if self.kind == "player_buff_changed":
            return {"kind": "player_buff_changed", "aura_name": self.aura_name or ""}
        raise ValueError(f"Unsupported AckExpectation kind: {self.kind!r}")


AckExpectation.CAST_OR_GCD = AckExpectation(kind="cast_or_gcd")
AckExpectation.KEY_SENT_ONLY = AckExpectation(kind="key_sent_only")


@dataclass(frozen=True, slots=True)
class CastIntent:
    intent_id: int
    target: ActionTarget | Mapping[str, Any]
    timing: FireTiming | str = FireTiming.SPELL_QUEUE_WINDOW
    ack: AckExpectation | Mapping[str, Any] = AckExpectation.CAST_OR_GCD
    cancel_guard: CancelGuard | Mapping[str, Any] | None = None
    follow_up: CastIntent | Mapping[str, Any] | None = None
    preempt_pending: bool = True
    expected_state_rev: int | None = None
    ttl_ms: int = 1200
    max_retries: int = 0
    retry_interval_ms: int = 100
    hold_ms: int = 30
    trace_tag: str | None = None

    def to_payload(self) -> dict[str, Any]:
        target_payload = (
            self.target.to_payload() if isinstance(self.target, ActionTarget) else dict(self.target)
        )
        timing_val = self.timing.value if isinstance(self.timing, FireTiming) else str(self.timing)
        ack_payload = (
            self.ack.to_payload() if isinstance(self.ack, AckExpectation) else dict(self.ack)
        )
        cancel_guard_payload: dict[str, Any] | None = None
        if self.cancel_guard is not None:
            cancel_guard_payload = (
                self.cancel_guard.to_payload()
                if isinstance(self.cancel_guard, CancelGuard)
                else dict(self.cancel_guard)
            )
        follow_up_payload: dict[str, Any] | None = None
        if self.follow_up is not None:
            follow_up_payload = (
                self.follow_up.to_payload()
                if isinstance(self.follow_up, CastIntent)
                else dict(self.follow_up)
            )
        return {
            "intent_id": int(self.intent_id),
            "target": target_payload,
            "timing": timing_val,
            "ack": ack_payload,
            "cancel_guard": cancel_guard_payload,
            "follow_up": follow_up_payload,
            "preempt_pending": bool(self.preempt_pending),
            "expected_state_rev": self.expected_state_rev,
            "ttl_ms": int(self.ttl_ms),
            "max_retries": int(self.max_retries),
            "retry_interval_ms": int(self.retry_interval_ms),
            "hold_ms": int(self.hold_ms),
            "trace_tag": self.trace_tag,
        }


@dataclass(frozen=True, slots=True)
class DispatchPolicy:
    require_target_exists: bool = True
    require_target_hostile: bool = True
    require_target_alive: bool = True
    require_player_alive: bool = True
    require_glyph_complete: bool = True
    allowed_target_names: Sequence[str] = ()
    sqw_window_ms: int = 400
    sqw_target_offset_ms: int = 180
    min_lead_ms: int = 80
    max_lead_ms: int = 340
    stopcasting_key: KeySpec | Mapping[str, Any] | None = None
    max_keys_per_sec: int = 8

    def to_payload(self) -> dict[str, Any]:
        stop_key: dict[str, Any] | None = None
        if self.stopcasting_key is not None:
            stop_key = (
                self.stopcasting_key.to_payload()
                if isinstance(self.stopcasting_key, KeySpec)
                else dict(self.stopcasting_key)
            )
        return {
            "require_target_exists": bool(self.require_target_exists),
            "require_target_hostile": bool(self.require_target_hostile),
            "require_target_alive": bool(self.require_target_alive),
            "require_player_alive": bool(self.require_player_alive),
            "require_glyph_complete": bool(self.require_glyph_complete),
            "allowed_target_names": [str(n) for n in self.allowed_target_names],
            "sqw_window_ms": int(self.sqw_window_ms),
            "sqw_target_offset_ms": int(self.sqw_target_offset_ms),
            "min_lead_ms": int(self.min_lead_ms),
            "max_lead_ms": int(self.max_lead_ms),
            "stopcasting_key": stop_key,
            "max_keys_per_sec": int(self.max_keys_per_sec),
        }

    @classmethod
    def from_payload(cls, data: Mapping[str, Any]) -> DispatchPolicy:
        raw_stop = data.get("stopcasting_key")
        stop_key = KeySpec.from_payload(raw_stop) if isinstance(raw_stop, Mapping) else None
        return cls(
            require_target_exists=bool(data.get("require_target_exists", True)),
            require_target_hostile=bool(data.get("require_target_hostile", True)),
            require_target_alive=bool(data.get("require_target_alive", True)),
            require_player_alive=bool(data.get("require_player_alive", True)),
            require_glyph_complete=bool(data.get("require_glyph_complete", True)),
            allowed_target_names=tuple(str(n) for n in (data.get("allowed_target_names") or ())),
            sqw_window_ms=int(data.get("sqw_window_ms", 400)),
            sqw_target_offset_ms=int(data.get("sqw_target_offset_ms", 180)),
            min_lead_ms=int(data.get("min_lead_ms", 80)),
            max_lead_ms=int(data.get("max_lead_ms", 340)),
            stopcasting_key=stop_key,
            max_keys_per_sec=int(data.get("max_keys_per_sec", 8)),
        )


@dataclass(frozen=True, slots=True)
class DispatchReceipt:
    intent_id: int
    outcome: DispatchOutcome
    trace_tag: str | None = None
    detail: str | None = None
    resolved_key: str | None = None
    ack_source: str | None = None
    submitted_at_ns: int = 0
    scheduled_fire_at_ns: int | None = None
    pressed_at_ns: int | None = None
    ack_at_ns: int | None = None
    estimated_latency_ms: float = 0.0
    retries_used: int = 0

    @classmethod
    def from_payload(cls, data: Mapping[str, Any]) -> DispatchReceipt:
        raw_outcome = data.get("outcome", "canceled")
        outcome = (
            raw_outcome
            if isinstance(raw_outcome, DispatchOutcome)
            else DispatchOutcome(str(raw_outcome))
        )
        return cls(
            intent_id=int(data.get("intent_id", 0)),
            outcome=outcome,
            trace_tag=data.get("trace_tag"),
            detail=data.get("detail"),
            resolved_key=data.get("resolved_key"),
            ack_source=data.get("ack_source"),
            submitted_at_ns=int(data.get("submitted_at_ns", 0) or 0),
            scheduled_fire_at_ns=data.get("scheduled_fire_at_ns"),
            pressed_at_ns=data.get("pressed_at_ns"),
            ack_at_ns=data.get("ack_at_ns"),
            estimated_latency_ms=float(data.get("estimated_latency_ms", 0.0) or 0.0),
            retries_used=int(data.get("retries_used", 0) or 0),
        )


@dataclass(frozen=True, slots=True)
class DispatcherStatus:
    state: str = "idle"
    active_intent_id: int | None = None
    pending_next_intent_id: int | None = None
    ewma_latency_ms: float = 60.0
    p50_ack_ms: float = 0.0
    p95_ack_ms: float = 0.0
    queue_hit_rate: float = 0.0
    total_submitted: int = 0
    total_confirmed: int = 0
    total_rejected: int = 0
    total_aborted: int = 0
    actionbar_slots_cached: int = 0
    policy: DispatchPolicy = DispatchPolicy()

    @classmethod
    def from_payload(cls, data: Mapping[str, Any]) -> DispatcherStatus:
        raw_policy = data.get("policy")
        policy = (
            DispatchPolicy.from_payload(raw_policy)
            if isinstance(raw_policy, Mapping)
            else DispatchPolicy()
        )
        return cls(
            state=str(data.get("state", "idle")),
            active_intent_id=data.get("active_intent_id"),
            pending_next_intent_id=data.get("pending_next_intent_id"),
            ewma_latency_ms=float(data.get("ewma_latency_ms", 60.0) or 60.0),
            p50_ack_ms=float(data.get("p50_ack_ms", 0.0) or 0.0),
            p95_ack_ms=float(data.get("p95_ack_ms", 0.0) or 0.0),
            queue_hit_rate=float(data.get("queue_hit_rate", 0.0) or 0.0),
            total_submitted=int(data.get("total_submitted", 0) or 0),
            total_confirmed=int(data.get("total_confirmed", 0) or 0),
            total_rejected=int(data.get("total_rejected", 0) or 0),
            total_aborted=int(data.get("total_aborted", 0) or 0),
            actionbar_slots_cached=int(data.get("actionbar_slots_cached", 0) or 0),
            policy=policy,
        )


@dataclass(frozen=True, slots=True)
class CombatDispatchAck:
    ok: bool
    accepted: bool
    intent_id: int | None = None
    detail: str | None = None
    receipt: DispatchReceipt | None = None

    @classmethod
    def from_payload(cls, data: Mapping[str, Any]) -> CombatDispatchAck:
        raw_receipt = data.get("receipt")
        receipt = (
            DispatchReceipt.from_payload(raw_receipt)
            if isinstance(raw_receipt, Mapping)
            else None
        )
        return cls(
            ok=bool(data.get("ok", False)),
            accepted=bool(data.get("accepted", False)),
            intent_id=data.get("intent_id"),
            detail=data.get("detail"),
            receipt=receipt,
        )


def _encode_actionbars(
    slots: Iterable[ActionBarSlotEntry | Mapping[str, Any]],
) -> list[dict[str, Any]]:
    return [
        s.to_payload() if isinstance(s, ActionBarSlotEntry) else dict(s)
        for s in slots
    ]


class CombatDispatch(CapabilityBase):
    """Typed Layer 2 write-capability facade for `combat.dispatch`."""

    DOMAIN = "combat"
    CAPABILITY = "dispatch"

    def __init__(
        self,
        client: Any,
        *,
        check_on_init: bool = True,
        check_active: bool = True,
        require_core_hub: bool = False,
    ) -> None:
        super().__init__(
            client,
            check_on_init=check_on_init,
            check_active=check_active,
            require_core_hub=require_core_hub,
        )
        self._cb_lock = Lock()
        self._receipt_callbacks: list[Callable[[DispatchReceipt], None]] = []
        self._receipt_hooked = False

    def _ensure_receipt_hook(self) -> None:
        with self._cb_lock:
            if self._receipt_hooked:
                return
            self._client.on_ext_event(CHANNEL_COMBAT_DISPATCH_RECEIPT)(self._on_receipt_event)
            self._receipt_hooked = True

    def _on_receipt_event(self, event: Any) -> None:
        payload = getattr(event, "data", None)
        if not isinstance(payload, Mapping):
            return
        try:
            receipt = DispatchReceipt.from_payload(payload)
        except Exception:
            log.exception("Failed to decode combat.dispatch.receipt payload: %r", payload)
            return
        with self._cb_lock:
            callbacks = tuple(self._receipt_callbacks)
        for cb in callbacks:
            try:
                cb(receipt)
            except Exception:
                log.exception("combat.dispatch receipt callback failed for intent %s", receipt.intent_id)

    def on_receipt(
        self, callback: Callable[[DispatchReceipt], None],
    ) -> Callable[[DispatchReceipt], None]:
        """Register an async listener for `ExtEvent("combat.dispatch.receipt")`."""
        self._ensure_receipt_hook()
        with self._cb_lock:
            self._receipt_callbacks.append(callback)
        return callback

    def configure(
        self,
        policy: DispatchPolicy | Mapping[str, Any] | None = None,
        *,
        actionbars: Sequence[ActionBarSlotEntry | Mapping[str, Any]] | None = None,
    ) -> DispatcherStatus:
        """Configure session guardrails, SQW timing, and optional actionbar snapshot."""
        pol_payload = (
            policy.to_payload()
            if isinstance(policy, DispatchPolicy)
            else (dict(policy) if policy is not None else DispatchPolicy().to_payload())
        )
        req: dict[str, Any] = {"op": "configure", "policy": pol_payload}
        if actionbars is not None:
            req["actionbars"] = _encode_actionbars(actionbars)
        data = self._adapter._request(CHANNEL_COMBAT_DISPATCH, req)
        return DispatcherStatus.from_payload(data)

    def update_actionbars(
        self, slots: Sequence[ActionBarSlotEntry | Mapping[str, Any]],
    ) -> DispatcherStatus:
        """Push an updated `character.actionbars` slot snapshot into the daemon key resolver."""
        data = self._adapter._request(
            CHANNEL_COMBAT_DISPATCH,
            {"op": "update_actionbars", "slots": _encode_actionbars(slots)},
        )
        return DispatcherStatus.from_payload(data)

    def submit(self, intent: CastIntent | Mapping[str, Any]) -> CombatDispatchAck:
        """Submit an atomic [`CastIntent`] (requires an active `interactive_session` lease)."""
        intent_payload = intent.to_payload() if isinstance(intent, CastIntent) else dict(intent)
        data = self._adapter._request(
            CHANNEL_COMBAT_DISPATCH,
            {"op": "submit", "intent": intent_payload},
        )
        return CombatDispatchAck.from_payload(data)

    def cancel(self, intent_id: int) -> CombatDispatchAck:
        """Cancel a scheduled or buffered pending intent by `intent_id`."""
        data = self._adapter._request(
            CHANNEL_COMBAT_DISPATCH,
            {"op": "cancel", "intent_id": int(intent_id)},
        )
        return CombatDispatchAck.from_payload(data)

    def abort_all(self) -> CombatDispatchAck:
        """Immediately cancel all active and pending intents owned by this client."""
        data = self._adapter._request(CHANNEL_COMBAT_DISPATCH, {"op": "abort_all"})
        return CombatDispatchAck.from_payload(data)

    def status(self) -> DispatcherStatus:
        """Fetch live dispatcher state, EWMA/p50/p95 latency, queue hit rate, and policy."""
        data = self._adapter._request(CHANNEL_COMBAT_DISPATCH, {"op": "status"})
        return DispatcherStatus.from_payload(data)


__all__ = [
    "CHANNEL_COMBAT_DISPATCH",
    "CHANNEL_COMBAT_DISPATCH_RECEIPT",
    "AckExpectation",
    "ActionBarKeyBinding",
    "ActionBarSlotEntry",
    "ActionTarget",
    "CancelGuard",
    "CastIntent",
    "CombatDispatch",
    "CombatDispatchAck",
    "DispatchOutcome",
    "DispatchPolicy",
    "DispatchReceipt",
    "DispatcherStatus",
    "FireTiming",
    "KeySpec",
]
