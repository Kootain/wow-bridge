"""Read synchronized player and target buffs and debuffs."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class AuraEntry:
    name: str
    stacks: int | None = None
    remaining_sec: float | None = None
    remaining_text: str = ""


@dataclass(frozen=True, slots=True)
class AuraGroupSnapshot:
    entries: tuple[AuraEntry, ...] = ()
    available: bool = False
    complete: bool = False

    def has(self, name: str, *, exact: bool = False) -> bool | None:
        """Tri-state check: True (definitely present), False (definitely absent), None (unknown/incomplete)."""
        if not self.available:
            return None
        needle = name.strip().lower()
        for entry in self.entries:
            cand = entry.name.strip().lower()
            if (cand == needle) if exact else (needle in cand):
                return True
        return False if self.complete else None

    def find(self, name: str, *, exact: bool = False) -> AuraEntry | None:
        needle = name.strip().lower()
        for entry in self.entries:
            cand = entry.name.strip().lower()
            if (cand == needle) if exact else (needle in cand):
                return entry
        return None


@dataclass(frozen=True, slots=True)
class AuraState:
    player_buffs: AuraGroupSnapshot = AuraGroupSnapshot()
    player_debuffs: AuraGroupSnapshot = AuraGroupSnapshot()
    target_buffs: AuraGroupSnapshot = AuraGroupSnapshot()
    target_debuffs: AuraGroupSnapshot = AuraGroupSnapshot()
    target_own_debuffs: AuraGroupSnapshot = AuraGroupSnapshot()


class CombatAuras(CapabilityBase):
    DOMAIN = "combat"
    CAPABILITY = "auras"
    REQUIRED_CHANNELS = ("glyph",)

    @staticmethod
    def _group(data: dict[str, Any] | None) -> AuraGroupSnapshot:
        if data is None:
            return AuraGroupSnapshot()
        entries = tuple(_from_fields(AuraEntry, entry) for entry in data.get("entries", ()))
        return _from_fields(AuraGroupSnapshot, data, entries=entries)

    @property
    def state(self) -> AuraState:
        raw = self._state()
        if not isinstance(raw, dict):
            return AuraState()
        return AuraState(
            player_buffs=self._group(raw.get("player_buffs")),
            player_debuffs=self._group(raw.get("player_debuffs")),
            target_buffs=self._group(raw.get("target_buffs")),
            target_debuffs=self._group(raw.get("target_debuffs")),
            target_own_debuffs=self._group(raw.get("target_own_debuffs")),
        )

    def has_player_buff(self, name: str, *, exact: bool = False) -> bool | None:
        return self.state.player_buffs.has(name, exact=exact)

    def has_player_debuff(self, name: str, *, exact: bool = False) -> bool | None:
        return self.state.player_debuffs.has(name, exact=exact)

    def has_target_buff(self, name: str, *, exact: bool = False) -> bool | None:
        return self.state.target_buffs.has(name, exact=exact)

    def has_target_debuff(self, name: str, *, exact: bool = False) -> bool | None:
        return self.state.target_debuffs.has(name, exact=exact)

    def has_target_own_debuff(self, name: str, *, exact: bool = False) -> bool | None:
        return self.state.target_own_debuffs.has(name, exact=exact)
