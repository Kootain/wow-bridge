"""Capability `combat.events` — discrete combat state, encounter, and player death events."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass

from wow_bridge.types import EventMessage

from wow_domains.base import CapabilityBase


@dataclass(frozen=True, slots=True)
class CombatStateEvent:
    entered: bool
    seq: int = 0
    lost: int = 0


@dataclass(frozen=True, slots=True)
class EncounterEvent:
    phase: str              # "start" | "end"
    encounter_id: int
    name: str
    difficulty_id: int
    success: bool | None = None
    seq: int = 0
    lost: int = 0


@dataclass(frozen=True, slots=True)
class PlayerDeadEvent:
    alive: bool
    seq: int = 0
    lost: int = 0


class CombatEvents(CapabilityBase):
    DOMAIN = "combat"
    CAPABILITY = "events"
    REQUIRED_CHANNELS = ("events",)

    def on_combat_state(self, callback: Callable[[CombatStateEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(CombatStateEvent(entered=bool(d.get("entered", False)), seq=ev.seq, lost=ev.lost))

        return self._on_event("combat.state", "combat.state", _wrapped)

    def on_encounter(self, callback: Callable[[EncounterEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(
                EncounterEvent(
                    phase=str(d.get("phase", "")),
                    encounter_id=int(d.get("encounter_id", 0)),
                    name=str(d.get("name", "")),
                    difficulty_id=int(d.get("difficulty_id", 0)),
                    success=d.get("success") if "success" in d else None,
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

        return self._on_event("combat.encounter", "encounter", _wrapped)

    def on_player_dead(self, callback: Callable[[PlayerDeadEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(PlayerDeadEvent(alive=bool(d.get("alive", True)), seq=ev.seq, lost=ev.lost))

        return self._on_event("combat.player_dead", "player.dead", _wrapped)
