"""Synchronous multi-threaded Python SDK client (`WowBridgeClient`).

Tailored for threaded applications like `finsher` and simple scripts:
- Background socket reader thread with automatic `daemon.json` re-discovery & exponential-backoff reconnect.
- Zero-blocking `app.state()` / `app.wait_state()` with `threading.Condition`.
- Callback decorators + queue subscriptions for `State`, `Event`, `Stream`, `AuxRoi`.
- `query`, `query_many`, `call`, and `call_stream` with idle-timeout renewal on progress chunks.
"""

from __future__ import annotations

import logging
import queue
import socket
import threading
import time
from collections.abc import Callable, Iterator, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import msgpack

from wow_bridge.discovery import load_discovery
from wow_bridge.ipc import (
    decode_payload,
    encode_payload,
    read_ipc_frame_sync,
    write_ipc_frame_sync,
)
from wow_bridge.types import (
    AuthError,
    AuxRoiFrame,
    CallError,
    CallResponse,
    CodecKind,
    ConnectionClosedError,
    ControlAction,
    DaemonStatus,
    EventMessage,
    ExtEvent,
    ExtResponse,
    GlyphModuleState,
    GlyphUpdate,
    PressKeyResponse,
    QueryBatchResponse,
    QueryItemResponse,
    ResponseStatus,
    StateUpdate,
    StreamBatch,
    StreamMessage,
    StreamMode,
)

log = logging.getLogger(__name__)
SDK_VERSION = "0.1.0"

ProgressCallback = Callable[[int, int], None]


def _encode_ext_payload(payload: Any) -> bytes:
    if payload is None:
        return b""
    if isinstance(payload, (bytes, bytearray, memoryview)):
        return bytes(payload)
    return msgpack.packb(payload, use_bin_type=True)


def _decode_ext_payload(raw: bytes) -> Any:
    if not raw:
        return None
    try:
        return msgpack.unpackb(raw, raw=False)
    except Exception:
        return raw


@dataclass
class _PendingRequest:
    req_id: int
    idle_timeout_s: float
    on_progress: ProgressCallback | None = None
    event: threading.Event = field(default_factory=threading.Event)
    stream_queue: queue.Queue[StreamBatch | CallResponse | None] | None = None
    result: Any = None
    last_activity: float = field(default_factory=time.monotonic)
    is_ext: bool = False


