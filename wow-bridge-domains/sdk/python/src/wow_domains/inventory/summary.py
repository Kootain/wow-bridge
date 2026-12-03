"""Capability `inventory.summary` — lightweight real-time gold, bag slots, and bank state."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class SummaryState:
    copper: int = 0
    free_slots: int = 0
    total_slots: int = 0
    reagent_free: int = 0
    reagent_total: int = 0
    bank_open: bool = False
    warband_bank_open: bool = False
    guild_bank_open: bool = False

    @property
    def gold(self) -> float:
        return self.copper / 10000.0

    @classmethod
    def from_wire(cls, d: dict[str, Any] | list[Any] | tuple[Any, ...]) -> SummaryState:
        """Construct the public state from the daemon's named map."""
        if not isinstance(d, dict):
            raise TypeError("expected a named domain state map")
        return _from_fields(cls, d)


class InventorySummary(CapabilityBase):
    DOMAIN = "inventory"
    CAPABILITY = "summary"
    REQUIRED_CHANNELS = ("state",)

    @property
    def state(self) -> SummaryState | None:
        raw = self._state()
        if not isinstance(raw, dict):
            return None
        return SummaryState.from_wire(raw)
