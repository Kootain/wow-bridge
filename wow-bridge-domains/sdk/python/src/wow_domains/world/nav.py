"""Capability `world.nav` — high-frequency player position, facing, and movement state."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class NavState:
    pos_x: float | None = None      # 0.0 .. 100.0 map percentage, None if unavailable
    pos_y: float | None = None      # 0.0 .. 100.0 map percentage, None if unavailable
    facing: float | None = None     # radians (0 .. 2*pi), None if unavailable
    speed: float = 0.0              # yards / sec
    moving: bool = False
    mounted: bool = False
    flying: bool = False
    skyriding: bool = False
    swimming: bool = False
    falling: bool = False

    @classmethod
    def from_wire(cls, d: dict[str, Any] | list[Any] | tuple[Any, ...]) -> NavState:
        """Construct the public state from the daemon's named map."""
        if not isinstance(d, dict):
            raise TypeError("expected a named domain state map")
        return _from_fields(cls, d)


class WorldNav(CapabilityBase):
    DOMAIN = "world"
    CAPABILITY = "nav"
    REQUIRED_CHANNELS = ("state",)

    @property
    def state(self) -> NavState | None:
        raw = self._state()
        if not isinstance(raw, dict):
            return None
        return NavState.from_wire(raw)