class WowBridgeClient:
    """Thread-safe synchronous client for `wow-bridge-daemon`."""

    def __init__(
        self,
        *,
        client_name: str = "python-sdk",
        discovery_path: str | Path | None = None,
        endpoint: str | None = None,
        token: str | None = None,
        namespaces: list[str] | None = None,
        include_state: bool = True,
        include_events: bool = True,
        include_streams: bool = True,
        include_aux_roi: bool = False,
        include_glyph: bool = True,
        include_status: bool = True,
        defer_initial_replay: bool | None = None,
        auto_reconnect: bool = True,
        connect_timeout: float = 3.0,
    ) -> None:
        self.client_name = client_name
        self.discovery_path = discovery_path
        self._explicit_endpoint = endpoint
        self._explicit_token = token
        self.auto_reconnect = auto_reconnect
        self.connect_timeout = connect_timeout

        if defer_initial_replay is None:
            self._defer_initial_replay = not (
                include_state
                or include_events
                or include_streams
                or include_aux_roi
                or include_glyph
            )
        else:
            self._defer_initial_replay = bool(defer_initial_replay)

        self._sub_cfg: dict[str, Any] = {
            "namespaces": list(namespaces) if namespaces else [],
            "include_state": include_state,
            "include_events": include_events,
            "include_streams": include_streams,
            "include_aux_roi": include_aux_roi,
            "include_glyph": include_glyph,
            "include_status": include_status,
        }

        self._sock: socket.socket | None = None
        self._write_lock = threading.Lock()
        self._lock = threading.Lock()
        self._state_cond = threading.Condition()
        self._connected_ev = threading.Event()
        self._stop_ev = threading.Event()
        self._thread: threading.Thread | None = None

        self._req_seq = 0
        self._pending: dict[int, _PendingRequest] = {}
        self._ping_events: dict[int, tuple[threading.Event, float]] = {}

        self._status = DaemonStatus()
        self._manifest: dict[str, Any] = {}
        self._states: dict[tuple[str, str], StateUpdate] = {}
        self._glyph_available = False
        self._glyph_rev = 0
        self._glyph_modules: dict[str, GlyphModuleState] = {}
        self._apps: dict[str, AppHandle] = {}

        self._state_cbs: dict[tuple[str, str | None], list[Callable[[StateUpdate], None]]] = {}
        self._event_cbs: dict[tuple[str, str | None], list[Callable[[EventMessage], None]]] = {}
        self._event_queues: list[tuple[str, str | None, queue.Queue[EventMessage]]] = []
        self._stream_cbs: dict[tuple[str, str | None], list[Callable[[StreamMessage], None]]] = {}
        self._stream_queues: list[tuple[str, str | None, queue.Queue[StreamMessage]]] = []
        self._aux_cbs: list[Callable[[AuxRoiFrame], None]] = []
        self._glyph_cbs: dict[str | None, list[Callable[[GlyphUpdate], None]]] = {}
        self._status_cbs: list[Callable[[DaemonStatus], None]] = []
        self._ext_event_cbs: dict[str | None, list[Callable[[ExtEvent], None]]] = {}
        self._ext_event_queues: list[tuple[str | None, queue.Queue[ExtEvent]]] = []
        self._reconnect_cbs: list[Callable[[], None]] = []

    def __enter__(self) -> WowBridgeClient:
        self.connect()
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def connect(self, wait_timeout: float | None = None) -> None:
        """Connect to the daemon (blocking until initial handshake completes) and start reader loop."""
        if self._thread is not None and self._thread.is_alive():
            return
        self._stop_ev.clear()
        self._establish_connection()
        self._thread = threading.Thread(
            target=self._reader_loop, name=f"wb-sdk-{self.client_name}", daemon=True
        )
        self._thread.start()
        if wait_timeout is not None:
            self._connected_ev.wait(wait_timeout)

    def close(self) -> None:
        self._stop_ev.set()
        self._close_socket()
        if self._thread is not None:
            self._thread.join(timeout=2.0)
            self._thread = None
        with self._state_cond:
            self._state_cond.notify_all()
        self._fail_all_pending(ResponseStatus.TIMEOUT_UNCERTAIN, "client closed")

    @property
    def connected(self) -> bool:
        return self._connected_ev.is_set()

    def status(self) -> DaemonStatus:
        with self._lock:
            return self._status

    def manifest(self) -> dict[str, Any]:
        with self._lock:
            return dict(self._manifest)

    def app(self, namespace: str) -> AppHandle:
        with self._lock:
            handle = self._apps.get(namespace)
            if handle is None:
                handle = AppHandle(self, namespace)
                self._apps[namespace] = handle
            return handle

    def subscribe(
        self,
        *,
        namespaces: list[str] | None = None,
        include_state: bool | None = None,
        include_events: bool | None = None,
        include_streams: bool | None = None,
        include_aux_roi: bool | None = None,
        include_glyph: bool | None = None,
        include_status: bool | None = None,
    ) -> None:
        with self._lock:
            if namespaces is not None:
                self._sub_cfg["namespaces"] = list(namespaces)
            if include_state is not None:
                self._sub_cfg["include_state"] = include_state
            if include_events is not None:
                self._sub_cfg["include_events"] = include_events
            if include_streams is not None:
                self._sub_cfg["include_streams"] = include_streams
            if include_aux_roi is not None:
                self._sub_cfg["include_aux_roi"] = include_aux_roi
            if include_glyph is not None:
                self._sub_cfg["include_glyph"] = include_glyph
            if include_status is not None:
                self._sub_cfg["include_status"] = include_status
            sub_msg = {"type": "subscribe", **self._sub_cfg}
        if self.connected:
            self._send_safe(sub_msg)

    @property
    def glyph_available(self) -> bool:
        with self._lock:
            return self._glyph_available

    @property
    def glyph_rev(self) -> int:
        with self._lock:
            return self._glyph_rev

    def glyph_module(self, mod_id: str) -> GlyphModuleState | None:
        with self._lock:
            return self._glyph_modules.get(mod_id)

    def glyph_modules(self) -> dict[str, GlyphModuleState]:
        with self._lock:
            return dict(self._glyph_modules)

    def on_glyph(
        self, mod_id: str | None = None
    ) -> Callable[[Callable[[GlyphUpdate], None]], Callable[[GlyphUpdate], None]]:
        def decorator(fn: Callable[[GlyphUpdate], None]) -> Callable[[GlyphUpdate], None]:
            with self._lock:
                self._glyph_cbs.setdefault(mod_id, []).append(fn)
            return fn

        return decorator

    def on_aux_roi(self, fn: Callable[[AuxRoiFrame], None]) -> Callable[[AuxRoiFrame], None]:
        with self._lock:
            self._aux_cbs.append(fn)
        self.subscribe(include_aux_roi=True)
        return fn

    def on_status(self, fn: Callable[[DaemonStatus], None]) -> Callable[[DaemonStatus], None]:
        with self._lock:
            self._status_cbs.append(fn)
        return fn

    def on_reconnect(self, fn: Callable[[], None]) -> Callable[[], None]:
        """Register a callback invoked asynchronously after an automatic reconnect succeeds."""
        with self._lock:
            self._reconnect_cbs.append(fn)
        return fn

    def on_ext_event(
        self, channel: str | None = None
    ) -> Callable[[Callable[[ExtEvent], None]], Callable[[ExtEvent], None]]:
        """Decorator registering a callback for server-pushed `ExtEvent` frames."""

        def decorator(fn: Callable[[ExtEvent], None]) -> Callable[[ExtEvent], None]:
            with self._lock:
                self._ext_event_cbs.setdefault(channel, []).append(fn)
            return fn

        return decorator

    def ext_events(
        self, channel: str | None = None, *, maxsize: int = 256
    ) -> Iterator[ExtEvent]:
        """Blocking iterator yielding `ExtEvent` messages for `channel` (or all channels if None)."""
        q: queue.Queue[ExtEvent] = queue.Queue(maxsize=maxsize)
        entry = (channel, q)
        with self._lock:
            self._ext_event_queues.append(entry)
        try:
            while not self._stop_ev.is_set():
                try:
                    yield q.get(timeout=0.2)
                except queue.Empty:
                    continue
        finally:
            with self._lock:
                if entry in self._ext_event_queues:
                    self._ext_event_queues.remove(entry)

    def ext_request(
        self,
        channel: str,
        payload: Any = None,
        *,
        timeout: float = 10.0,
    ) -> ExtResponse:
        """Send a generic `ClientMsg::Ext` request and await its `ServerMsg::ExtResp`."""
        req_id = self._next_req_id()
        pend = _PendingRequest(
            req_id=req_id,
            idle_timeout_s=max(0.1, float(timeout)),
            is_ext=True,
        )
        with self._lock:
            self._pending[req_id] = pend

        self._send_required(
            {
                "type": "ext",
                "client_req_id": req_id,
                "channel": str(channel),
                "payload": _encode_ext_payload(payload),
            }
        )

        if not self._wait_pending_with_idle_timeout(pend) or not isinstance(
            pend.result, ExtResponse
        ):
            return ExtResponse(
                ok=False,
                error_code="TIMEOUT",
                error=f"timed out waiting for ext_resp on channel {channel!r}",
            )
        return pend.result

    def control(self, action: ControlAction | str) -> None:
        act = action.value if isinstance(action, ControlAction) else str(action)
        self._send_required({"type": "control", "action": act})

    def press_key(
        self,
        key: str,
        *,
        modifiers: Sequence[str] = (),
        hold_ms: int = 35,
        ttl_ms: int = 250,
        timeout: float = 2.0,
        raise_on_error: bool = False,
    ) -> PressKeyResponse:
        """Send a validated physical key press into the foreground WoW window.

        Serialized on the daemon's single `UplinkWorker` alongside `/wb9` and hardware clicks,
        and guarded by `Interactive` mode, `F10` Kill Switch, foreground WoW check,
        `beacon_locked`, `CHAT_OPEN == false`, strict key/modifier allowlist, and `ttl_ms`.
        """
        norm_mods: list[str] = []
        for m in modifiers:
            ml = str(m).strip().lower()
            if ml not in ("shift", "ctrl", "alt"):
                resp = PressKeyResponse(
                    status=ResponseStatus.BAD_PARAMS,
                    error=f"unsupported modifier {m!r} (allowed: shift, ctrl, alt)",
                )
                if raise_on_error:
                    raise CallError(resp.status, resp.error or "")
                return resp
            if ml not in norm_mods:
                norm_mods.append(ml)

        if not isinstance(hold_ms, int) or isinstance(hold_ms, bool) or hold_ms < 0 or hold_ms > 65535:
            resp = PressKeyResponse(
                status=ResponseStatus.BAD_PARAMS,
                error=f"hold_ms out of range: {hold_ms!r}",
            )
            if raise_on_error:
                raise CallError(resp.status, resp.error or "")
            return resp
        if not isinstance(ttl_ms, int) or isinstance(ttl_ms, bool) or ttl_ms < 0 or ttl_ms > 4294967295:
            resp = PressKeyResponse(
                status=ResponseStatus.BAD_PARAMS,
                error=f"ttl_ms out of range: {ttl_ms!r}",
            )
            if raise_on_error:
                raise CallError(resp.status, resp.error or "")
            return resp

        req_id = self._next_req_id()
        pend = _PendingRequest(req_id=req_id, idle_timeout_s=max(0.1, float(timeout)))
        with self._lock:
            self._pending[req_id] = pend

        self._send_required(
            {
                "type": "press_key",
                "client_req_id": req_id,
                "key": str(key),
                "modifiers": norm_mods,
                "hold_ms": hold_ms,
                "ttl_ms": ttl_ms,
            }
        )

        if not self._wait_pending_with_idle_timeout(pend) or not isinstance(
            pend.result, PressKeyResponse
        ):
            resp = PressKeyResponse(
                status=ResponseStatus.TIMEOUT_UNCERTAIN,
                error="timed out waiting for press_key_result",
                rtt_ms=float(timeout) * 1000.0,
            )
        else:
            resp = pend.result

        if raise_on_error and not resp.ok:
            raise CallError(resp.status, resp.error or "")
        return resp

    def ping(self, timeout: float = 2.0) -> float:
        seq = self._next_req_id()
        ev = threading.Event()
        t0 = time.perf_counter()
        with self._lock:
            self._ping_events[seq] = (ev, t0)
        try:
            self._send_required({"type": "ping", "seq": seq})
            if not ev.wait(timeout):
                raise ConnectionClosedError("ping timed out")
            return (time.perf_counter() - t0) * 1000.0
        finally:
            with self._lock:
                self._ping_events.pop(seq, None)

    # -------------------------------------------------------- Connection lifecycle

    def _resolve_endpoint_and_token(self) -> tuple[str, int, str]:
        if self._explicit_endpoint and self._explicit_token:
            host, port_s = self._explicit_endpoint.rsplit(":", 1)
            return host, int(port_s), self._explicit_token
        info = load_discovery(self.discovery_path)
        host, port = info.host_port
        return host, port, info.token

    def _establish_connection(self) -> None:
        host, port, token = self._resolve_endpoint_and_token()
        sock = socket.create_connection((host, port), timeout=self.connect_timeout)
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        sock.settimeout(self.connect_timeout)
        try:
            write_ipc_frame_sync(
                sock,
                {
                    "type": "hello",
                    "token": token,
                    "client_name": self.client_name,
                    "sdk_version": SDK_VERSION,
                    "defer_initial_replay": self._defer_initial_replay,
                },
            )
            ack = read_ipc_frame_sync(sock)
            if not ack or ack.get("type") != "hello_ack" or not ack.get("ok"):
                err = (ack or {}).get("error") or "handshake rejected"
                raise AuthError(str(err))
            if isinstance(ack.get("status"), dict):
                with self._lock:
                    self._status = DaemonStatus.from_wire(ack["status"])
            with self._lock:
                sub_msg = {"type": "subscribe", **self._sub_cfg}
            write_ipc_frame_sync(sock, sub_msg)
            sock.settimeout(None)
        except Exception:
            sock.close()
            raise

        with self._write_lock:
            self._sock = sock
        self._connected_ev.set()

    def _close_socket(self) -> None:
        self._connected_ev.clear()
        with self._write_lock:
            sock, self._sock = self._sock, None
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                sock.close()
            except OSError:
                pass

    def _send_required(self, msg: dict[str, Any]) -> None:
        with self._write_lock:
            if self._sock is None:
                raise ConnectionClosedError("not connected to wow-bridge daemon")
            write_ipc_frame_sync(self._sock, msg)

    def _send_safe(self, msg: dict[str, Any]) -> bool:
        try:
            self._send_required(msg)
            return True
        except ConnectionClosedError:
            return False

    def _next_req_id(self) -> int:
        with self._lock:
            self._req_seq += 1
            return self._req_seq

    def _reader_loop(self) -> None:
        backoff = 0.2
        while not self._stop_ev.is_set():
            sock = self._sock
            if sock is None:
                if not self.auto_reconnect:
                    break
                if self._stop_ev.wait(backoff):
                    break
                backoff = min(2.0, backoff * 2.0)
                try:
                    self._establish_connection()
                    backoff = 0.2
                    self._schedule_reconnect_cbs()
                except Exception as exc:
                    log.debug("wow-bridge reconnect failed: %s", exc)
                continue

            try:
                msg = read_ipc_frame_sync(sock)
                if msg is None:
                    raise ConnectionClosedError("EOF from daemon")
                self._dispatch_server_msg(msg)
                backoff = 0.2
            except Exception as exc:
                if self._stop_ev.is_set():
                    break
                log.debug("wow-bridge connection lost: %s", exc)
                self._close_socket()
                self._fail_all_pending(ResponseStatus.TIMEOUT_UNCERTAIN, "connection lost")

    def _schedule_reconnect_cbs(self) -> None:
        with self._lock:
            cbs = list(self._reconnect_cbs)
        if not cbs:
            return

        def _runner() -> None:
            for cb in cbs:
                try:
                    cb()
                except Exception:
                    log.exception("reconnect callback error")

        threading.Thread(
            target=_runner,
            name=f"wb-sdk-reconn-{self.client_name}",
            daemon=True,
        ).start()

    def _fail_all_pending(self, status: ResponseStatus, reason: str) -> None:
        with self._lock:
            pending = list(self._pending.values())
            self._pending.clear()
        for p in pending:
            if p.is_ext:
                p.result = ExtResponse(
                    ok=False,
                    error_code="CONNECTION_CLOSED",
                    error=reason,
                )
            else:
                err_resp = CallResponse(
                    status=status,
                    codec=CodecKind.RAW,
                    raw=b"",
                    data=None,
                    error=reason,
                )
                p.result = err_resp
                if p.stream_queue is not None:
                    p.stream_queue.put(err_resp)
            p.event.set()

    # -------------------------------------------------------- Server message dispatch

    def _dispatch_server_msg(self, msg: dict[str, Any]) -> None:
        mtype = msg.get("type")
        if mtype == "pong":
            seq = int(msg.get("seq", 0))
            with self._lock:
                entry = self._ping_events.get(seq)
            if entry:
                entry[0].set()
            return

        if mtype == "state_frame":
            fast_seq = int(msg.get("fast_seq", 0))
            cap_ns = int(msg.get("captured_at_ns", 0))
            chat_open = bool(msg.get("chat_open", False))
            cmd_open = bool(msg.get("cmd_box_open", False))
            updates: list[StateUpdate] = []
            for s in msg.get("slots") or []:
                codec = CodecKind(s.get("codec", "raw"))
                raw = bytes(s.get("payload", b""))
                upd = StateUpdate(
                    ns=str(s["ns"]),
                    name=str(s["name"]),
                    ns_id=int(s.get("ns_id", 0)),
                    slot_id=int(s.get("slot_id", 0)),
                    fast_seq=fast_seq,
                    captured_at_ns=cap_ns,
                    chat_open=chat_open,
                    cmd_box_open=cmd_open,
                    codec=codec,
                    raw=raw,
                    data=decode_payload(raw, codec),
                )
                updates.append(upd)
            with self._state_cond:
                for u in updates:
                    self._states[(u.ns, u.name)] = u
                self._state_cond.notify_all()
            with self._lock:
                cbs_snapshot = dict(self._state_cbs)
            for u in updates:
                cbs = list(cbs_snapshot.get((u.ns, u.name), ())) + list(
                    cbs_snapshot.get((u.ns, None), ())
                )
                for cb in cbs:
                    try:
                        cb(u)
                    except Exception:
                        log.exception("state callback error")
            return

        if mtype == "event":
            codec = CodecKind(msg.get("codec", "minipack"))
            raw = bytes(msg.get("payload", b""))
            ev = EventMessage(
                ns=str(msg["ns"]),
                name=str(msg["name"]),
                ns_id=int(msg.get("ns_id", 0)),
                topic_id=int(msg.get("topic_id", 0)),
                seq=int(msg.get("seq", 0)),
                lost=int(msg.get("lost", 0)),
                received_at_ns=int(msg.get("received_at_ns", 0)),
                codec=codec,
                raw=raw,
                data=decode_payload(raw, codec),
            )
            with self._lock:
                cbs = list(self._event_cbs.get((ev.ns, ev.name), ())) + list(
                    self._event_cbs.get((ev.ns, None), ())
                )
                qs = [q for ns, nm, q in self._event_queues if ns == ev.ns and (nm is None or nm == ev.name)]
            for cb in cbs:
                try:
                    cb(ev)
                except Exception:
                    log.exception("event callback error")
            for q in qs:
                try:
                    q.put_nowait(ev)
                except queue.Full:
                    pass
            return

        if mtype == "stream":
            codec = CodecKind(msg.get("codec", "minipack"))
            raw = bytes(msg.get("payload", b""))
            sm = StreamMessage(
                ns=str(msg["ns"]),
                name=str(msg["name"]),
                ns_id=int(msg.get("ns_id", 0)),
                topic_id=int(msg.get("topic_id", 0)),
                mode=StreamMode(msg.get("mode", "ordered")),
                seq=int(msg.get("seq", 0)),
                chunk_count=int(msg.get("chunk_count", 1)),
                received_at_ns=int(msg.get("received_at_ns", 0)),
                codec=codec,
                raw=raw,
                data=decode_payload(raw, codec),
            )
            with self._lock:
                cbs = list(self._stream_cbs.get((sm.ns, sm.name), ())) + list(
                    self._stream_cbs.get((sm.ns, None), ())
                )
                qs = [q for ns, nm, q in self._stream_queues if ns == sm.ns and (nm is None or nm == sm.name)]
            for cb in cbs:
                try:
                    cb(sm)
                except Exception:
                    log.exception("stream callback error")
            for q in qs:
                try:
                    q.put_nowait(sm)
                except queue.Full:
                    pass
            return

        if mtype == "aux_roi":
            roi = AuxRoiFrame(
                lane_id=int(msg.get("lane_id", 2)),
                captured_at_ns=int(msg.get("captured_at_ns", 0)),
                width=int(msg["width"]),
                height=int(msg["height"]),
                offset_x_px=int(msg.get("offset_x_px", 0)),
                offset_y_px=int(msg.get("offset_y_px", 0)),
                rgb=bytes(msg.get("rgb", b"")),
            )
            with self._lock:
                cbs = list(self._aux_cbs)
            for cb in cbs:
                try:
                    cb(roi)
                except Exception:
                    log.exception("aux_roi callback error")
            return

        if mtype in ("glyph_snapshot", "glyph_delta"):
            rev = int(msg.get("rev", 0))
            cap_ns = int(msg.get("captured_at_ns", 0))
            avail = bool(msg.get("available", False))
            with self._lock:
                if mtype == "glyph_snapshot":
                    raw_mods = msg.get("modules") or {}
                    self._glyph_modules = {
                        str(k): GlyphModuleState.from_wire(str(k), v)
                        for k, v in raw_mods.items()
                        if isinstance(v, dict)
                    }
                    updated_ids = tuple(self._glyph_modules.keys())
                    removed_ids: tuple[str, ...] = ()
                else:
                    raw_upd = msg.get("updated") or {}
                    raw_rem = msg.get("removed") or []
                    for k, v in raw_upd.items():
                        if isinstance(v, dict):
                            self._glyph_modules[str(k)] = GlyphModuleState.from_wire(str(k), v)
                    for k in raw_rem:
                        self._glyph_modules.pop(str(k), None)
                    updated_ids = tuple(str(k) for k in raw_upd.keys())
                    removed_ids = tuple(str(k) for k in raw_rem)
                self._glyph_available = avail
                self._glyph_rev = rev
                snapshot_mods = dict(self._glyph_modules)
                cbs_all = list(self._glyph_cbs.get(None, ()))
                touched = set(updated_ids) | set(removed_ids)
                cbs_targeted: list[Callable[[GlyphUpdate], None]] = []
                for mid in touched:
                    cbs_targeted.extend(self._glyph_cbs.get(mid, ()))
            upd = GlyphUpdate(
                rev=rev,
                available=avail,
                captured_at_ns=cap_ns,
                modules=snapshot_mods,
                updated_ids=updated_ids,
                removed_ids=removed_ids,
            )
            for cb in cbs_all + cbs_targeted:
                try:
                    cb(upd)
                except Exception:
                    log.exception("glyph callback error")
            return

        if mtype == "call_progress":
            req_id = int(msg["client_req_id"])
            with self._lock:
                pend = self._pending.get(req_id)
            if pend:
                pend.last_activity = time.monotonic()
                if pend.on_progress:
                    try:
                        pend.on_progress(int(msg["received_chunks"]), int(msg["total_chunks"]))
                    except Exception:
                        log.exception("progress callback error")
            return

        if mtype == "call_stream_chunk":
            req_id = int(msg["client_req_id"])
            with self._lock:
                pend = self._pending.get(req_id)
            if pend and pend.stream_queue is not None:
                pend.last_activity = time.monotonic()
                codec = CodecKind(msg.get("codec", "minipack"))
                raw = bytes(msg.get("payload", b""))
                batch = StreamBatch(
                    batch_seq=int(msg.get("batch_seq", 0)),
                    is_final=bool(msg.get("is_final", False)),
                    codec=codec,
                    raw=raw,
                    data=decode_payload(raw, codec),
                )
                pend.stream_queue.put(batch)
                if batch.is_final:
                    with self._lock:
                        self._pending.pop(req_id, None)
                    pend.stream_queue.put(None)
            return

        if mtype == "query_result":
            req_id = int(msg["client_req_id"])
            with self._lock:
                pend = self._pending.pop(req_id, None)
            if pend:
                items: dict[str, QueryItemResponse] = {}
                for it in msg.get("results") or []:
                    codec = CodecKind(it.get("codec", "minipack"))
                    raw = bytes(it.get("payload", b""))
                    st = ResponseStatus(it["status"])
                    items[str(it["method"])] = QueryItemResponse(
                        ns=str(it["ns"]),
                        method=str(it["method"]),
                        status=st,
                        codec=codec,
                        raw=raw,
                        data=decode_payload(raw, codec) if st == ResponseStatus.OK else None,
                        error=it.get("error"),
                    )
                pend.result = QueryBatchResponse(
                    results=items,
                    rtt_ms=float(msg.get("rtt_ms", 0.0)),
                    retries=int(msg.get("retries", 0)),
                )
                pend.event.set()
            return

        if mtype == "call_result":
            req_id = int(msg["client_req_id"])
            with self._lock:
                pend = self._pending.pop(req_id, None)
            if pend:
                codec = CodecKind(msg.get("codec", "minipack"))
                raw = bytes(msg.get("payload", b""))
                st = ResponseStatus(msg["status"])
                resp = CallResponse(
                    status=st,
                    codec=codec,
                    raw=raw,
                    data=decode_payload(raw, codec) if raw else None,
                    error=msg.get("error"),
                    rtt_ms=float(msg.get("rtt_ms", 0.0)),
                )
                pend.result = resp
                if pend.stream_queue is not None:
                    pend.stream_queue.put(resp)
                pend.event.set()
            return

        if mtype == "press_key_result":
            req_id = int(msg["client_req_id"])
            with self._lock:
                pend = self._pending.pop(req_id, None)
            if pend:
                st = ResponseStatus(msg["status"])
                pend.result = PressKeyResponse(
                    status=st,
                    error=msg.get("error"),
                    rtt_ms=float(msg.get("rtt_ms", 0.0)),
                )
                pend.event.set()
            return

        if mtype == "manifest":
            with self._lock:
                self._manifest = dict(msg)
            return

        if mtype == "status":
            st = DaemonStatus.from_wire(msg)
            with self._lock:
                self._status = st
                cbs = list(self._status_cbs)
            for cb in cbs:
                try:
                    cb(st)
                except Exception:
                    log.exception("status callback error")
            return

        if mtype == "ext_resp":
            req_id = int(msg["client_req_id"])
            with self._lock:
                pend = self._pending.pop(req_id, None)
            if pend:
                raw = bytes(msg.get("payload", b""))
                pend.result = ExtResponse(
                    ok=bool(msg.get("ok", False)),
                    error_code=msg.get("error_code"),
                    error=msg.get("error"),
                    raw=raw,
                    data=_decode_ext_payload(raw),
                )
                pend.event.set()
            return

        if mtype == "ext_event":
            raw = bytes(msg.get("payload", b""))
            ev = ExtEvent(
                channel=str(msg["channel"]),
                rev=int(msg.get("rev", 0)),
                raw=raw,
                data=_decode_ext_payload(raw),
            )
            with self._lock:
                cbs = list(self._ext_event_cbs.get(ev.channel, ())) + list(
                    self._ext_event_cbs.get(None, ())
                )
                qs = [
                    q
                    for ch, q in self._ext_event_queues
                    if ch is None or ch == ev.channel
                ]
            for cb in cbs:
                try:
                    cb(ev)
                except Exception:
                    log.exception("ext_event callback error")
            for q in qs:
                try:
                    q.put_nowait(ev)
                except queue.Full:
                    pass

    # -------------------------------------------------------- Internal RPC wait helper

    def _wait_pending_with_idle_timeout(self, pend: _PendingRequest) -> bool:
        while not pend.event.is_set():
            elapsed_idle = time.monotonic() - pend.last_activity
            remaining = pend.idle_timeout_s - elapsed_idle
            if remaining <= 0:
                with self._lock:
                    self._pending.pop(pend.req_id, None)
                return False
            pend.event.wait(min(remaining, 0.05))
        return True


