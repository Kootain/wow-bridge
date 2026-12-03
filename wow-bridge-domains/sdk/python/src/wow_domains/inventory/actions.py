"""Capability `inventory.actions` — guarded atomic bag/bank/item actions."""

from __future__ import annotations

from wow_domains.base import ActionResult, CapabilityBase


class InventoryActions(CapabilityBase):
    DOMAIN = "inventory"
    CAPABILITY = "actions"
    REQUIRED_CHANNELS = ()

    def sort_bags(self, *, idle_timeout: float = 5.0) -> ActionResult:
        return self._action("bags.sort", {}, idle_timeout=idle_timeout)

    def move_item(
        self,
        *,
        from_bag: int,
        from_slot: int,
        to_bag: int,
        to_slot: int,
        expected_item_id: int,
        split_qty: int | None = None,
        idle_timeout: float = 5.0,
    ) -> ActionResult:
        params: dict[str, int] = {
            "from_bag": int(from_bag),
            "from_slot": int(from_slot),
            "to_bag": int(to_bag),
            "to_slot": int(to_slot),
            "expected_item_id": int(expected_item_id),
        }
        if split_qty is not None:
            params["split_qty"] = int(split_qty)
        return self._action("item.move", params, idle_timeout=idle_timeout)

    def deposit_reagents(self, *, idle_timeout: float = 5.0) -> ActionResult:
        return self._action("bank.deposit_reagents", {}, idle_timeout=idle_timeout)

    def transfer_bank(
        self,
        *,
        bag: int,
        slot: int,
        expected_item_id: int,
        idle_timeout: float = 5.0,
    ) -> ActionResult:
        return self._action(
            "bank.transfer",
            {
                "bag": int(bag),
                "slot": int(slot),
                "expected_item_id": int(expected_item_id),
            },
            idle_timeout=idle_timeout,
        )

    def use_item(
        self,
        *,
        bag: int,
        slot: int,
        expected_item_id: int,
        allow_hardware_click: bool = True,
        idle_timeout: float = 8.0,
    ) -> ActionResult:
        return self._action(
            "item.use",
            {
                "bag": int(bag),
                "slot": int(slot),
                "expected_item_id": int(expected_item_id),
            },
            allow_hardware_click=allow_hardware_click,
            idle_timeout=idle_timeout,
        )
