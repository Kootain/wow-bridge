"""Capability `core.registry` — unified App control plane & global UI hub."""

from __future__ import annotations

from collections.abc import Callable
from copy import deepcopy
from dataclasses import dataclass, field
from typing import Any

from wow_bridge.types import EventMessage

from wow_domains.base import ActionResult, CapabilityBase, _check_domain_subscription, _from_fields


@dataclass(frozen=True, slots=True)
class UiPanelsState:
    ah: bool = False
    mail: bool = False
    bank: bool = False
    warband_bank: bool = False
    guild_bank: bool = False
    merchant: bool = False
    profession: bool = False
    trade: bool = False

    @classmethod
    def from_wire(cls, d: dict[str, Any] | None) -> UiPanelsState:
        return _from_fields(cls, d or {})


@dataclass(frozen=True, slots=True)
class AppSummary:
    state: str = "STOPPED"
    deps_ok: bool = True


@dataclass(frozen=True, slots=True)
class HubState:
    schema_ver: int = 1
    character: str = ""
    realm: str = ""
    combat: bool = False
    ui: UiPanelsState = field(default_factory=UiPanelsState)
    loaded_domains: tuple[str, ...] = ()
    apps: dict[str, AppSummary] = field(default_factory=dict)
    active_caps: tuple[str, ...] = ()

    @classmethod
    def from_wire(
        cls,
        d: dict[str, Any] | list[Any] | tuple[Any, ...],
        caps_d: dict[str, Any] | None = None,
        apps_d: dict[str, Any] | None = None,
        registry_d: dict[str, Any] | None = None,
    ) -> HubState:
        """Construct the public hub from the daemon's unified state map."""
        if not isinstance(d, dict):
            raise TypeError("expected a named domain state map")
        raw_apps = d.get("apps") or {}
        return _from_fields(
            cls,
            d,
            ui=UiPanelsState.from_wire(d.get("ui")),
            loaded_domains=tuple(d.get("loaded_domains") or ()),
            active_caps=tuple(d.get("active_caps") or ()),
            apps={app_id: _from_fields(AppSummary, info) for app_id, info in raw_apps.items()},
        )


@dataclass(frozen=True, slots=True)
class AppInfo:
    id: str
    name: str
    version: str
    description: str
    state: str
    deps: tuple[str, ...]
    missing_deps: tuple[str, ...]
    custom_status: str = ""
    last_error: str = ""

    @classmethod
    def from_wire(cls, d: dict[str, Any]) -> AppInfo:
        return cls(
            id=str(d.get("id", "")),
            name=str(d.get("name", "")),
            version=str(d.get("version", "")),
            description=str(d.get("description", "")),
            state=str(d.get("state", "STOPPED")),
            deps=tuple(str(x) for x in (d.get("deps") or ())),
            missing_deps=tuple(str(x) for x in (d.get("missing_deps") or ())),
            custom_status=str(d.get("custom_status", "")),
            last_error=str(d.get("last_error", "")),
        )


@dataclass(frozen=True, slots=True)
class CapabilityCatalogEntry:
    id: str
    name: str
    tier: str
    active: bool
    mounted: bool
    ref_count: int


@dataclass(frozen=True, slots=True)
class DomainCatalogEntry:
    name: str
    namespace: str
    addon_name: str
    version: int
    pending_rebuild: bool
    capabilities: tuple[CapabilityCatalogEntry, ...]

    @classmethod
    def from_wire(cls, d: dict[str, Any]) -> DomainCatalogEntry:
        caps = tuple(
            CapabilityCatalogEntry(
                id=str(c.get("id", "")),
                name=str(c.get("name", "")),
                tier=str(c.get("tier", "none")),
                active=bool(c.get("active", False)),
                mounted=bool(c.get("mounted", False)),
                ref_count=int(c.get("ref_count", 0)),
            )
            for c in (d.get("capabilities") or ())
            if isinstance(c, dict)
        )
        return cls(
            name=str(d.get("name", "")),
            namespace=str(d.get("namespace", "")),
            addon_name=str(d.get("addon_name", "")),
            version=int(d.get("version", 1)),
            pending_rebuild=bool(d.get("pending_rebuild", False)),
            capabilities=caps,
        )


class CoreRegistry(CapabilityBase):
    """Access `domain.core` hub state, app list, domain catalog, and app start/stop calls."""

    DOMAIN = "core"
    CAPABILITY = "registry"
    REQUIRED_CHANNELS = ("state", "streams")

    @property
    def hub(self) -> HubState | None:
        raw = self._state("hub")
        return HubState.from_wire(raw) if isinstance(raw, dict) else None

    @property
    def external_clients(self) -> list[dict[str, Any]]:
        """Latest server view of externally connected clients."""
        return self._observability_state("external_clients") or []

    @property
    def write_lock(self) -> dict[str, Any] | None:
        """Latest server view of the write lock and Interactive leases."""
        return self._observability_state("write_lock")

    def _observability_state(self, key: str) -> Any:
        from wow_domains.client import WowDomainsClient

        if isinstance(self._source, WowDomainsClient):
            _check_domain_subscription(self._source, "core", f"core.{key}")
        else:
            self._ensure_ready()
        return deepcopy(self._adapter.state("core", key))

    def on_app_changed(
        self, callback: Callable[[EventMessage], None]
    ) -> Callable[[EventMessage], None]:
        return self._on_event("core.app_changed", "app.changed", callback)

    def list_apps(self, *, idle_timeout: float = 2.0) -> list[AppInfo]:
        data = self._query("apps.list", idle_timeout=idle_timeout)
        raw_list = data.get("apps") if isinstance(data, dict) else []
        return [AppInfo.from_wire(x) for x in (raw_list or []) if isinstance(x, dict)]

    def catalog(self, *, idle_timeout: float = 2.0) -> list[DomainCatalogEntry]:
        data = self._query("domains.catalog", idle_timeout=idle_timeout)
        raw_list = data.get("domains") if isinstance(data, dict) else []
        return [DomainCatalogEntry.from_wire(x) for x in (raw_list or []) if isinstance(x, dict)]

    def start_app(self, app_id: str, *, idle_timeout: float = 5.0) -> ActionResult:
        return self._action("app.start", {"app_id": app_id}, idle_timeout=idle_timeout)

    def stop_app(self, app_id: str, *, idle_timeout: float = 5.0) -> ActionResult:
        return self._action("app.stop", {"app_id": app_id}, idle_timeout=idle_timeout)

    def stop_all_apps(self, *, idle_timeout: float = 5.0) -> ActionResult:
        return self._action("app.stop_all", {}, idle_timeout=idle_timeout)
