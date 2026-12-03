"""Base classes, runtime dependency verification, and shared helpers for `wow_domains`."""

from __future__ import annotations

import re
from collections.abc import Callable
from contextlib import contextmanager
from dataclasses import dataclass, fields
from typing import Any, Iterator, TypeVar

from wow_bridge.types import (
    CallResponse,
    CodecKind,
    ControlAction,
    EventMessage,
    QueryItemResponse,
    ResponseStatus,
)


class WowDomainsError(Exception):
    """Base exception for wow-bridge-domains SDK."""


class DependencyCheckError(WowDomainsError):
    """Raised when a required namespace, channel, domain addon, or capability is missing/inactive."""


class NamespaceNotSubscribedError(DependencyCheckError):
    """Raised when `WowBridgeClient` was initialized with `namespaces=[...]` omitting a required domain."""

    def __init__(self, namespace: str, subscribed: list[str], capability_id: str) -> None:
        self.namespace = namespace
        self.subscribed = list(subscribed)
        self.capability_id = capability_id
        super().__init__(
            f"Capability '{capability_id}' requires namespace '{namespace}', "
            f"which is missing from client namespaces={self.subscribed}. "
            f"Pass '{namespace}' in WowBridgeClient(namespaces=[...]) or omit namespaces to subscribe to all."
        )


class ChannelDisabledError(DependencyCheckError):
    """Raised when a capability requires a client channel flag (state/events/streams/glyph) that is False."""

    def __init__(self, channel: str, flag_name: str, capability_id: str) -> None:
        self.channel = channel
        self.flag_name = flag_name
        self.capability_id = capability_id
        super().__init__(
            f"Capability '{capability_id}' requires channel '{channel}', "
            f"but client has {flag_name}=False."
        )


class DomainNotLoadedError(DependencyCheckError):
    """Raised when `domain.core` hub reports that the target WowDomains_<Domain> addon is not loaded."""

    def __init__(self, domain: str, loaded_domains: list[str], capability_id: str) -> None:
        self.domain = domain
        self.loaded_domains = list(loaded_domains)
        self.capability_id = capability_id
        addon_hint = f"WowBridgeDomains_{domain[:1].upper()}{domain[1:]}"
        super().__init__(
            f"Capability '{capability_id}' cannot execute because domain '{domain}' is not loaded in WoW "
            f"(loaded_domains={self.loaded_domains}). Enable '{addon_hint}' in the WoW AddOns list."
        )


class CapabilityNotActiveError(DependencyCheckError):
    """Raised when `domain.core` hub reports that the required capability is inactive (RefCount == 0)."""

    def __init__(self, capability_id: str, active_caps: list[str]) -> None:
        self.capability_id = capability_id
        self.active_caps = list(active_caps)
        super().__init__(
            f"Capability '{capability_id}' is not active in WoW "
            f"(active_caps={self.active_caps}). Start an app declaring '{capability_id}' "
            f"via /wd, the in-game Control Panel, or core.registry.start_app(...)."
        )


class CoreHubUnavailableError(DependencyCheckError):
    """Raised when strict hub verification is requested but no `domain.core` hub snapshot has arrived."""

    def __init__(self, capability_id: str) -> None:
        self.capability_id = capability_id
        super().__init__(
            f"Cannot verify in-game active state for '{capability_id}': "
            f"'domain.core' hub state is unavailable. Ensure 'domain.core' is subscribed and WowDomains_Core is loaded."
        )


class DomainCallError(WowDomainsError):
    """Raised when a Query or Call returns a non-OK ResponseStatus."""

    def __init__(self, method: str, status: ResponseStatus, error: str = "", data: Any = None) -> None:
        self.method = method
        self.status = status
        self.error_code: str | None = status.name
        self.error = error
        self.data = data
        super().__init__(f"{method} failed with {status.value}" + (f": {error}" if error else ""))

    @property
    def is_timeout_uncertain(self) -> bool:
        return self.status == ResponseStatus.TIMEOUT_UNCERTAIN


