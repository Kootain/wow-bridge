"""Capability `social.group` — read-only party/raid roster, roles, markers, and ready checks."""

from __future__ import annotations

import re
from collections.abc import Callable
from dataclasses import dataclass
from typing import Any

from wow_bridge.types import EventMessage

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class GroupMember:
    unit: str
    name: str
    short_name: str = ""
    subgroup: int = 1
    class_file: str = ""
    role: str = "NONE"          # "TANK" | "HEALER" | "DAMAGER" | "NONE"
    raid_role: str = "NONE"     # "MAINTANK" | "MAINASSIST" | "NONE"
    rank: int = 0               # 2 = leader, 1 = assistant, 0 = member
    online: bool = True
    dead: bool = False
    raid_target_icon: int = 0   # 0 = none, 1..8 = star..skull
    guid: str = ""


@dataclass(frozen=True, slots=True)
class MarkedUnit:
    icon: int
    unit: str
    name: str = ""
    hostile: bool = False
    dead: bool = False
    hp: int | None = None
    hp_max: int | None = None

    @property
    def hp_pct(self) -> float | None:
        if self.hp is None or self.hp_max is None or self.hp_max <= 0:
            return None
        return (self.hp / self.hp_max) * 100.0


@dataclass(frozen=True, slots=True)
class GroupState:
    in_group: bool = False
    in_raid: bool = False
    size: int = 0
    is_leader: bool = False
    is_assistant: bool = False
    roster_rev: int = 0
    roster_synced: bool = False
    updated_wow_ms: int = 0
    members: tuple[GroupMember, ...] = ()
    raid_targets: dict[str, int] = None  # type: ignore[assignment]
    marked_units: tuple[MarkedUnit, ...] = ()

    def __post_init__(self) -> None:
        if self.raid_targets is None:
            object.__setattr__(self, "raid_targets", {})

    def by_unit(self, unit: str) -> GroupMember | None:
        for m in self.members:
            if m.unit == unit:
                return m
        return None

    def unit_for_icon(self, icon: int) -> str | None:
        """Return the unit token (`party3`, `raid1`, `nameplate3`, `target`, `focus`, ...) holding `icon` (1..8)."""
        for u in self.marked_units:
            if u.icon == icon:
                return u.unit
        for unit, idx in self.raid_targets.items():
            if idx == icon:
                return unit
        return None

    def marked_by_icon(self, icon: int) -> MarkedUnit | None:
        """Return the [`MarkedUnit`] currently holding raid target `icon` (1..8), if any."""
        for u in self.marked_units:
            if u.icon == icon:
                return u
        return None

    def icon_for_unit(self, unit: str) -> int:
        """Return the raid target icon (`1..8`, or `0` if none) currently on `unit`."""
        return int(self.raid_targets.get(unit, 0))

    def by_name(self, name: str) -> GroupMember | None:
        needle = name.strip()
        for m in self.members:
            if m.name == needle or m.short_name == needle:
                return m
        return None

    def match_wildcard_name(self, pattern: str) -> list[GroupMember]:
        """Match a name possibly containing `?` placeholders (from out-of-charset glyph gaps)."""
        trimmed = pattern.strip()
        if not trimmed:
            return []
        if "?" not in trimmed:
            hit = self.by_name(trimmed)
            return [hit] if hit is not None else []
        regex_str = "^" + ".+".join(re.escape(part) for part in trimmed.split("?")) + "$"
        rx = re.compile(regex_str)
        return [m for m in self.members if rx.match(m.name) or rx.match(m.short_name)]


@dataclass(frozen=True, slots=True)
class GroupChangedEvent:
    in_group: bool = False
    in_raid: bool = False
    size: int = 0
    roster_rev: int = 0
    reason: str = ""
    wow_ms: int = 0
    seq: int = 0
    lost: int = 0


@dataclass(frozen=True, slots=True)
class RaidTargetChangedEvent:
    targets: dict[str, int] = None  # type: ignore[assignment]
    wow_ms: int = 0
    seq: int = 0
    lost: int = 0

    def __post_init__(self) -> None:
        if self.targets is None:
            object.__setattr__(self, "targets", {})


