"""Capability `character.profile` — out-of-combat identity, talents, equipment, and haste snapshot."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from typing import Any

from wow_bridge.types import EventMessage

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class TalentEntry:
    tab_idx: int
    talent_idx: int
    name: str
    rank: int
    max_rank: int
    spell_id: int | None = None


@dataclass(frozen=True, slots=True)
class EquippedItemEntry:
    slot_id: int
    item_id: int
    name: str = ""
    is_usable: bool = False
    use_spell_id: int | None = None


@dataclass(frozen=True, slots=True)
class CharacterProfileSnapshot:
    name: str = ""
    realm: str = ""
    class_file: str = ""
    class_name: str = ""
    spec_id: int = 0
    spec_name: str = ""
    race_file: str = ""
    level: int = 0
    spell_haste_pct: float = 0.0
    base_gcd_sec: float = 1.5
    talents: tuple[TalentEntry, ...] = ()
    equipment: tuple[EquippedItemEntry, ...] = ()

    def equipped_by_slot(self, slot_id: int) -> EquippedItemEntry | None:
        for item in self.equipment:
            if item.slot_id == slot_id:
                return item
        return None

    @property
    def usable_equipment(self) -> tuple[EquippedItemEntry, ...]:
        return tuple(item for item in self.equipment if item.is_usable)

    def talent_rank(self, name_or_spell_id: str | int) -> int:
        if isinstance(name_or_spell_id, int):
            for t in self.talents:
                if t.spell_id == name_or_spell_id:
                    return t.rank
            return 0
        needle = name_or_spell_id.strip().lower()
        for t in self.talents:
            if t.name.strip().lower() == needle:
                return t.rank
        return 0


class CharacterProfile(CapabilityBase):
    DOMAIN = "character"
    CAPABILITY = "profile"
    REQUIRED_CHANNELS = ("events",)

    def snapshot(
        self,
        *,
        include_unlearned: bool = False,
        cache_policy: str = "default",
        auto_interactive: bool = False,
        timeout: float = 10.0,
    ) -> CharacterProfileSnapshot:
        """Fetch out-of-combat character identity, talents, equipment, and haste snapshot."""
        params: dict[str, Any] = {}
        if include_unlearned:
            params["include_unlearned"] = True
        data = self._query(
            "profile.snapshot",
            params,
            idle_timeout=timeout,
            auto_interactive=auto_interactive,
            cache_policy=cache_policy,
        )
        if not isinstance(data, dict):
            return CharacterProfileSnapshot()
        talents = tuple(
            _from_fields(TalentEntry, entry)
            for entry in (data.get("talents") or ())
            if isinstance(entry, dict)
        )
        equipment = tuple(
            _from_fields(EquippedItemEntry, entry)
            for entry in (data.get("equipment") or ())
            if isinstance(entry, dict)
        )
        return _from_fields(
            CharacterProfileSnapshot,
            data,
            talents=talents,
            equipment=equipment,
        )

    def on_changed(self, callback: Callable[[EventMessage], None]) -> Callable[[EventMessage], None]:
        """Register callback for debounced `character.profile_changed` invalidation events."""
        return self._on_event("character.profile_changed", "profile.changed", callback)