@dataclass(frozen=True, slots=True)
class ActionResult:
    """Normalized return envelope for side-effecting domain Write Calls."""

    ok: bool
    status: ResponseStatus
    data: Any = None
    error: str | None = None
    rtt_ms: float = 0.0

    @property
    def is_timeout_uncertain(self) -> bool:
        return self.status == ResponseStatus.TIMEOUT_UNCERTAIN

    @classmethod
    def from_call_response(cls, resp: CallResponse) -> ActionResult:
        err = resp.error
        if not err and isinstance(resp.data, dict) and resp.data.get("error"):
            err = str(resp.data["error"])
        return cls(
            ok=resp.ok,
            status=resp.status,
            data=resp.data,
            error=err,
            rtt_ms=resp.rtt_ms,
        )


_CHANNEL_FLAG_MAP: dict[str, str] = {
    "state": "include_state",
    "events": "include_events",
    "streams": "include_streams",
    "glyph": "include_glyph",
}


def _get_sub_cfg(client: Any) -> dict[str, Any]:
    cfg = getattr(client, "_sub_cfg", None)
    return cfg if isinstance(cfg, dict) else {}


def verify_client_subscription(
    client: Any,
    namespace: str,
    capability_id: str,
    required_channels: tuple[str, ...] = (),
) -> None:
    """Verify `client` has subscribed to `namespace` and enabled all required channel flags."""
    cfg = _get_sub_cfg(client)
    namespaces = cfg.get("namespaces")
    if isinstance(namespaces, (list, tuple, set)) and len(namespaces) > 0:
        if namespace not in namespaces:
            raise NamespaceNotSubscribedError(namespace, list(namespaces), capability_id)

    for ch in required_channels:
        flag = _CHANNEL_FLAG_MAP.get(ch)
        if flag and cfg.get(flag) is False:
            raise ChannelDisabledError(ch, flag, capability_id)


_Record = TypeVar("_Record")


def _from_fields(record_type: type[_Record], data: dict[str, Any], **mapped: Any) -> _Record:
    """Map a named state into a public dataclass and ignore newly added wire fields."""
    return record_type(**{
        field.name: mapped[field.name] if field.name in mapped else data[field.name]
        for field in fields(record_type)
        if field.name in mapped or field.name in data
    })


def _check_domain_subscription(
    client: Any, domain: str, capability_id: str, required_channels: tuple[str, ...] = (),
    *, allow_state_aliases: bool = True,
) -> None:
    from wow_domains.client import WowDomainsClient

    namespace = f"domain.{domain}"
    if isinstance(client, WowDomainsClient):
        domains = client.domains
        if not (
            "*" in domains
            or domain in domains
            or capability_id in domains
            or (capability_id.endswith(".*") and any(item.startswith(f"{domain}.") for item in domains))
            or (allow_state_aliases and capability_id == "core.registry" and "core.hub" in domains)
            or (allow_state_aliases and capability_id == "auction.read" and "auction.status" in domains)
        ):
            raise NamespaceNotSubscribedError(namespace, list(domains), capability_id)
        return

    verify_client_subscription(client, namespace, capability_id, required_channels)


def verify_game_capability_active(
    client: Any,
    domain: str,
    capability_id: str,
    *,
    require_hub: bool = False,
) -> None:
    """Verify readiness against the daemon's decoded hub snapshot."""
    if domain == "core":
        return

    from wow_domains.client import _domain_adapter

    adapter = _domain_adapter(client)
    hub = adapter.state("core", "hub")
    if hub is None and require_hub:
        hub = adapter.get("core", "registry", "state", timeout=3.0, require_active=False).data
    if not isinstance(hub, dict):
        if require_hub:
            raise CoreHubUnavailableError(capability_id)
        return

    loaded = hub.get("loaded_domains")
    if isinstance(loaded, list) and domain not in loaded:
        raise DomainNotLoadedError(domain, loaded, capability_id)

    active = hub.get("active_caps")
    if isinstance(active, list) and capability_id not in active:
        raise CapabilityNotActiveError(capability_id, active)


