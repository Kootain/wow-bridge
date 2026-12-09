"""Single-connection client for the domains daemon and its Layer 1 API."""

from __future__ import annotations

import logging
from collections import defaultdict
from collections.abc import Callable, Iterable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path
from threading import Condition, Lock, RLock
from typing import TYPE_CHECKING, Any

from wow_bridge import ConnectionClosedError, ResponseStatus, WowBridgeClient

from wow_domains.base import (
    ActionResult,
    CapabilityNotActiveError,
    CoreHubUnavailableError,
    DomainCallError,
    DomainNotLoadedError,
    WowDomainsError,
)

if TYPE_CHECKING:
    from wow_bridge import ExtEvent, ExtResponse

log = logging.getLogger(__name__)

_DOMAIN_NAMES = ("core", "combat", "world", "inventory", "auction", "social")
_ADAPTER_LOCK = Lock()
_DEPENDENCY_CODES = {"CORE_HUB_UNAVAILABLE", "DOMAIN_NOT_LOADED", "CAPABILITY_NOT_ACTIVE"}
_EXTENSION_CODES = {"NO_EXTENSION", "UNKNOWN_CHANNEL"}
_STATUS_BY_CODE = {
    **{status.value.upper(): status for status in ResponseStatus},
    "INVALID_PARAMS": ResponseStatus.BAD_PARAMS,
    "CACHE_MISS": ResponseStatus.UNREADABLE,
    "WRITE_LOCK_TIMEOUT": ResponseStatus.BUSY,
    "KILL_SWITCH_TRIGGERED": ResponseStatus.UPLINK_DISABLED,
    "READONLY_MODE": ResponseStatus.UPLINK_DISABLED,
    "TIMEOUT": ResponseStatus.TIMEOUT_UNCERTAIN,
    "CONNECTION_CLOSED": ResponseStatus.TIMEOUT_UNCERTAIN,
}


@dataclass(frozen=True, slots=True)
class DomainEvent:
    event: str
    domain: str
    capability: str
    seq: int
    lost: int
    received_at_ns: int
    data: Any
    raw: bytes


@dataclass(frozen=True, slots=True)
class DomainGetResult:
    data: Any
    from_cache: bool
    age_ms: int
    rtt_ms: float


