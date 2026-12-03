"""Shared fake `WowBridgeClient` test double for offline `wow_domains` unit tests."""

from __future__ import annotations

from collections.abc import Callable
from typing import Any

from wow_bridge.types import (
    CallResponse,
    CodecKind,
    DaemonStatus,
    EventMessage,
    ExtEvent,
    ExtResponse,
    GlyphModuleState,
    QueryItemResponse,
    ResponseStatus,
)


class FakeAppHandle:
    def __init__(self, client: FakeBridgeClient, namespace: str) -> None:
        self._client = client
        self.namespace = namespace

    def state(self, name: str) -> Any | None:
        return self._client._states.get((self.namespace, name))

    def on_event(self, name: str) -> Callable[[Callable[[EventMessage], None]], Callable[[EventMessage], None]]:
        def decorator(fn: Callable[[EventMessage], None]) -> Callable[[EventMessage], None]:
            self._client._event_cbs.setdefault((self.namespace, name), []).append(fn)
            return fn

        return decorator

    def on_stream(self, name: str) -> Callable[[Callable[[Any], None]], Callable[[Any], None]]:
        def decorator(fn: Callable[[Any], None]) -> Callable[[Any], None]:
            self._client._stream_cbs.setdefault((self.namespace, name), []).append(fn)
            return fn

        return decorator

    def query(self, method: str, params: Any = None, **_: Any) -> QueryItemResponse:
        self._client.recorded_queries.append((self.namespace, method, params))
        handler = self._client._query_handlers.get((self.namespace, method))
        if handler is None:
            return QueryItemResponse(
                ns=self.namespace,
                method=method,
                status=ResponseStatus.NO_HANDLER,
                codec=CodecKind.MINIPACK,
                raw=b"",
                data=None,
                error="no handler",
            )
        return handler(params)

    def call(self, method: str, params: Any = None, **kwargs: Any) -> CallResponse:
        self._client.recorded_calls.append((self.namespace, method, params, kwargs))
        handler = self._client._call_handlers.get((self.namespace, method))
        if handler is None:
            return CallResponse(
                status=ResponseStatus.NO_HANDLER,
                codec=CodecKind.MINIPACK,
                raw=b"",
                data=None,
                error="no handler",
            )
        return handler(params, kwargs)