@dataclass(frozen=True, slots=True)
class ReadyCheckEvent:
    phase: str = ""             # "start" | "confirm" | "finished"
    initiator: str = ""
    duration_sec: int = 0
    unit: str = ""
    name: str = ""
    ready: bool | None = None
    wow_ms: int = 0
    seq: int = 0
    lost: int = 0


def _parse_group_state(raw: dict[str, Any]) -> GroupState:
    members = tuple(
        _from_fields(GroupMember, m)
        for m in (raw.get("members") or ())
        if isinstance(m, dict)
    )
    marked_units = tuple(
        _from_fields(MarkedUnit, mu)
        for mu in (raw.get("marked_units") or ())
        if isinstance(mu, dict)
    )
    raw_rt = raw.get("raid_targets")
    raid_targets: dict[str, int] = (
        {str(k): int(v) for k, v in raw_rt.items() if isinstance(v, (int, float)) and 1 <= int(v) <= 8}
        if isinstance(raw_rt, dict)
        else {}
    )
    for m in members:
        if 1 <= m.raid_target_icon <= 8 and m.unit not in raid_targets:
            raid_targets[m.unit] = m.raid_target_icon
    for mu in marked_units:
        if 1 <= mu.icon <= 8 and mu.unit and mu.unit not in raid_targets:
            raid_targets[mu.unit] = mu.icon
    return _from_fields(GroupState, raw, members=members, raid_targets=raid_targets, marked_units=marked_units)


class SocialGroup(CapabilityBase):
    DOMAIN = "social"
    CAPABILITY = "group"
    REQUIRED_CHANNELS = ("state", "events")

    @property
    def state(self) -> GroupState:
        raw = self._state()
        if not isinstance(raw, dict):
            return GroupState()
        return _parse_group_state(raw)

    @property
    def members_list(self) -> tuple[GroupMember, ...]:
        return self.state.members

    def members(
        self,
        *,
        cache_policy: str = "default",
        auto_interactive: bool = False,
        timeout: float = 5.0,
    ) -> GroupState:
        """Explicitly query the full party/raid member snapshot via `group.members`."""
        data = self._query(
            "group.members",
            {},
            idle_timeout=timeout,
            auto_interactive=auto_interactive,
            cache_policy=cache_policy,
        )
        if not isinstance(data, dict):
            return GroupState()
        return _parse_group_state(data)

    def on_changed(self, callback: Callable[[GroupChangedEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(
                GroupChangedEvent(
                    in_group=bool(d.get("in_group", False)),
                    in_raid=bool(d.get("in_raid", False)),
                    size=int(d.get("size", 0)),
                    roster_rev=int(d.get("roster_rev", 0)),
                    reason=str(d.get("reason", "")),
                    wow_ms=int(d.get("wow_ms", 0)),
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

        return self._on_event("social.group_changed", "group.changed", _wrapped)

    def on_raid_target_changed(
        self, callback: Callable[[RaidTargetChangedEvent], None],
    ) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            raw_targets = d.get("targets")
            targets = (
                {str(k): int(v) for k, v in raw_targets.items()}
                if isinstance(raw_targets, dict)
                else {}
            )
            callback(
                RaidTargetChangedEvent(
                    targets=targets,
                    wow_ms=int(d.get("wow_ms", 0)),
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

        return self._on_event("social.raid_target_changed", "raid_target.changed", _wrapped)

    def on_ready_check(self, callback: Callable[[ReadyCheckEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(
                ReadyCheckEvent(
                    phase=str(d.get("phase", "")),
                    initiator=str(d.get("initiator", "")),
                    duration_sec=int(d.get("duration_sec", 0)),
                    unit=str(d.get("unit", "")),
                    name=str(d.get("name", "")),
                    ready=d.get("ready") if "ready" in d else None,
                    wow_ms=int(d.get("wow_ms", 0)),
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

        return self._on_event("social.ready_check", "ready_check", _wrapped)
