"""Capability `combat.meter` — real-time combat `session_id` tracking and post-combat Damage Meter queries."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from typing import Any

from wow_bridge.types import EventMessage

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class MeterState:
    available: bool = False
    in_combat: bool = False
    cvar_enabled: bool = False
    current_session_id: int = 0
    last_completed_session_id: int = 0
    session_count: int = 0
    current_session_name: str = ""


@dataclass(frozen=True, slots=True)
class MeterUpdatedEvent:
    current_session_id: int = 0
    last_completed_session_id: int = 0
    session_count: int = 0
    in_combat: bool = False
    reason: str = ""
    seq: int = 0
    lost: int = 0


@dataclass(frozen=True, slots=True)
class MeterResetEvent:
    reset: bool = True
    seq: int = 0
    lost: int = 0


@dataclass(frozen=True, slots=True)
class MeterSessionInfo:
    session_id: int
    name: str = ""
    duration_sec: float | None = None


@dataclass(frozen=True, slots=True)
class MeterSessionsResult:
    available: bool = False
    failure_reason: str = ""
    in_combat: bool = False
    current_session_id: int = 0
    last_completed_session_id: int = 0
    sessions: tuple[MeterSessionInfo, ...] = ()


@dataclass(frozen=True, slots=True)
class MeterSpellUnitDetail:
    unit_name: str = ""
    unit_class_file: str = ""
    classification: str = ""
    is_pet: bool = False
    is_mob: bool = False
    amount: float = 0.0


@dataclass(frozen=True, slots=True)
class MeterSpellEntry:
    spell_id: int = 0
    spell_name: str = ""
    total_amount: float = 0.0
    amount_per_second: float = 0.0
    overkill_amount: float = 0.0
    creature_name: str = ""
    is_avoidable: bool = False
    is_deadly: bool = False
    details: MeterSpellUnitDetail | None = None


@dataclass(frozen=True, slots=True)
class MeterSourceEntry:
    source_guid: str = ""
    source_creature_id: int | None = None
    name: str = ""
    class_file: str = ""
    total_amount: float = 0.0
    amount_per_second: float = 0.0
    is_local_player: bool = False
    death_recap_id: int = 0
    death_time_sec: float = 0.0
    classification: str = ""
    display_type: int = 0
    faction_group: str = ""
    spells: tuple[MeterSpellEntry, ...] = ()


@dataclass(frozen=True, slots=True)
class MeterSessionResult:
    session_id: int | None = None
    session_type: str = "current"
    meter_type: str = "damage_done"
    meter_type_id: int = 0
    total_amount: float = 0.0
    max_amount: float = 0.0
    duration_sec: float | None = None
    sources: tuple[MeterSourceEntry, ...] = ()

    @property
    def local_player(self) -> MeterSourceEntry | None:
        for src in self.sources:
            if src.is_local_player:
                return src
        return None


@dataclass(frozen=True, slots=True)
class MeterSourceResult:
    session_id: int | None = None
    session_type: str = "current"
    meter_type: str = "damage_done"
    meter_type_id: int = 0
    source_guid: str = ""
    source_creature_id: int | None = None
    total_amount: float = 0.0
    max_amount: float = 0.0
    spells: tuple[MeterSpellEntry, ...] = ()


@dataclass(frozen=True, slots=True)
class MeterSummaryResult:
    session_id: int | None = None
    session_type: str = "current"
    duration_sec: float | None = None
    metrics: dict[str, MeterSessionResult] = None  # type: ignore[assignment]

    def __post_init__(self) -> None:
        if self.metrics is None:
            object.__setattr__(self, "metrics", {})


def _parse_spell_entry(raw: dict[str, Any]) -> MeterSpellEntry:
    det_raw = raw.get("details")
    details = _from_fields(MeterSpellUnitDetail, det_raw) if isinstance(det_raw, dict) else None
    return _from_fields(MeterSpellEntry, raw, details=details)


def _parse_source_entry(raw: dict[str, Any]) -> MeterSourceEntry:
    spells = tuple(
        _parse_spell_entry(sp)
        for sp in (raw.get("spells") or ())
        if isinstance(sp, dict)
    )
    return _from_fields(MeterSourceEntry, raw, spells=spells)


def _parse_session_result(raw: dict[str, Any]) -> MeterSessionResult:
    sources = tuple(
        _parse_source_entry(src)
        for src in (raw.get("sources") or ())
        if isinstance(src, dict)
    )
    return _from_fields(MeterSessionResult, raw, sources=sources)


class CombatMeter(CapabilityBase):
    DOMAIN = "combat"
    CAPABILITY = "meter"
    REQUIRED_CHANNELS = ("state", "events")

    @property
    def state(self) -> MeterState:
        """Real-time ReadOnly state readable at any moment (including in combat)."""
        raw = self._state()
        if not isinstance(raw, dict):
            return MeterState()
        return _from_fields(MeterState, raw)

    @property
    def current_session_id(self) -> int:
        """Active or most-recent combat `session_id` (0 if none recorded yet)."""
        return self.state.current_session_id

    @property
    def last_completed_session_id(self) -> int:
        """Most recently finished combat `session_id` (0 if none completed yet)."""
        return self.state.last_completed_session_id

    def sessions(
        self,
        *,
        cache_policy: str = "default",
        auto_interactive: bool = False,
        timeout: float = 5.0,
    ) -> MeterSessionsResult:
        """Query the full list of available Damage Meter combat sessions (works in or out of combat)."""
        data = self._query(
            "meter.sessions",
            {},
            idle_timeout=timeout,
            auto_interactive=auto_interactive,
            cache_policy=cache_policy,
        )
        if not isinstance(data, dict):
            return MeterSessionsResult()
        items = tuple(
            _from_fields(MeterSessionInfo, item)
            for item in (data.get("sessions") or ())
            if isinstance(item, dict)
        )
        return _from_fields(MeterSessionsResult, data, sessions=items)

    def session(
        self,
        *,
        session_id: int | None = None,
        session_type: str = "current",
        meter_type: str | int = "damage_done",
        include_spells: bool = False,
        player_only: bool = False,
        limit: int = 0,
        cache_policy: str = "default",
        auto_interactive: bool = False,
        timeout: float = 8.0,
    ) -> MeterSessionResult:
        """Query post-combat aggregated Damage Meter statistics for a session and metric type."""
        params: dict[str, Any] = {
            "session_type": session_type,
            "meter_type": meter_type,
        }
        if session_id is not None and session_id > 0:
            params["session_id"] = int(session_id)
        if include_spells:
            params["include_spells"] = True
        if player_only:
            params["player_only"] = True
        if limit > 0:
            params["limit"] = int(limit)

        data = self._query(
            "meter.session",
            params,
            idle_timeout=timeout,
            auto_interactive=auto_interactive,
            cache_policy=cache_policy,
        )
        if not isinstance(data, dict):
            return MeterSessionResult()
        return _parse_session_result(data)

    def source(
        self,
        *,
        session_id: int | None = None,
        session_type: str = "current",
        meter_type: str | int = "damage_done",
        source_guid: str | None = None,
        source_creature_id: int | None = None,
        local_player: bool = False,
        cache_policy: str = "default",
        auto_interactive: bool = False,
        timeout: float = 8.0,
    ) -> MeterSourceResult:
        """Query post-combat per-spell and per-target breakdown for one unit (defaults to local player)."""
        params: dict[str, Any] = {
            "session_type": session_type,
            "meter_type": meter_type,
        }
        if session_id is not None and session_id > 0:
            params["session_id"] = int(session_id)
        if source_guid:
            params["source_guid"] = source_guid
        if source_creature_id is not None and source_creature_id > 0:
            params["source_creature_id"] = int(source_creature_id)
        if local_player:
            params["local_player"] = True

        data = self._query(
            "meter.source",
            params,
            idle_timeout=timeout,
            auto_interactive=auto_interactive,
            cache_policy=cache_policy,
        )
        if not isinstance(data, dict):
            return MeterSourceResult()
        spells = tuple(
            _parse_spell_entry(sp)
            for sp in (data.get("spells") or ())
            if isinstance(sp, dict)
        )
        return _from_fields(MeterSourceResult, data, spells=spells)

    def summary(
        self,
        *,
        session_id: int | None = None,
        session_type: str = "current",
        types: tuple[str, ...] | list[str] | None = None,
        player_only: bool = False,
        include_spells: bool = False,
        limit: int = 0,
        cache_policy: str = "default",
        auto_interactive: bool = False,
        timeout: float = 10.0,
    ) -> MeterSummaryResult:
        """Query a multi-metric post-combat summary in a single RPC."""
        params: dict[str, Any] = {"session_type": session_type}
        if session_id is not None and session_id > 0:
            params["session_id"] = int(session_id)
        if types:
            params["types"] = list(types)
        if player_only:
            params["player_only"] = True
        if include_spells:
            params["include_spells"] = True
        if limit > 0:
            params["limit"] = int(limit)

        data = self._query(
            "meter.summary",
            params,
            idle_timeout=timeout,
            auto_interactive=auto_interactive,
            cache_policy=cache_policy,
        )
        if not isinstance(data, dict):
            return MeterSummaryResult()
        raw_metrics = data.get("metrics")
        metrics: dict[str, MeterSessionResult] = {}
        if isinstance(raw_metrics, dict):
            for k, v in raw_metrics.items():
                if isinstance(v, dict):
                    metrics[str(k)] = _parse_session_result(v)
        return _from_fields(MeterSummaryResult, data, metrics=metrics)

    def on_updated(self, callback: Callable[[MeterUpdatedEvent], None]) -> Callable[[EventMessage], None]:
        """Subscribe to `combat.meter_updated` events (session_id transitions & combat completion)."""
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(
                MeterUpdatedEvent(
                    current_session_id=int(d.get("current_session_id", 0)),
                    last_completed_session_id=int(d.get("last_completed_session_id", 0)),
                    session_count=int(d.get("session_count", 0)),
                    in_combat=bool(d.get("in_combat", False)),
                    reason=str(d.get("reason", "")),
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

        return self._on_event("combat.meter_updated", "meter.updated", _wrapped)

    def on_reset(self, callback: Callable[[MeterResetEvent], None]) -> Callable[[EventMessage], None]:
        """Subscribe to `combat.meter_reset` events."""
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(MeterResetEvent(reset=bool(d.get("reset", True)), seq=ev.seq, lost=ev.lost))

        return self._on_event("combat.meter_reset", "meter.reset", _wrapped)