class FakeBridgeClient:
    def __init__(
        self,
        *,
        namespaces: list[str] | None = None,
        include_state: bool = True,
        include_events: bool = True,
        include_streams: bool = True,
        include_glyph: bool = True,
    ) -> None:
        self._sub_cfg: dict[str, Any] = {
            "namespaces": list(namespaces) if namespaces else [],
            "include_state": include_state,
            "include_events": include_events,
            "include_streams": include_streams,
            "include_glyph": include_glyph,
        }
        self._states: dict[tuple[str, str], Any] = {}
        self._event_cbs: dict[tuple[str, str], list[Callable[[EventMessage], None]]] = {}
        self._stream_cbs: dict[tuple[str, str], list[Callable[[Any], None]]] = {}
        self._query_handlers: dict[tuple[str, str], Callable[[Any], QueryItemResponse]] = {}
        self._call_handlers: dict[tuple[str, str], Callable[[Any, dict[str, Any]], CallResponse]] = {}
        self._apps: dict[str, FakeAppHandle] = {}
        self.glyph_available: bool = True
        self._glyph_modules: dict[str, GlyphModuleState] = {}
        self.recorded_queries: list[tuple[str, str, Any]] = []
        self.recorded_calls: list[tuple[str, str, Any, dict[str, Any]]] = []
        self.control_actions: list[Any] = []

    def app(self, namespace: str) -> FakeAppHandle:
        if namespace not in self._apps:
            self._apps[namespace] = FakeAppHandle(self, namespace)
        return self._apps[namespace]

    def glyph_module(self, mod_id: str) -> GlyphModuleState | None:
        return self._glyph_modules.get(mod_id)

    def control(self, action: Any) -> None:
        self.control_actions.append(action)

    # Test helpers
    def set_state(self, ns: str, name: str, data: Any) -> None:
        self._states[(ns, name)] = data

    def set_hub(
        self,
        *,
        loaded_domains: list[str],
        active_caps: list[str],
        ui: dict[str, bool] | None = None,
        apps: dict[str, dict[str, Any]] | None = None,
    ) -> None:
        self.set_state(
            "domain.core",
            "hub",
            {
                "schema_ver": 1,
                "character": "Tester",
                "realm": "Illidan",
                "combat": False,
                "ui": ui or {},
                "loaded_domains": loaded_domains,
                "apps": apps or {},
                "active_caps": active_caps,
            },
        )

    def set_glyph(self, mod_id: str, rows: list[list[str | None]], *, complete: bool = True) -> None:
        self._glyph_modules[mod_id] = GlyphModuleState(
            mod_id=mod_id,
            complete=complete,
            rows=tuple(tuple(r) for r in rows),
        )

    def emit_stream(self, ns: str, name: str, data: Any) -> None:
        from wow_bridge.types import StreamMessage, StreamMode

        msg = StreamMessage(
            ns=ns,
            name=name,
            ns_id=1,
            topic_id=1,
            mode=StreamMode.LATEST,
            seq=1,
            chunk_count=1,
            received_at_ns=0,
            codec=CodecKind.MINIPACK,
            raw=b"",
            data=data,
        )
        for cb in self._stream_cbs.get((ns, name), []):
            cb(msg)

    def emit_event(self, ns: str, name: str, data: Any, *, seq: int = 1, lost: int = 0) -> None:
        msg = EventMessage(
            ns=ns,
            name=name,
            ns_id=1,
            topic_id=1,
            seq=seq,
            lost=lost,
            received_at_ns=0,
            codec=CodecKind.MINIPACK,
            raw=b"",
            data=data,
        )
        for cb in self._event_cbs.get((ns, name), []):
            cb(msg)

    def mock_query(
        self,
        ns: str,
        method: str,
        data: Any,
        *,
        status: ResponseStatus = ResponseStatus.OK,
        error: str | None = None,
    ) -> None:
        def _handler(_params: Any) -> QueryItemResponse:
            return QueryItemResponse(
                ns=ns,
                method=method,
                status=status,
                codec=CodecKind.MINIPACK,
                raw=b"",
                data=data,
                error=error,
            )

        self._query_handlers[(ns, method)] = _handler

    def mock_call(
        self,
        ns: str,
        method: str,
        data: Any,
        *,
        status: ResponseStatus = ResponseStatus.OK,
        error: str | None = None,
    ) -> None:
        def _handler(_params: Any, _kwargs: dict[str, Any]) -> CallResponse:
            return CallResponse(
                status=status,
                codec=CodecKind.MINIPACK,
                raw=b"",
                data=data,
                error=error,
            )

        self._call_handlers[(ns, method)] = _handler