class AppHandle:
    """Namespace-scoped synchronous handle exposing the 4 wow-bridge primitives."""

    def __init__(self, client: WowBridgeClient, namespace: str) -> None:
        self._client = client
        self.namespace = namespace

    # --- Primitive 1: State ---

    def state(self, name: str) -> Any | None:
        entry = self.state_entry(name)
        return entry.data if entry is not None else None

    def state_entry(self, name: str) -> StateUpdate | None:
        with self._client._state_cond:
            return self._client._states.get((self.namespace, name))

    def wait_state(
        self,
        name: str,
        predicate: Callable[[Any], bool],
        timeout: float | None = None,
        stop_event: threading.Event | None = None,
    ) -> Any | None:
        deadline = None if timeout is None else time.monotonic() + timeout
        with self._client._state_cond:
            while True:
                entry = self._client._states.get((self.namespace, name))
                if entry is not None and predicate(entry.data):
                    return entry.data
                if stop_event is not None and stop_event.is_set():
                    return None
                if self._client._stop_ev.is_set():
                    return None
                if deadline is not None:
                    left = deadline - time.monotonic()
                    if left <= 0:
                        return None
                    self._client._state_cond.wait(min(left, 0.05))
                else:
                    self._client._state_cond.wait(0.05)

    def on_state(
        self, name: str | None = None
    ) -> Callable[[Callable[[StateUpdate], None]], Callable[[StateUpdate], None]]:
        def decorator(fn: Callable[[StateUpdate], None]) -> Callable[[StateUpdate], None]:
            with self._client._lock:
                self._client._state_cbs.setdefault((self.namespace, name), []).append(fn)
            return fn

        return decorator

    # --- Primitive 2: Event ---

    def on_event(
        self, name: str | None = None
    ) -> Callable[[Callable[[EventMessage], None]], Callable[[EventMessage], None]]:
        def decorator(fn: Callable[[EventMessage], None]) -> Callable[[EventMessage], None]:
            with self._client._lock:
                self._client._event_cbs.setdefault((self.namespace, name), []).append(fn)
            return fn

        return decorator

    def subscribe_event_queue(
        self, name: str | None = None, maxsize: int = 256
    ) -> queue.Queue[EventMessage]:
        q: queue.Queue[EventMessage] = queue.Queue(maxsize=maxsize)
        with self._client._lock:
            self._client._event_queues.append((self.namespace, name, q))
        return q

    # --- Primitive 3: Stream ---

    def on_stream(
        self, name: str | None = None
    ) -> Callable[[Callable[[StreamMessage], None]], Callable[[StreamMessage], None]]:
        def decorator(fn: Callable[[StreamMessage], None]) -> Callable[[StreamMessage], None]:
            with self._client._lock:
                self._client._stream_cbs.setdefault((self.namespace, name), []).append(fn)
            return fn

        return decorator

    def subscribe_stream_queue(
        self, name: str | None = None, maxsize: int = 256
    ) -> queue.Queue[StreamMessage]:
        q: queue.Queue[StreamMessage] = queue.Queue(maxsize=maxsize)
        with self._client._lock:
            self._client._stream_queues.append((self.namespace, name, q))
        return q

    # --- Primitive 4: Call (query, query_many, call, call_stream) ---

    def query(
        self,
        method: str,
        params: Any = None,
        *,
        codec: CodecKind = CodecKind.MINIPACK,
        idle_timeout: float = 2.0,
        max_retries: int = 0,
        retry_on_chunk_loss: bool = False,
        max_sack_rounds: int = 0,
        on_progress: ProgressCallback | None = None,
        raise_on_error: bool = False,
    ) -> QueryItemResponse:
        batch = self.query_many(
            [(method, params)],
            codec=codec,
            idle_timeout=idle_timeout,
            max_retries=max_retries,
            retry_on_chunk_loss=retry_on_chunk_loss,
            max_sack_rounds=max_sack_rounds,
            on_progress=on_progress,
        )
        item = batch.results.get(method) or QueryItemResponse(
            ns=self.namespace,
            method=method,
            status=ResponseStatus.TIMEOUT_UNCERTAIN,
            codec=codec,
            raw=b"",
            data=None,
            error="query timed out",
        )
        if raise_on_error and not item.ok:
            raise CallError(item.status, item.error or "", item.data)
        return item

    def query_many(
        self,
        items: list[tuple[str, Any]],
        *,
        codec: CodecKind = CodecKind.MINIPACK,
        idle_timeout: float = 2.0,
        max_retries: int = 0,
        retry_on_chunk_loss: bool = False,
        max_sack_rounds: int = 0,
        on_progress: ProgressCallback | None = None,
    ) -> QueryBatchResponse:
        req_id = self._client._next_req_id()
        pend = _PendingRequest(req_id=req_id, idle_timeout_s=idle_timeout, on_progress=on_progress)
        with self._client._lock:
            self._client._pending[req_id] = pend

        wire_items = [
            {
                "ns": self.namespace,
                "method": m,
                "params": encode_payload(p, codec),
                "codec": codec.value,
            }
            for m, p in items
        ]
        self._client._send_required(
            {
                "type": "query",
                "client_req_id": req_id,
                "items": wire_items,
                "idle_timeout_ms": int(idle_timeout * 1000),
                "max_retries": max(0, int(max_retries)),
                "retry_on_chunk_loss": bool(retry_on_chunk_loss),
                "max_sack_rounds": max(0, int(max_sack_rounds)),
            }
        )

        if not self._client._wait_pending_with_idle_timeout(pend) or not isinstance(
            pend.result, QueryBatchResponse
        ):
            return QueryBatchResponse(
                results={
                    m: QueryItemResponse(
                        ns=self.namespace,
                        method=m,
                        status=ResponseStatus.TIMEOUT_UNCERTAIN,
                        codec=codec,
                        raw=b"",
                        data=None,
                        error="idle timeout waiting for query result",
                    )
                    for m, _ in items
                },
                rtt_ms=idle_timeout * 1000.0,
                retries=max_retries,
            )
        return pend.result

    def call(
        self,
        method: str,
        params: Any = None,
        *,
        codec: CodecKind = CodecKind.MINIPACK,
        allow_hardware_click: bool = False,
        idle_timeout: float = 8.0,
        max_sack_rounds: int = 0,
        on_progress: ProgressCallback | None = None,
        raise_on_error: bool = False,
    ) -> CallResponse:
        req_id = self._client._next_req_id()
        pend = _PendingRequest(req_id=req_id, idle_timeout_s=idle_timeout, on_progress=on_progress)
        with self._client._lock:
            self._client._pending[req_id] = pend

        self._client._send_required(
            {
                "type": "call",
                "client_req_id": req_id,
                "ns": self.namespace,
                "method": method,
                "params": encode_payload(params, codec),
                "codec": codec.value,
                "allow_hardware_click": bool(allow_hardware_click),
                "streaming": False,
                "idle_timeout_ms": int(idle_timeout * 1000),
                "max_sack_rounds": max(0, int(max_sack_rounds)),
            }
        )

        if not self._client._wait_pending_with_idle_timeout(pend) or not isinstance(
            pend.result, CallResponse
        ):
            resp = CallResponse(
                status=ResponseStatus.TIMEOUT_UNCERTAIN,
                codec=codec,
                raw=b"",
                data=None,
                error="idle timeout waiting for call result",
            )
        else:
            resp = pend.result

        if raise_on_error and not resp.ok:
            raise CallError(resp.status, resp.error or "", resp.data)
        return resp

    def call_stream(
        self,
        method: str,
        params: Any = None,
        *,
        codec: CodecKind = CodecKind.MINIPACK,
        idle_timeout: float = 5.0,
    ) -> Iterator[StreamBatch]:
        req_id = self._client._next_req_id()
        sq: queue.Queue[StreamBatch | CallResponse | None] = queue.Queue()
        pend = _PendingRequest(req_id=req_id, idle_timeout_s=idle_timeout, stream_queue=sq)
        with self._client._lock:
            self._client._pending[req_id] = pend

        self._client._send_required(
            {
                "type": "call",
                "client_req_id": req_id,
                "ns": self.namespace,
                "method": method,
                "params": encode_payload(params, codec),
                "codec": codec.value,
                "allow_hardware_click": False,
                "streaming": True,
                "idle_timeout_ms": int(idle_timeout * 1000),
                "max_sack_rounds": 0,
            }
        )

        try:
            while True:
                try:
                    item = sq.get(timeout=idle_timeout)
                except queue.Empty as exc:
                    raise CallError(
                        ResponseStatus.TIMEOUT_UNCERTAIN, "call_stream idle timeout"
                    ) from exc
                if item is None:
                    break
                if isinstance(item, CallResponse):
                    if not item.ok:
                        raise CallError(item.status, item.error or "", item.data)
                    break
                yield item
                if item.is_final:
                    break
        finally:
            with self._client._lock:
                self._client._pending.pop(req_id, None)
