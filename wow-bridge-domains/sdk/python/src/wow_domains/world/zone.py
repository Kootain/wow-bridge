"""Capability `world.zone` — low-frequency map, zone, and instance environment state."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class ZoneState:
    map_id: int = 0
    zone: str = ""
    subzone: str = ""
    instance_name: str = ""
    instance_type: str = "none"
    difficulty_id: int = 0
    resting: bool = False
    indoors: bool = False

    @property
    def in_instance(self) -> bool:
        return self.instance_type not in ("", "none")

    @classmethod
    def from_wire(cls, d: dict[str, Any] | list[Any] | tuple[Any, ...]) -> ZoneState:
        """Construct the public state from the daemon's named map."""
        if not isinstance(d, dict):
            raise TypeError("expected a named domain state map")
        return _from_fields(cls, d)


class WorldZone(CapabilityBase):
    DOMAIN = "world"
    CAPABILITY = "zone"
    REQUIRED_CHANNELS = ("state",)

    @property
    def state(self) -> ZoneState | None:
        raw = self._state()
        if not isinstance(raw, dict):
            return None
        return ZoneState.from_wire(raw)