class FakeExtBridgeClient(FakeBridgeClient):
    """Fake daemon exposing named domain snapshots, events, and RPCs."""

    def __init__(self, **kwargs: Any) -> None:
        super().__init__(**kwargs)
        self.connected = True
        self.connection_generation = 1
        self._ext_event_cbs: dict[str | None, list[Callable[[ExtEvent], None]]] = {}
        self._reconnect_cbs: list[Callable[[], None]] = []
        self.recorded_ext_requests: list[tuple[str, Any]] = []
        self.session_ops: list[str] = []
        self._domains: list[str] = []
        self._include_domain_events = True
        self._rev = 0
        self._epoch = 1
        self._interactive_refs = 0

    def connect(self, *_: Any, **__: Any) -> None:
        self.connected = True

    def close(self) -> None:
        self.connected = False

    def status(self) -> DaemonStatus:
        return DaemonStatus()

    def subscribe(self, **kwargs: Any) -> None:
        self._sub_cfg.update(kwargs)

    def on_reconnect(self, callback: Callable[[], None]) -> Callable[[], None]:
        self._reconnect_cbs.append(callback)
        return callback

    def on_ext_event(self, channel: str | None = None) -> Callable:
        def decorator(callback: Callable[[ExtEvent], None]) -> Callable[[ExtEvent], None]:
            self._ext_event_cbs.setdefault(channel, []).append(callback)
            return callback
        return decorator

    def _emit_ext(self, channel: str, data: dict[str, Any]) -> None:
        frame = ExtEvent(channel=channel, rev=self._rev, data=data)
        for callback in (*self._ext_event_cbs.get(channel, ()), *self._ext_event_cbs.get(None, ())):
            callback(frame)

    def _matches(self, domain: str, capability: str) -> bool:
        if domain == "core" and capability == "hub" and "core.registry" in self._domains:
            return True
        if domain == "auction" and capability == "status" and "auction.read" in self._domains:
            return True
        return any(item in self._domains for item in ("*", domain, f"{domain}.{capability}"))

    def _emit_snapshot(self) -> None:
        data: dict[str, Any] = {"epoch_id": self._epoch, "rev": self._rev, "updated_at_ns": 0}
        for (namespace, key), value in self._states.items():
            domain = namespace.removeprefix("domain.")
            if self._matches(domain, key):
                data.setdefault(domain, {})[key] = value
        self._emit_ext("domain.snapshot", data)

    def set_state(self, ns: str, name: str, data: Any) -> None:
        super().set_state(ns, name, data)
        self._rev += 1
        domain = ns.removeprefix("domain.")
        if self._matches(domain, name):
            self._emit_ext("domain.delta", {
                "epoch_id": self._epoch, "rev": self._rev, "updated_at_ns": 0, domain: {name: data},
            })

    def emit_domain_event(
        self, event: str, capability: str, data: dict[str, Any], *, seq: int = 1, lost: int = 0,
    ) -> None:
        domain = event.split(".", 1)[0]
        if self._include_domain_events and self._matches(domain, capability):
            self._emit_ext("domain.event", {
                "event": event, "domain": domain, "capability": capability,
                "seq": seq, "lost": lost, "received_at_ns": 0, "data": data,
            })

    def ext_request(self, channel: str, payload: Any = None, *, timeout: float = 10.0) -> ExtResponse:
        self.recorded_ext_requests.append((channel, payload))
        if channel == "domain.subscribe":
            self._domains = list(payload["domains"])
            self._include_domain_events = payload.get("include_events", True)
            self._emit_snapshot()
            return ExtResponse(ok=True, data={"subscribed": self._domains, "rev": self._rev})
        if channel == "domain.session":
            op = payload["op"]
            self.session_ops.append(op)
            if op == "acquire_interactive":
                self._interactive_refs += 1
            if op == "release_interactive":
                self._interactive_refs = max(0, self._interactive_refs - 1)
            return ExtResponse(ok=True, data={
                "ok": True, "client_id": 1, "interactive_refs": self._interactive_refs, "bound_apps": [],
            })

        if channel not in ("domain.get", "domain.action"):
            return ExtResponse(ok=False, error_code="UNKNOWN_CHANNEL")

        domain, capability = payload["domain"], payload["capability"]
        namespace = f"domain.{domain}"
        method = payload["method"]
        if channel == "domain.get" and method == "state" and domain == "core":
            key = "hub" if capability == "registry" else capability
            return ExtResponse(ok=True, data={
                "data": self._states.get((namespace, key)), "from_cache": True, "age_ms": 0, "rtt_ms": 0.0,
            })

        hub = self._states.get(("domain.core", "hub"))
        if domain != "core" and payload.get("require_active", True) and isinstance(hub, dict):
            if domain not in hub.get("loaded_domains", ()):
                return ExtResponse(ok=False, error_code="DOMAIN_NOT_LOADED")
            if f"{domain}.{capability}" not in hub.get("active_caps", ()):
                return ExtResponse(ok=False, error_code="CAPABILITY_NOT_ACTIVE")

        if channel == "domain.get":
            response = self.app(namespace).query(method, payload.get("params"))
            if not response.ok:
                return ExtResponse(
                    ok=False, error_code=response.status.name, error=response.error, data=response.data,
                )
            return ExtResponse(ok=True, data={
                "data": response.data, "from_cache": False, "age_ms": 0, "rtt_ms": 0.0,
            })

        response = self.app(namespace).call(
            method, payload.get("params"),
            idle_timeout=payload.get("timeout_ms", 0) / 1000,
            allow_hardware_click=payload.get("allow_hardware_click", False),
            auto_interactive=payload.get("auto_interactive", True),
        )
        return ExtResponse(
            ok=response.ok, error_code=None if response.ok else response.status.name, error=response.error,
            data={
                "ok": response.ok, "status": response.status.value,
                "code": "OK" if response.ok else response.status.name, "data": response.data,
                "error": response.error, "rtt_ms": response.rtt_ms,
            },
        )