class CapabilityBase:
    """Base class for a single domain capability facade."""

    DOMAIN: str = ""
    CAPABILITY: str = ""
    REQUIRED_CHANNELS: tuple[str, ...] = ()

    def __init__(
        self,
        client: Any,
        *,
        check_on_init: bool = True,
        check_active: bool = True,
        require_core_hub: bool = False,
    ) -> None:
        if not self.DOMAIN or not self.CAPABILITY:
            raise ValueError(f"{type(self).__name__} must define DOMAIN and CAPABILITY")

        from wow_domains.client import _domain_adapter

        self._source = client
        self._check_active = check_active
        self._require_core_hub = require_core_hub
        if check_on_init:
            self.check_subscription()
        self._adapter = _domain_adapter(client)
        self._client = self._adapter.bridge
        if check_on_init:
            self._ensure_subscription()

    @property
    def namespace(self) -> str:
        return f"domain.{self.DOMAIN}"

    @property
    def capability_id(self) -> str:
        return f"{self.DOMAIN}.{self.CAPABILITY}"

    @property
    def _app(self) -> Any:
        return self._client.app(self.namespace)

    def check_subscription(self) -> None:
        _check_domain_subscription(self._source, self.DOMAIN, self.capability_id, self.REQUIRED_CHANNELS)

    def assert_ready(self, *, require_hub: bool = True) -> None:
        """Explicit preflight check verifying subscription and in-game active state."""
        self.check_subscription()
        self._ensure_subscription()
        verify_game_capability_active(self._source, self.DOMAIN, self.capability_id, require_hub=require_hub)

    def _ensure_subscription(self) -> None:
        self._adapter.ensure_domains("core", self.DOMAIN)

    def _ensure_ready(self) -> None:
        self.check_subscription()
        self._ensure_subscription()
        if self._check_active:
            verify_game_capability_active(
                self._source, self.DOMAIN, self.capability_id, require_hub=self._require_core_hub,
            )

    def _state(self, key: str | None = None) -> Any:
        self._ensure_ready()
        return self._adapter.state(self.DOMAIN, key or self.CAPABILITY)

    def _query(
        self,
        method: str,
        params: Any = None,
        *,
        idle_timeout: float,
        auto_interactive: bool = False,
        cache_policy: str = "default",
    ) -> Any:
        self.check_subscription()
        self._ensure_subscription()
        if self._check_active and self._require_core_hub:
            verify_game_capability_active(self._source, self.DOMAIN, self.capability_id, require_hub=True)
        return self._adapter.get(
            self.DOMAIN, self.CAPABILITY, method, params, timeout=idle_timeout,
            auto_interactive=auto_interactive, cache_policy=cache_policy, require_active=self._check_active,
        ).data

    def _action(
        self,
        method: str,
        params: Any = None,
        *,
        idle_timeout: float,
        auto_interactive: bool = True,
        allow_hardware_click: bool = False,
    ) -> ActionResult:
        self.check_subscription()
        self._ensure_subscription()
        return self._adapter.action(
            self.DOMAIN, self.CAPABILITY, method, params, timeout=idle_timeout,
            auto_interactive=auto_interactive, allow_hardware_click=allow_hardware_click,
        )

    def _on_domain_event(
        self, name: str, callback: Callable[[Any], None],
    ) -> Callable[[Any], None]:
        self._ensure_ready()
        _check_domain_subscription(self._source, self.DOMAIN, self.capability_id, allow_state_aliases=False)
        if not self._adapter.include_events:
            raise ChannelDisabledError("events", "include_events", self.capability_id)
        return self._adapter.on_event(name, callback)

    def _on_event(
        self, name: str, topic: str, callback: Callable[[EventMessage], None],
    ) -> Callable[[EventMessage], None]:
        """Adapt a daemon event to the public event shape used by existing callbacks."""
        def dispatch(event: Any) -> None:
            callback(EventMessage(
                ns=self.namespace, name=topic, ns_id=0, topic_id=0, seq=event.seq,
                lost=event.lost, received_at_ns=event.received_at_ns,
                codec=CodecKind.MINIPACK, raw=b"", data=event.data,
            ))

        self._on_domain_event(name, dispatch)
        return callback

    def _unwrap_query(self, resp: QueryItemResponse, method: str) -> Any:
        if not resp.ok:
            err = resp.error or (resp.data.get("error") if isinstance(resp.data, dict) else "") or ""
            raise DomainCallError(f"{self.namespace}.{method}", resp.status, str(err), resp.data)
        return resp.data


