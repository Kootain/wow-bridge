"""Capability `combat.casting` — real-time player/target casting, channeling, and empower state."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from typing import Any

from wow_bridge.types import EventMessage

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class CastingState:
    casting: bool = False
    channeling: bool = False
    empowered: bool = False
    spell_id: int = 0
    spell_name: str = ""
    start_ms: int = 0
    end_ms: int = 0
    elapsed_ms: int = 0
    remaining_ms: int = 0
    total_cast_ms: int = 0
    not_interruptible: bool = False
    is_trade_skill: bool = False
    target_casting: bool = False
    target_channeling: bool = False
    target_spell_id: int = 0
    target_spell_name: str = ""
    target_not_interruptible: bool = False

    @property
    def is_busy(self) -> bool:
        """True if player is currently casting, channeling, or empowering any spell."""
        return self.casting or self.channeling or self.empowered

    @property
    def duration_ms(self) -> int:
        if self.total_cast_ms > 0:
            return self.total_cast_ms
        if self.end_ms > self.start_ms > 0:
            return self.end_ms - self.start_ms
        return 0

    @property
    def target_is_casting(self) -> bool:
        return self.target_casting or self.target_channeling

    @classmethod
    def from_wire(cls, d: dict[str, Any] | list[Any] | tuple[Any, ...]) -> CastingState:
        """Construct the public state from the daemon's named map."""
        if not isinstance(d, dict):
            raise TypeError("expected a named domain state map")
        return _from_fields(cls, d)


@dataclass(frozen=True, slots=True)
class CastEvent:
    unit: str
    kind: str
    spell_id: int
    spell_name: str = ""
    seq: int = 0
    lost: int = 0
    received_at_ns: int = 0

    @classmethod
    def from_event(cls, ev: EventMessage) -> CastEvent:
        d = ev.data if isinstance(ev.data, dict) else {}
        ts = d.get("received_at_ns")
        received_at_ns = int(ts) if isinstance(ts, int) and ts > 0 else int(ev.received_at_ns)
        return cls(
            unit=str(d.get("unit", "player")),
            kind=str(d.get("kind", "")),
            spell_id=int(d.get("spell_id", 0)),
            spell_name=str(d.get("spell_name", "")),
            seq=ev.seq,
            lost=ev.lost,
            received_at_ns=received_at_ns,
        )


class CombatCasting(CapabilityBase):
    DOMAIN = "combat"
    CAPABILITY = "casting"
    REQUIRED_CHANNELS = ("state", "events")

    @property
    def state(self) -> CastingState | None:
        raw = self._state()
        if not isinstance(raw, dict):
            return None
        return CastingState.from_wire(raw)

    @property
    def is_casting(self) -> bool:
        st = self.state
        return st.is_busy if st is not None else False

    def on_cast(self, callback: Callable[[CastEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            callback(CastEvent.from_event(ev))

        return self._on_event("combat.cast", "cast", _wrapped)
