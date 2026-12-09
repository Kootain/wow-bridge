"""Capability `combat.events` — discrete combat, encounter, death, boss alert, and countdown events."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass

from wow_bridge.types import EventMessage

from wow_domains.base import CapabilityBase


@dataclass(frozen=True, slots=True)
class CombatStateEvent:
    entered: bool
    wow_ms: int = 0
    seq: int = 0
    lost: int = 0


@dataclass(frozen=True, slots=True)
class EncounterEvent:
    phase: str              # "start" | "end"
    encounter_id: int
    name: str
    difficulty_id: int
    group_size: int = 0
    success: bool | None = None
    wow_ms: int = 0
    seq: int = 0
    lost: int = 0


@dataclass(frozen=True, slots=True)
class PlayerDeadEvent:
    alive: bool
    wow_ms: int = 0
    seq: int = 0
    lost: int = 0


@dataclass(frozen=True, slots=True)
class BossAlertEvent:
    kind: str               # "raid_boss_emote" | "raid_boss_whisper" | "monster_yell" | "monster_emote"
    sender: str
    text: str
    wow_ms: int = 0
    seq: int = 0
    lost: int = 0


@dataclass(frozen=True, slots=True)
class CountdownEvent:
    timer_type: int
    duration_sec: int
    total_sec: int
    wow_ms: int = 0
    seq: int = 0
    lost: int = 0


@dataclass(frozen=True, slots=True)
class BossEngageEvent:
    active_units: tuple[str, ...] = ()
    wow_ms: int = 0
    seq: int = 0
    lost: int = 0


class CombatEvents(CapabilityBase):
    DOMAIN = "combat"
    CAPABILITY = "events"
    REQUIRED_CHANNELS = ("events",)

    def on_combat_state(self, callback: Callable[[CombatStateEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(
                CombatStateEvent(
                    entered=bool(d.get("entered", False)),
                    wow_ms=int(d.get("wow_ms", 0)),
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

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
                    group_size=int(d.get("group_size", 0)),
                    success=d.get("success") if "success" in d else None,
                    wow_ms=int(d.get("wow_ms", 0)),
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

        return self._on_event("combat.encounter", "encounter", _wrapped)

    def on_player_dead(self, callback: Callable[[PlayerDeadEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(
                PlayerDeadEvent(
                    alive=bool(d.get("alive", True)),
                    wow_ms=int(d.get("wow_ms", 0)),
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

        return self._on_event("combat.player_dead", "player.dead", _wrapped)

    def on_boss_alert(self, callback: Callable[[BossAlertEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(
                BossAlertEvent(
                    kind=str(d.get("kind", "")),
                    sender=str(d.get("sender", "")),
                    text=str(d.get("text", "")),
                    wow_ms=int(d.get("wow_ms", 0)),
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

        return self._on_event("combat.boss_alert", "boss.alert", _wrapped)

    def on_countdown(self, callback: Callable[[CountdownEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(
                CountdownEvent(
                    timer_type=int(d.get("timer_type", 0)),
                    duration_sec=int(d.get("duration_sec", 0)),
                    total_sec=int(d.get("total_sec", 0)),
                    wow_ms=int(d.get("wow_ms", 0)),
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

        return self._on_event("combat.countdown", "countdown", _wrapped)

    def on_boss_engage(self, callback: Callable[[BossEngageEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            raw_units = d.get("active_units") or ()
            units = tuple(str(u) for u in raw_units if u)
            callback(
                BossEngageEvent(
                    active_units=units,
                    wow_ms=int(d.get("wow_ms", 0)),
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

        return self._on_event("combat.boss_engage", "boss.engage", _wrapped)