class DomainBase:
    """Base class for a domain facade aggregating its capabilities."""

    DOMAIN: str = ""

    def __init__(
        self,
        client: Any,
        *,
        check_on_init: bool = True,
        check_active: bool = True,
        require_core_hub: bool = False,
    ) -> None:
        if not self.DOMAIN:
            raise ValueError(f"{type(self).__name__} must define DOMAIN")

        from wow_domains.client import _domain_adapter

        self._source = client
        self._check_on_init = check_on_init
        self._check_active = check_active
        self._require_core_hub = require_core_hub
        if check_on_init:
            _check_domain_subscription(client, self.DOMAIN, f"{self.DOMAIN}.*")
        self._adapter = _domain_adapter(client)
        self._client = self._adapter.bridge
        if check_on_init:
            self._adapter.ensure_domains("core", self.DOMAIN)

    @property
    def namespace(self) -> str:
        return f"domain.{self.DOMAIN}"


def required_namespaces(*items: type[DomainBase] | type[CapabilityBase] | DomainBase | CapabilityBase) -> list[str]:
    """Compute deduplicated `namespaces=[...]` list required for the given Domain/Capability classes or instances."""
    seen: list[str] = []
    for item in items:
        dom = getattr(item, "DOMAIN", "")
        if dom:
            ns = f"domain.{dom}"
            if ns not in seen:
                seen.append(ns)
    return seen


@contextmanager
def interactive_session(client: Any) -> Iterator[None]:
    """Hold a daemon-managed Interactive lease for the duration of the context."""
    from wow_bridge import WowBridgeClient
    from wow_domains.client import WowDomainsClient, _domain_adapter

    if isinstance(client, (WowBridgeClient, WowDomainsClient)) or hasattr(client, "ext_request"):
        with _domain_adapter(client).interactive_lease():
            yield
        return

    # Legacy test doubles may only implement the low-level Control API.
    client.control(ControlAction.SET_INTERACTIVE)
    try:
        yield
    finally:
        client.control(ControlAction.SET_READONLY)


_DUR_RE = re.compile(r"^\s*(\d+(?:\.\d+)?)\s*([smhd]?)\s*$", re.IGNORECASE)


def parse_duration_text(text: str | None) -> float | None:
    """Convert WoW compact duration text ('12s', '2.5m', '1h', '1.4') into seconds."""
    if not text:
        return None
    m = _DUR_RE.match(text)
    if not m:
        return None
    val = float(m.group(1))
    unit = m.group(2).lower()
    if unit == "m":
        return val * 60.0
    if unit == "h":
        return val * 3600.0
    if unit == "d":
        return val * 86400.0
    return val


def parse_int_or_none(text: str | None) -> int | None:
    """Parse a Glyph-decoded integer string (ignoring commas/whitespace) or return None."""
    if text is None:
        return None
    cleaned = text.strip().replace(",", "")
    if not cleaned:
        return None
    try:
        return int(cleaned)
    except ValueError:
        try:
            return int(float(cleaned))
        except ValueError:
            return None
