"""Capability `combat.log` — real-time WoW 12.x `COMBAT_LOG_MESSAGE` stream & filter metadata."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass

from wow_bridge.types import EventMessage

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class CombatLogState:
    enabled: bool = False
    restricted: bool = False
    filter_index: int = 0
    filter_name: str = ""
    source_flags: int = 0
    dest_flags: int = 0
    enabled_events_count: int = 0
    unit_icons: bool = False
    timestamp: bool = False
    full_text: bool = False
    is_temp_filter: bool = False
    unit_braces: bool = False
    spell_braces: bool = False
    item_braces: bool = False
    dropped_in_addon: int = 0
    queue_depth: int = 0
    queue_peak: int = 0
    queue_lag_ms: int = 0
    e2e_lag_ms: int = 0
    e2e_lag_p95_ms: int = 0
    lines_per_sec: int = 0
    lost_total: int = 0
    congestion: str = "ok"
    last_seq: int = 0
    available: bool = False
    complete: bool = False


@dataclass(frozen=True, slots=True)
class CombatLogEntryEvent:
    seq: int
    text: str
    wow_ms: int = 0
    lost: int = 0
    received_at_ns: int = 0


class CombatLog(CapabilityBase):
    DOMAIN = "combat"
    CAPABILITY = "log"
    REQUIRED_CHANNELS = ("state", "glyph", "events")

    @property
    def state(self) -> CombatLogState:
        raw = self._state()
        if not isinstance(raw, dict):
            return CombatLogState()
        return _from_fields(CombatLogState, raw)

    @property
    def filter_name(self) -> str:
        return self.state.filter_name

    @property
    def last_seq(self) -> int:
        return self.state.last_seq

    def on_entry(self, callback: Callable[[CombatLogEntryEvent], None]) -> Callable[[EventMessage], None]:
        """Subscribe to ordered, deduplicated combat log lines decoded from `dom_clog`."""
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(
                CombatLogEntryEvent(
                    seq=int(d.get("seq", ev.seq)),
                    text=str(d.get("text", "")),
                    wow_ms=int(d.get("wow_ms", 0)),
                    lost=int(d.get("lost", ev.lost)),
                    received_at_ns=int(d.get("received_at_ns", ev.received_at_ns)),
                )
            )

        return self._on_event("combat.log", "combat.log", _wrapped)