class _DomainExtAdapter:
    def __init__(
        self,
        bridge: WowBridgeClient,
        *,
        domains: tuple[str, ...] | None = None,
        include_events: bool = True,
        push_min_interval_ms: int = 0,
        role: str | None = None,
    ) -> None:
        if not all(callable(getattr(bridge, api, None)) for api in ("ext_request", "on_ext_event", "on_reconnect")):
            raise WowDomainsError("The domains SDK requires a wow-bridge SDK with Ext protocol support.")
        self.bridge = bridge
        self._fixed_scope = domains is not None
        self._domains = domains or ()
        self._include_events = include_events
        self._push_min_interval_ms = push_min_interval_ms
        self._role = role
        self._bindings: dict[str, bool] = {}
        self._subscribed: tuple[str, ...] | None = None
        self._setup_lock = RLock()
        self._condition = Condition()
        self._sections: dict[str, dict[str, Any]] = {}
        self._epoch: int | None = None
        self._rev = 0
        self._snapshot_count = 0
        self._snapshot_rev = 0
        self._connection = self._connection_marker()
        self._callbacks: dict[str, list[Callable[[DomainEvent], None]]] = defaultdict(list)
        bridge.on_ext_event("domain.snapshot")(self._on_state)
        bridge.on_ext_event("domain.delta")(self._on_state)
        bridge.on_ext_event("domain.event")(self._on_event)
        bridge.on_reconnect(self._on_reconnect)

    @property
    def include_events(self) -> bool:
        return self._include_events

    def _connection_marker(self) -> object | None:
        if not self.bridge.connected:
            return None
        # The reconnect hook runs asynchronously after the bridge swaps the socket.
        return getattr(self.bridge, "_sock", self.bridge)

    def _reset(self) -> None:
        self._subscribed = None
        with self._condition:
            self._connection = self._connection_marker()
            self._sections = {}
            self._epoch = None
            self._rev = self._snapshot_rev = 0
            self._condition.notify_all()

    def restore(self, *, force: bool = False) -> None:
        with self._setup_lock:
            if not self.bridge.connected:
                return
            if not force and self._connection is self._connection_marker() and self._subscribed == self._domains:
                return
            self._reset()
            if self._role is not None:
                self.session("register", role=self._role)
            for app_id, auto_stop in self._bindings.items():
                self.session("bind_app", app_id=app_id, auto_stop_on_disconnect=auto_stop)
            self._subscribe()

    def _on_reconnect(self) -> None:
        try:
            self.restore(force=True)
        except (ConnectionClosedError, WowDomainsError, OSError):
            log.exception("Could not restore domains subscription after reconnect")

    def _subscribe(self) -> None:
        if self._domains == self._subscribed:
            return
        with self._condition:
            previous_count = self._snapshot_count
        result = self._request("domain.subscribe", {
            "domains": list(self._domains),
            "include_events": self._include_events,
            "push_min_interval_ms": self._push_min_interval_ms,
        })
        with self._condition:
            snapshot_received = self._condition.wait_for(
                lambda: self._snapshot_count > previous_count and self._snapshot_rev >= result["rev"],
                timeout=3.0,
            )
        if not snapshot_received:
            raise WowDomainsError("Timed out waiting for the domains subscription snapshot.")
        self._subscribed = self._domains

    def ensure_domains(self, *domains: str) -> None:
        """Merge scope when capabilities are attached to an existing Layer 1 client."""
        if self._fixed_scope:
            return
        with self._setup_lock:
            self._domains = tuple(dict.fromkeys((*self._domains, *domains)))
            if self.bridge.connected:
                if self._connection is not self._connection_marker():
                    self.restore()
                else:
                    self._subscribe()

    def state(self, domain: str, key: str) -> Any:
        with self._condition:
            if self._connection is not self._connection_marker():
                return None
            return self._sections.get(domain, {}).get(key)

    def _on_state(self, event: ExtEvent) -> None:
        payload = event.data
        if not isinstance(payload, dict):
            return
        epoch = payload["epoch_id"]
        rev = payload["rev"]
        snapshot = event.channel == "domain.snapshot"
        with self._condition:
            if self._connection is not self._connection_marker():
                return
            if rev < self._rev or (not snapshot and epoch != self._epoch):
                return
            if snapshot:
                self._sections.clear()
                self._epoch = epoch
                self._snapshot_count += 1
                self._snapshot_rev = rev
            for domain in _DOMAIN_NAMES:
                if isinstance(section := payload.get(domain), dict):
                    self._sections.setdefault(domain, {}).update(section)
            for selector in payload.get("removed", ()):
                domain, _, key = selector.partition(".")
                self._sections.get(domain, {}).pop(key, None)
            self._rev = rev
            self._condition.notify_all()

    def on_event(self, name: str, callback: Callable[[DomainEvent], None]) -> Callable[[DomainEvent], None]:
        with self._condition:
            self._callbacks[name].append(callback)
        return callback

    def _on_event(self, event: ExtEvent) -> None:
        payload = event.data
        if not isinstance(payload, dict):
            return
        with self._condition:
            if self._connection is not self._connection_marker():
                return
            callbacks = tuple(self._callbacks.get(payload["event"], ()))
        if not callbacks:
            return
        decoded = DomainEvent(
            payload["event"], payload["domain"], payload["capability"],
            payload["seq"], payload["lost"], payload["received_at_ns"], payload["data"], event.raw,
        )
        for callback in callbacks:
            try:
                callback(decoded)
            except Exception:
                log.exception("Domain event callback failed for %s", decoded.event)

    def _check_error(
        self, response: ExtResponse, method: str, *, domain: str = "", capability: str = "",
    ) -> None:
        code = response.error_code
        capability_id = f"{domain}.{capability}"
        if code == "CORE_HUB_UNAVAILABLE":
            raise CoreHubUnavailableError(capability_id)
        if code == "DOMAIN_NOT_LOADED":
            hub = self.state("core", "hub") or {}
            raise DomainNotLoadedError(domain, hub.get("loaded_domains", []), capability_id)
        if code == "CAPABILITY_NOT_ACTIVE":
            hub = self.state("core", "hub") or {}
            raise CapabilityNotActiveError(capability_id, hub.get("active_caps", []))
        if code in _EXTENSION_CODES:
            raise WowDomainsError(f"{method}: {response.error or code}. Connect to wow-domains-daemon.")
        if code == "CONNECTION_CLOSED":
            raise ConnectionClosedError(response.error or "domains connection closed")
        data_error = response.data.get("error") if isinstance(response.data, dict) else None
        error = DomainCallError(method, _STATUS_BY_CODE.get(code, ResponseStatus.FAILED),
                                response.error or data_error or code or "", response.data)
        error.error_code = code
        raise error

    def _request(self, channel: str, payload: Any = None) -> dict[str, Any]:
        response = self.bridge.ext_request(channel, payload)
        if not response.ok:
            self._check_error(response, channel)
        return response.data

    def get(
        self, domain: str, capability: str, method: str, params: Any = None, *,
        timeout: float = 10.0, cache_policy: str = "default", max_age_ms: int | None = None,
        auto_interactive: bool = False, require_active: bool = True,
    ) -> DomainGetResult:
        response = self.bridge.ext_request("domain.get", {
            "domain": domain, "capability": capability, "method": method,
            "params": {} if params is None else params,
            "cache_policy": cache_policy, "max_age_ms": max_age_ms,
            "timeout_ms": max(500, int(timeout * 1000)),
            "auto_interactive": auto_interactive, "require_active": require_active,
        }, timeout=max(0.5, timeout) + 1.0)
        if not response.ok:
            self._check_error(response, f"domain.{domain}.{method}", domain=domain, capability=capability)
        body = response.data
        return DomainGetResult(body["data"], body["from_cache"], body["age_ms"], body["rtt_ms"])

    def action(
        self, domain: str, capability: str, method: str, params: Any = None, *,
        timeout: float = 8.0, auto_interactive: bool = True, allow_hardware_click: bool = False,
        lock_timeout: float = 5.0,
    ) -> ActionResult:
        payload = {
            "domain": domain, "capability": capability, "method": method,
            "params": {} if params is None else params,
            "auto_interactive": auto_interactive, "allow_hardware_click": allow_hardware_click,
            "timeout_ms": max(500, int(timeout * 1000)), "lock_timeout_ms": max(100, int(lock_timeout * 1000)),
        }
        try:
            response = self.bridge.ext_request(
                "domain.action", payload, timeout=max(0.5, timeout) + max(0.1, lock_timeout) + 1.0,
            )
        except OSError as exc:
            # A failed socket write can follow partial delivery of the request.
            return ActionResult(False, ResponseStatus.TIMEOUT_UNCERTAIN, error=str(exc))
        code = response.error_code
        if not response.ok and (code in _DEPENDENCY_CODES or code in _EXTENSION_CODES):
            self._check_error(response, f"domain.{domain}.{method}", domain=domain, capability=capability)
        body = response.data if isinstance(response.data, dict) else {}
        default_status = ResponseStatus.OK if response.ok else ResponseStatus.FAILED
        status = _STATUS_BY_CODE.get(str(body.get("status", "")).upper(),
                                     _STATUS_BY_CODE.get(code, default_status))
        data = body.get("data", response.data)
        error = body.get("error") or response.error
        if not error and isinstance(data, dict) and data.get("error"):
            error = str(data["error"])
        return ActionResult(response.ok and body.get("ok", True), status, data, error, body.get("rtt_ms", 0.0))

    def session(self, op: str, **options: Any) -> dict[str, Any]:
        with self._setup_lock:
            result = self._request("domain.session", {"op": op, **options})
            if op == "register" and options.get("role"):
                self._role = options["role"]
            elif op == "bind_app":
                self._bindings[options["app_id"]] = options.get("auto_stop_on_disconnect", False)
            elif op == "unbind_app":
                self._bindings.pop(options["app_id"], None)
            return result

    @contextmanager
    def interactive_lease(self) -> Iterator[None]:
        with self._setup_lock:
            connection = self._connection_marker()
            self.session("acquire_interactive")
        try:
            yield
        finally:
            with self._setup_lock:
                if connection is not None and connection is self._connection_marker():
                    try:
                        self.session("release_interactive")
                    except (ConnectionClosedError, OSError):
                        log.debug("Connection closed before the Interactive lease could be released")


