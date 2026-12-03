"""Capability `inventory.items` — bag/bank/equipment/currency snapshots & change events."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from typing import Any, Literal

from wow_bridge.types import EventMessage

from wow_domains.base import CapabilityBase


@dataclass(frozen=True, slots=True)
class BagItem:
    bag: int
    slot: int
    item_id: int
    count: int = 1
    quality: int = 1
    ilvl: int = 0
    bound: bool = False
    locked: bool = False

    @classmethod
    def from_wire(cls, d: dict[str, Any]) -> BagItem:
        return cls(
            bag=int(d.get("bag", 0)),
            slot=int(d.get("slot", 0)),
            item_id=int(d.get("item_id", 0)),
            count=int(d.get("count", 1)),
            quality=int(d.get("quality", 1)),
            ilvl=int(d.get("ilvl", 0)),
            bound=bool(d.get("bound", False)),
            locked=bool(d.get("locked", False)),
        )


@dataclass(frozen=True, slots=True)
class EquipmentSlot:
    slot_id: int
    item_id: int
    ilvl: int = 0
    durability: int = 0
    max_durability: int = 0

    @classmethod
    def from_wire(cls, d: dict[str, Any]) -> EquipmentSlot:
        return cls(
            slot_id=int(d.get("slot_id", 0)),
            item_id=int(d.get("item_id", 0)),
            ilvl=int(d.get("ilvl", 0)),
            durability=int(d.get("durability", 0)),
            max_durability=int(d.get("max_durability", 0)),
        )


@dataclass(frozen=True, slots=True)
class EquipmentSnapshot:
    avg_ilvl: float = 0.0
    equipped_ilvl: float = 0.0
    slots: tuple[EquipmentSlot, ...] = ()


@dataclass(frozen=True, slots=True)
class CurrencyInfo:
    id: int
    name: str
    quantity: int
    max_qty: int = 0
    weekly_earned: int = 0


@dataclass(frozen=True, slots=True)
class InventoryChangedEvent:
    source: str
    revision: int
    seq: int = 0
    lost: int = 0


class InventoryItems(CapabilityBase):
    DOMAIN = "inventory"
    CAPABILITY = "items"
    REQUIRED_CHANNELS = ("events",)

    def on_changed(self, callback: Callable[[InventoryChangedEvent], None]) -> Callable[[EventMessage], None]:
        def _wrapped(ev: EventMessage) -> None:
            d = ev.data if isinstance(ev.data, dict) else {}
            callback(
                InventoryChangedEvent(
                    source=str(d.get("source", "")),
                    revision=int(d.get("revision", 0)),
                    seq=ev.seq,
                    lost=ev.lost,
                )
            )

        return self._on_event("inventory.changed", "changed", _wrapped)

    def bags_snapshot(self, *, idle_timeout: float = 3.0) -> list[BagItem]:
        data = self._query("bags.snapshot", idle_timeout=idle_timeout)
        rows = data.get("bags") if isinstance(data, dict) else []
        return [BagItem.from_wire(x) for x in (rows or []) if isinstance(x, dict)]

    def item_counts(
        self,
        item_ids: list[int],
        *,
        include_bank: bool = False,
        include_warband: bool = False,
        idle_timeout: float = 2.0,
    ) -> dict[int, int]:
        data = self._query(
            "bags.item_count",
            {
                "item_ids": [int(i) for i in item_ids],
                "include_bank": include_bank,
                "include_warband": include_warband,
            },
            idle_timeout=idle_timeout,
        )
        raw_counts = data.get("counts") if isinstance(data, dict) else {}
        return {int(k): int(v) for k, v in (raw_counts or {}).items()}

    def bank_snapshot(
        self,
        scope: Literal["character", "warband", "guild"] = "character",
        *,
        idle_timeout: float = 3.0,
    ) -> list[BagItem]:
        data = self._query("bank.snapshot", {"scope": scope}, idle_timeout=idle_timeout)
        rows = data.get("items") if isinstance(data, dict) else []
        return [BagItem.from_wire(x) for x in (rows or []) if isinstance(x, dict)]

    def equipment_snapshot(self, *, idle_timeout: float = 2.0) -> EquipmentSnapshot:
        data = self._query("equipment.snapshot", idle_timeout=idle_timeout)
        if not isinstance(data, dict):
            return EquipmentSnapshot()
        slots = tuple(
            EquipmentSlot.from_wire(x) for x in (data.get("slots") or []) if isinstance(x, dict)
        )
        return EquipmentSnapshot(
            avg_ilvl=float(data.get("avg_ilvl", 0.0)),
            equipped_ilvl=float(data.get("equipped_ilvl", 0.0)),
            slots=slots,
        )

    def currencies(
        self,
        currency_ids: list[int] | None = None,
        *,
        idle_timeout: float = 2.0,
    ) -> list[CurrencyInfo]:
        params = {"currency_ids": [int(c) for c in currency_ids]} if currency_ids is not None else {}
        data = self._query("currencies.list", params, idle_timeout=idle_timeout)
        rows = data.get("currencies") if isinstance(data, dict) else []
        return [
            CurrencyInfo(
                id=int(x.get("id", 0)),
                name=str(x.get("name", "")),
                quantity=int(x.get("quantity", 0)),
                max_qty=int(x.get("max_qty", 0)),
                weekly_earned=int(x.get("weekly_earned", 0)),
            )
            for x in (rows or [])
            if isinstance(x, dict)
        ]
