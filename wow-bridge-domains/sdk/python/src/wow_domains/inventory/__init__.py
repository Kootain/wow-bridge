"""`domain.inventory` facade aggregating summary, items, loot, and actions."""

from __future__ import annotations

from typing import Any

from wow_domains.base import DomainBase
from wow_domains.inventory.actions import InventoryActions
from wow_domains.inventory.items import (
    BagItem,
    CurrencyInfo,
    EquipmentSlot,
    EquipmentSnapshot,
    InventoryChangedEvent,
    InventoryItems,
)
from wow_domains.inventory.loot import InventoryLoot, LootItemEvent, LootMoneyEvent
from wow_domains.inventory.summary import InventorySummary, SummaryState


class InventoryDomain(DomainBase):
    DOMAIN = "inventory"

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
        self._summary: InventorySummary | None = None
        self._items: InventoryItems | None = None
        self._loot: InventoryLoot | None = None
        self._actions: InventoryActions | None = None

    def _cap_kwargs(self) -> dict[str, bool]:
        return {
            "check_on_init": self._check_on_init,
            "check_active": self._check_active,
            "require_core_hub": self._require_core_hub,
        }

    @property
    def summary(self) -> InventorySummary:
        if self._summary is None:
            self._summary = InventorySummary(self._source, **self._cap_kwargs())
        return self._summary

    @property
    def items(self) -> InventoryItems:
        if self._items is None:
            self._items = InventoryItems(self._source, **self._cap_kwargs())
        return self._items

    @property
    def loot(self) -> InventoryLoot:
        if self._loot is None:
            self._loot = InventoryLoot(self._source, **self._cap_kwargs())
        return self._loot

    @property
    def actions(self) -> InventoryActions:
        if self._actions is None:
            self._actions = InventoryActions(self._source, **self._cap_kwargs())
        return self._actions


__all__ = [
    "BagItem",
    "CurrencyInfo",
    "EquipmentSlot",
    "EquipmentSnapshot",
    "InventoryActions",
    "InventoryChangedEvent",
    "InventoryDomain",
    "InventoryItems",
    "InventoryLoot",
    "InventorySummary",
    "LootItemEvent",
    "LootMoneyEvent",
    "SummaryState",
]
