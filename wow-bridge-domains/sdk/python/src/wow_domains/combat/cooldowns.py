"""Read synchronized global and spell cooldowns."""

from __future__ import annotations

from dataclasses import dataclass

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class CooldownEntry:
    tag: str                         # numeric spell_id string
    spell_id: int | None
    name: str
    remaining_sec: float | None
    remaining_text: str = ""
    charges: int | None = None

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

    def by_spell_id(self, spell_id: int) -> CooldownEntry | None:
        for entry in self.spells:
            if entry.spell_id == spell_id:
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
