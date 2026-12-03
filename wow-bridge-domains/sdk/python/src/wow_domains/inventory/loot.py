"""Capability `inventory.loot` — reliable loot item & money event subscriptions."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass

from wow_bridge.types import EventMessage

from wow_domains.base import CapabilityBase


@dataclass(frozen=True, slots=True)
class LootItemEvent:
    item_id: int
    count: int
    is_self: bool
    raw_text: str = ""
    seq: int = 0
    lost: int = 0


@dataclass(frozen=True, slots=True)
class LootMoneyEvent:
    copper: int
    raw_text: str = ""
    seq: int = 0
    lost: int = 0


class InventoryLoot(CapabilityBase):
    DOMAIN = "inventory"
    CAPABILITY = "loot"
    REQUIRED_CHANNELS = ("events",)

    def on_item(self, callback: Callable[[LootItemEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(
                LootItemEvent(
                    item_id=int(d.get("item_id", 0)),
                    count=int(d.get("count", 1)),
                    is_self=bool(d.get("is_self", True)),
                    raw_text=str(d.get("raw_text", "")),
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

        return self._on_event("inventory.loot_item", "loot.item", _wrapped)

    def on_money(self, callback: Callable[[LootMoneyEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(
                LootMoneyEvent(
                    copper=int(d.get("copper", 0)),
                    raw_text=str(d.get("raw_text", "")),
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

        return self._on_event("inventory.loot_money", "loot.money", _wrapped)
