"""`domain.core` facade."""

from __future__ import annotations

from typing import Any

from wow_domains.base import DomainBase
from wow_domains.core.registry import (
    AppInfo,
    AppSummary,
    CapabilityCatalogEntry,
    CoreRegistry,
    DomainCatalogEntry,
    HubState,
    UiPanelsState,
)


class CoreDomain(DomainBase):
    DOMAIN = "core"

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
        self._registry: CoreRegistry | None = None

    @property
    def registry(self) -> CoreRegistry:
        if self._registry is None:
            self._registry = CoreRegistry(
                self._source,
                check_on_init=self._check_on_init,
                check_active=self._check_active,
                require_core_hub=self._require_core_hub,
            )
        return self._registry


__all__ = [
    "AppInfo",
    "AppSummary",
    "CapabilityCatalogEntry",
    "CoreDomain",
    "CoreRegistry",
    "DomainCatalogEntry",
    "HubState",
    "UiPanelsState",
]
