"""`domain.world` facade aggregating `world.zone` and `world.nav`."""

from __future__ import annotations

from typing import Any

from wow_domains.base import DomainBase
from wow_domains.world.nav import NavState, WorldNav
from wow_domains.world.zone import WorldZone, ZoneState


class WorldDomain(DomainBase):
    DOMAIN = "world"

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
        self._zone: WorldZone | None = None
        self._nav: WorldNav | None = None

    @property
    def zone(self) -> WorldZone:
        if self._zone is None:
            self._zone = WorldZone(
                self._source,
                check_on_init=self._check_on_init,
                check_active=self._check_active,
                require_core_hub=self._require_core_hub,
            )
        return self._zone

    @property
    def nav(self) -> WorldNav:
        if self._nav is None:
            self._nav = WorldNav(
                self._source,
                check_on_init=self._check_on_init,
                check_active=self._check_active,
                require_core_hub=self._require_core_hub,
            )
        return self._nav


__all__ = ["NavState", "WorldDomain", "WorldNav", "WorldZone", "ZoneState"]
