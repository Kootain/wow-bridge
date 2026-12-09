"""Capability `combat.boss` — real-time `boss1..5` vitals, target, casting, and auras."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any

from wow_domains.base import CapabilityBase, _from_fields
from wow_domains.combat.auras import AuraEntry, AuraGroupSnapshot


@dataclass(frozen=True, slots=True)
class BossCastInfo:
    kind: str = "cast"              # "cast" | "channel"
    spell_name: str = ""
    remaining_sec: float | None = None
    remaining_text: str = ""
    not_interruptible: bool | None = None


@dataclass(frozen=True, slots=True)
class BossUnitState:
    unit: str
    index: int
    exists: bool = True
    dead: bool = False
    name: str = ""
    target_name: str = ""
    raid_target_icon: int = 0
    hp: int | None = None
    hp_max: int | None = None
    power: int | None = None
    power_max: int | None = None
    power_type: int = 0
    alt_power: int | None = None
    alt_power_max: int | None = None
    casting: BossCastInfo | None = None
    buffs: AuraGroupSnapshot = AuraGroupSnapshot()
    debuffs: AuraGroupSnapshot = AuraGroupSnapshot()

    @property
    def hp_pct(self) -> float | None:
        if self.hp is None or self.hp_max is None or self.hp_max <= 0:
            return None
        return (self.hp / self.hp_max) * 100.0

    @property
    def power_pct(self) -> float | None:
        if self.power is None or self.power_max is None or self.power_max <= 0:
            return None
        return (self.power / self.power_max) * 100.0


@dataclass(frozen=True, slots=True)
class BossesState:
    bosses: tuple[BossUnitState, ...] = ()
    available: bool = False
    complete: bool = False
    wow_ms: int = 0

    def by_unit(self, unit: str) -> BossUnitState | None:
        for b in self.bosses:
            if b.unit == unit:
                return b
        return None

    def by_name(self, name: str, *, exact: bool = False) -> BossUnitState | None:
        needle = name.strip().lower()
        for b in self.bosses:
            cand = b.name.strip().lower()
            if (cand == needle) if exact else (needle in cand):
                return b
        return None


def _parse_aura_group(raw: dict[str, Any] | None) -> AuraGroupSnapshot:
    if not isinstance(raw, dict):
        return AuraGroupSnapshot()
    entries = tuple(_from_fields(AuraEntry, e) for e in (raw.get("entries") or ()) if isinstance(e, dict))
    return _from_fields(AuraGroupSnapshot, raw, entries=entries)


def _parse_boss_unit(raw: dict[str, Any]) -> BossUnitState:
    cast_raw = raw.get("casting")
    casting = _from_fields(BossCastInfo, cast_raw) if isinstance(cast_raw, dict) else None
    return _from_fields(
        BossUnitState,
        raw,
        casting=casting,
        buffs=_parse_aura_group(raw.get("buffs")),
        debuffs=_parse_aura_group(raw.get("debuffs")),
    )


class CombatBoss(CapabilityBase):
    DOMAIN = "combat"
    CAPABILITY = "boss"
    REQUIRED_CHANNELS = ("state", "glyph")

    @property
    def state(self) -> BossesState:
        raw = self._state()
        if not isinstance(raw, dict):
            return BossesState()
        bosses = tuple(_parse_boss_unit(b) for b in (raw.get("bosses") or ()) if isinstance(b, dict))
        return _from_fields(BossesState, raw, bosses=bosses)

    @property
    def bosses(self) -> tuple[BossUnitState, ...]:
        return self.state.bosses

    def boss(self, unit_or_index: str | int = 1) -> BossUnitState | None:
        unit = f"boss{unit_or_index}" if isinstance(unit_or_index, int) else unit_or_index
        return self.state.by_unit(unit)
