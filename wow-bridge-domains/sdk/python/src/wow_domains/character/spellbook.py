"""Capability `character.spellbook` — learned spellbook dictionary & arbitrary spell/aura ID name resolver."""

from __future__ import annotations

from collections.abc import Callable, Iterable
from dataclasses import dataclass
from typing import Any

from wow_bridge.types import EventMessage

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class SpellbookEntry:
    spell_id: int
    name: str
    subtext: str = ""
    rank: int = 0
    is_passive: bool = False
    is_highest_rank: bool = True
    cast_time_ms: int = 0
    min_range: float = 0.0
    max_range: float = 0.0
    power_cost: int | None = None


@dataclass(frozen=True, slots=True)
class SpellbookSnapshot:
    revision: int = 0
    spells: tuple[SpellbookEntry, ...] = ()

    def by_spell_id(self, spell_id: int) -> SpellbookEntry | None:
        for entry in self.spells:
            if entry.spell_id == spell_id:
                return entry
        return None

    def by_name(self, name: str, *, highest_only: bool = True) -> SpellbookEntry | None:
        needle = name.strip().lower()
        fallback: SpellbookEntry | None = None
        for entry in self.spells:
            if entry.name.strip().lower() == needle:
                if entry.is_highest_rank or not highest_only:
                    return entry
                fallback = entry
        return fallback

    def id_to_name_map(self) -> dict[int, str]:
        return {entry.spell_id: entry.name for entry in self.spells}


class CharacterSpellbook(CapabilityBase):
    DOMAIN = "character"
    CAPABILITY = "spellbook"
    REQUIRED_CHANNELS = ("events",)

    def snapshot(
        self,
        *,
        highest_rank_only: bool = False,
        cache_policy: str = "default",
        auto_interactive: bool = False,
        timeout: float = 10.0,
    ) -> SpellbookSnapshot:
        """Fetch out-of-combat learned spellbook snapshot with cast times, ranges, and costs."""
        params: dict[str, Any] = {}
        if highest_rank_only:
            params["highest_rank_only"] = True
        data = self._query(
            "spellbook.snapshot",
            params,
            idle_timeout=timeout,
            auto_interactive=auto_interactive,
            cache_policy=cache_policy,
        )
        if not isinstance(data, dict):
            return SpellbookSnapshot()
        spells = tuple(
            _from_fields(SpellbookEntry, entry)
            for entry in (data.get("spells") or ())
            if isinstance(entry, dict)
        )
        return SpellbookSnapshot(revision=int(data.get("revision", 0) or 0), spells=spells)

    def resolve_names(
        self,
        spell_ids: Iterable[int],
        *,
        cache_policy: str = "default",
        auto_interactive: bool = False,
        timeout: float = 10.0,
    ) -> dict[int, str]:
        """Batch-resolve arbitrary spell/aura IDs (including triggered buffs/debuffs) to localized names."""
        ids = sorted({int(sid) for sid in spell_ids if int(sid) > 0})
        if not ids:
            return {}
        data = self._query(
            "spell.resolve_names",
            {"spell_ids": ids},
            idle_timeout=timeout,
            auto_interactive=auto_interactive,
            cache_policy=cache_policy,
        )
        raw_names = data.get("names") if isinstance(data, dict) else None
        if not isinstance(raw_names, dict):
            return {}
        out: dict[int, str] = {}
        for k, v in raw_names.items():
            try:
                sid = int(k)
            except (TypeError, ValueError):
                continue
            if isinstance(v, str) and v:
                out[sid] = v
        return out

    def on_changed(self, callback: Callable[[EventMessage], None]) -> Callable[[EventMessage], None]:
        """Register callback for debounced `character.spellbook_changed` invalidation events."""
        return self._on_event("character.spellbook_changed", "spellbook.changed", callback)
