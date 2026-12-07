"""Read synchronized global, spell, and equipped/actionbar item cooldowns."""

from __future__ import annotations

from dataclasses import dataclass

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class CooldownEntry:
    tag: str                         # numeric spell_id string or "i:<item_id>"
    spell_id: int | None
    name: str
    remaining_sec: float | None
    remaining_text: str = ""
    charges: int | None = None
    kind: str = "spell"              # "spell" | "item"
    item_id: int | None = None

    @property
    def id(self) -> int | None:
        return self.item_id if self.kind == "item" else self.spell_id

    @property
    def on_cooldown(self) -> bool:
        return True


@dataclass(frozen=True, slots=True)
class CooldownsState:
    gcd_remaining_sec: float | None = None
    gcd_remaining_text: str = ""
    spells: tuple[CooldownEntry, ...] = ()
    available: bool = False
    complete: bool = False

    @property
    def on_gcd(self) -> bool:
        return self.gcd_remaining_sec is not None and self.gcd_remaining_sec > 0.0

    @property
    def items(self) -> tuple[CooldownEntry, ...]:
        """Subset of active cooldown entries representing items/trinkets/consumables."""
        return tuple(entry for entry in self.spells if entry.kind == "item")

    def by_spell_id(self, spell_id: int) -> CooldownEntry | None:
        for entry in self.spells:
            if entry.kind == "spell" and entry.spell_id == spell_id:
                return entry
        return None

    def by_item_id(self, item_id: int) -> CooldownEntry | None:
        for entry in self.spells:
            if entry.kind == "item" and entry.item_id == item_id:
                return entry
        return None

    def by_name(self, name: str, *, exact: bool = False) -> CooldownEntry | None:
        needle = name.strip().lower()
        for entry in self.spells:
            cand = entry.name.strip().lower()
            if (cand == needle) if exact else (needle in cand):
                return entry
        return None

    def is_on_cooldown(self, spell_id_or_name: int | str) -> bool | None:
        """Tri-state check: True (definitely on CD), False (definitely ready), None (glyph incomplete)."""
        if not self.available:
            return None
        hit = (
            self.by_spell_id(spell_id_or_name)
            if isinstance(spell_id_or_name, int)
            else self.by_name(spell_id_or_name)
        )
        if hit is not None:
            return True
        return False if self.complete else None

    def spell_remaining_sec(self, spell_id_or_name: int | str) -> float | None:
        """Tri-state remaining cooldown in seconds (0.0 if definitely ready, None if incomplete)."""
        if not self.available:
            return None
        hit = (
            self.by_spell_id(spell_id_or_name)
            if isinstance(spell_id_or_name, int)
            else self.by_name(spell_id_or_name)
        )
        if hit is not None:
            return hit.remaining_sec
        return 0.0 if self.complete else None

    def is_item_on_cooldown(self, item_id: int) -> bool | None:
        """Tri-state item cooldown check: True (on CD), False (ready), None (glyph incomplete)."""
        if not self.available:
            return None
        if self.by_item_id(item_id) is not None:
            return True
        return False if self.complete else None

    def item_remaining_sec(self, item_id: int) -> float | None:
        """Tri-state item remaining cooldown in seconds (0.0 if definitely ready, None if incomplete)."""
        if not self.available:
            return None
        hit = self.by_item_id(item_id)
        if hit is not None:
            return hit.remaining_sec
        return 0.0 if self.complete else None


class CombatCooldowns(CapabilityBase):
    DOMAIN = "combat"
    CAPABILITY = "cooldowns"
    REQUIRED_CHANNELS = ("glyph",)

    @property
    def state(self) -> CooldownsState:
        raw = self._state()
        if not isinstance(raw, dict):
            return CooldownsState()
        spells = tuple(_from_fields(CooldownEntry, entry) for entry in raw.get("spells", ()))
        return _from_fields(CooldownsState, raw, spells=spells)