def _domain_adapter(client: WowDomainsClient | WowBridgeClient) -> _DomainExtAdapter:
    if isinstance(client, WowDomainsClient):
        return client._adapter
    with _ADAPTER_LOCK:
        adapter = getattr(client, "_wow_domains_adapter", None)
        if adapter is None:
            adapter = client._wow_domains_adapter = _DomainExtAdapter(client)
        return adapter


class WowDomainsClient:
    """Subscribe to domain state and access Layer 1 commands over the same TCP connection."""

    def __init__(
        self, *, client_name: str = "wow-domains-sdk", domains: Iterable[str] = ("*",),
        low_level: bool = False, discovery_path: str | Path | None = None,
        endpoint: str | None = None, token: str | None = None, auto_reconnect: bool = True,
        connect_timeout: float = 3.0, include_events: bool = True,
        push_min_interval_ms: int = 0, role: str | None = None,
    ) -> None:
        from wow_domains.auction import AuctionDomain
        from wow_domains.character import CharacterDomain
        from wow_domains.combat import CombatDomain
        from wow_domains.core import CoreDomain
        from wow_domains.inventory import InventoryDomain
        from wow_domains.social import SocialDomain
        from wow_domains.world import WorldDomain

        self.domains = tuple(dict.fromkeys((domains,) if isinstance(domains, str) else domains))
        self.low_level = low_level
        self._auction_streams_enabled = low_level
        self.bridge = WowBridgeClient(
            client_name=client_name, discovery_path=discovery_path, endpoint=endpoint, token=token,
            auto_reconnect=auto_reconnect, connect_timeout=connect_timeout, include_state=low_level,
            include_events=low_level, include_streams=low_level, include_glyph=low_level,
            include_aux_roi=False, include_status=True,
        )
        self._adapter = _DomainExtAdapter(self.bridge, domains=self.domains, role=role,
                                          include_events=include_events, push_min_interval_ms=push_min_interval_ms)
        self.bridge._wow_domains_adapter = self._adapter
        self.core = CoreDomain(self, check_on_init=False)
        self.combat = CombatDomain(self, check_on_init=False)
        self.character = CharacterDomain(self, check_on_init=False)
        self.world = WorldDomain(self, check_on_init=False)
        self.inventory = InventoryDomain(self, check_on_init=False)
        self.auction = AuctionDomain(self, check_on_init=False)
        self.social = SocialDomain(self, check_on_init=False)

    def __enter__(self) -> WowDomainsClient:
        self.connect()
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def connect(self) -> None:
        already_connected = self.bridge.connected
        if not already_connected:
            self.bridge.connect()
        try:
            self._adapter.restore(force=not already_connected)
        except BaseException:
            self.close()
            raise

    def close(self) -> None:
        self.bridge.close()

    def on_event(self, name: str, callback: Callable[[DomainEvent], None]) -> Callable[[DomainEvent], None]:
        """Register an ordered event callback on the Layer 1 reader thread."""
        return self._adapter.on_event(name, callback)

    def get(
        self, domain: str, capability: str, method: str, params: Any = None, *,
        timeout: float = 10.0, cache_policy: str = "default", max_age_ms: int | None = None,
        auto_interactive: bool = False, require_active: bool = True,
    ) -> DomainGetResult:
        """Read domain state or a query result with its daemon cache metadata."""
        return self._adapter.get(domain, capability, method, params, timeout=timeout, cache_policy=cache_policy,
                                 max_age_ms=max_age_ms, auto_interactive=auto_interactive, require_active=require_active)

    def info(self) -> dict[str, Any]:
        return self._adapter._request("domain.info")

    def session(self, op: str, **options: Any) -> dict[str, Any]:
        return self._adapter.session(op, **options)

    def enable_auction_streams(self) -> None:
        """Opt into the Layer 1 auction book stream on a high-level connection."""
        if not self._auction_streams_enabled:
            self.bridge.subscribe(namespaces=["domain.auction"], include_streams=True)
            self._auction_streams_enabled = True
