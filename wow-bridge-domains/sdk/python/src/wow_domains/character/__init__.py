"""`domain.character` facade aggregating profile, spellbook, and actionbars."""

from __future__ import annotations

from typing import Any

from wow_domains.base import DomainBase
from wow_domains.character.actionbars import (
    ActionBarsSnapshot,
    ActionSlotEntry,
    CharacterActionBars,
    KeyBinding,
)
from wow_domains.character.profile import (
    CharacterProfile,
    CharacterProfileSnapshot,
    EquippedItemEntry,
    TalentEntry,
)
from wow_domains.character.spellbook import (
    CharacterSpellbook,
    SpellbookEntry,
    SpellbookSnapshot,
)


class CharacterDomain(DomainBase):
    DOMAIN = "character"

    def __init__(
        self,
        client: Any,
        *,
        check_on_init: bool = True,
        check_active: bool = True,
        require_core_hub: bool = False,
    ) -> None:
        super().__init__(
            client,
            check_on_init=check_on_init,
            check_active=check_active,
            require_core_hub=require_core_hub,
        )
        self._profile: CharacterProfile | None = None
        self._spellbook: CharacterSpellbook | None = None
        self._actionbars: CharacterActionBars | None = None

    def _cap_kwargs(self) -> dict[str, bool]:
        return {
            "check_on_init": self._check_on_init,
            "check_active": self._check_active,
            "require_core_hub": self._require_core_hub,
        }

    @property
    def profile(self) -> CharacterProfile:
        if self._profile is None:
            self._profile = CharacterProfile(self._source, **self._cap_kwargs())
        return self._profile

    @property
    def spellbook(self) -> CharacterSpellbook:
        if self._spellbook is None:
            self._spellbook = CharacterSpellbook(self._source, **self._cap_kwargs())
        return self._spellbook

    @property
    def actionbars(self) -> CharacterActionBars:
        if self._actionbars is None:
            self._actionbars = CharacterActionBars(self._source, **self._cap_kwargs())
        return self._actionbars


__all__ = [
    "ActionBarsSnapshot",
    "ActionSlotEntry",
    "CharacterActionBars",
    "CharacterDomain",
    "CharacterProfile",
    "CharacterProfileSnapshot",
    "CharacterSpellbook",
    "EquippedItemEntry",
    "KeyBinding",
    "SpellbookEntry",
    "SpellbookSnapshot",
    "TalentEntry",
]
