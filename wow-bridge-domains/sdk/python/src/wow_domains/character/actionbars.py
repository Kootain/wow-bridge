"""Capability `character.actionbars` — out-of-combat action bar slots and `wb-input`-aligned keybindings."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from typing import Any

from wow_bridge.types import EventMessage

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class KeyBinding:
    key: str
    modifiers: tuple[str, ...] = ()
    raw: str = ""
    dispatchable: bool = True
    reject_reason: str | None = None

    def label(self) -> str:
        if not self.modifiers:
            return self.key.upper()
        mods = "+".join(m.capitalize() for m in self.modifiers)
        return f"{mods}+{self.key.upper()}"

    def to_payload(self) -> dict[str, Any]:
        out: dict[str, Any] = {
            "raw": self.raw or "+".join((*self.modifiers, self.key)),
            "key": self.key,
            "modifiers": list(self.modifiers),
            "dispatchable": self.dispatchable,
        }
        if self.reject_reason is not None:
            out["reject_reason"] = self.reject_reason
        return out


@dataclass(frozen=True, slots=True)
class ActionSlotEntry:
    slot: int
    kind: str  # "spell" | "item" | "macro" | "equipmentset" | "other"
    id: int | None = None
    name: str = ""
    resolved_spell_id: int | None = None
    resolved_item_id: int | None = None
    macro_body: str | None = None
    has_stopcasting: bool = False
    bindings: tuple[KeyBinding, ...] = ()
    page_or_bar: str = ""

    @property
    def dispatchable_bindings(self) -> tuple[KeyBinding, ...]:
        return tuple(b for b in self.bindings if b.dispatchable)

    def to_payload(self) -> dict[str, Any]:
        return {
            "slot": int(self.slot),
            "kind": self.kind,
            "id": self.id,
            "name": self.name,
            "resolved_spell_id": self.resolved_spell_id,
            "resolved_item_id": self.resolved_item_id,
            "macro_body": self.macro_body,
            "has_stopcasting": bool(self.has_stopcasting),
            "bindings": [b.to_payload() for b in self.bindings],
            "page_or_bar": self.page_or_bar,
        }


@dataclass(frozen=True, slots=True)
class ActionBarsSnapshot:
    revision: int = 0
    slots: tuple[ActionSlotEntry, ...] = ()

    def find_spell(self, spell_id: int, *, prefer_stopcasting: bool = False) -> ActionSlotEntry | None:
        if prefer_stopcasting:
            for entry in self.slots:
                if entry.has_stopcasting and (entry.id == spell_id or entry.resolved_spell_id == spell_id):
                    return entry
        for entry in self.slots:
            if entry.kind == "spell" and entry.id == spell_id:
                return entry
        for entry in self.slots:
            if entry.resolved_spell_id == spell_id:
                return entry
        return None

    def find_item(self, item_id: int) -> ActionSlotEntry | None:
        for entry in self.slots:
            if entry.kind == "item" and entry.id == item_id:
                return entry
        for entry in self.slots:
            if entry.resolved_item_id == item_id:
                return entry
        return None

    def find_macro(self, macro_name: str) -> ActionSlotEntry | None:
        needle = macro_name.strip().lower()
        for entry in self.slots:
            if entry.kind == "macro" and entry.name.strip().lower() == needle:
                return entry
        return None

    def non_dispatchable_warnings(self) -> tuple[tuple[ActionSlotEntry, KeyBinding], ...]:
        """Return `(slot, binding)` pairs whose physical binding cannot be dispatched by `wb-input`."""
        warnings: list[tuple[ActionSlotEntry, KeyBinding]] = []
        for entry in self.slots:
            for binding in entry.bindings:
                if not binding.dispatchable:
                    warnings.append((entry, binding))
        return tuple(warnings)


def _decode_binding(raw: dict[str, Any]) -> KeyBinding:
    mods = tuple(str(m) for m in (raw.get("modifiers") or ()))
    return _from_fields(KeyBinding, raw, modifiers=mods)


def _decode_slot(raw: dict[str, Any]) -> ActionSlotEntry:
    bindings = tuple(
        _decode_binding(b)
        for b in (raw.get("bindings") or ())
        if isinstance(b, dict)
    )
    return _from_fields(ActionSlotEntry, raw, bindings=bindings)


class CharacterActionBars(CapabilityBase):
    DOMAIN = "character"
    CAPABILITY = "actionbars"
    REQUIRED_CHANNELS = ("events",)

    def snapshot(
        self,
        *,
        cache_policy: str = "default",
        auto_interactive: bool = False,
        timeout: float = 10.0,
    ) -> ActionBarsSnapshot:
        """Fetch out-of-combat action bar slots & normalized keybindings (auto-synced to `combat.dispatch`)."""
        data = self._query(
            "actionbars.snapshot",
            {},
            idle_timeout=timeout,
            auto_interactive=auto_interactive,
            cache_policy=cache_policy,
        )
        if not isinstance(data, dict):
            return ActionBarsSnapshot()
        slots = tuple(
            _decode_slot(entry)
            for entry in (data.get("slots") or ())
            if isinstance(entry, dict)
        )
        return ActionBarsSnapshot(revision=int(data.get("revision", 0) or 0), slots=slots)

    def on_changed(self, callback: Callable[[EventMessage], None]) -> Callable[[EventMessage], None]:
        """Register callback for debounced `character.actionbars_changed` invalidation events."""
        return self._on_event("character.actionbars_changed", "actionbars.changed", callback)
