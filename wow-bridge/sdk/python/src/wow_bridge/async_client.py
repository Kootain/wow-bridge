"""Asynchronous `asyncio` Python SDK client (`AsyncWowBridgeClient`).

Tailored for `asyncio` / FastAPI services such as `wow-ah-collector`:
- Native `asyncio.open_connection` with `TCP_NODELAY` & automatic `daemon.json` reconnect.
- `async for` iterators for `events()`, `streams()`, and `call_stream()`.
- `await app.wait_state()`, `await app.query()`, `await app.query_many()`, `await app.call()`.
"""

from __future__ import annotations

import asyncio
import inspect
import logging
import socket
import time
from collections.abc import AsyncIterator, Callable, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import msgpack

from wow_bridge.discovery import load_discovery
from wow_bridge.ipc import (
    decode_payload,
    encode_payload,
    read_ipc_frame_async,
    write_ipc_frame_async,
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
class _AsyncPending:
    req_id: int
    idle_timeout_s: float
    future: asyncio.Future[Any]
    on_progress: ProgressCallback | None = None
    stream_queue: asyncio.Queue[StreamBatch | CallResponse | None] | None = None
    last_activity: float = field(default_factory=time.monotonic)
    is_ext: bool = False


class AsyncWowBridgeClient:
    """Native asyncio client for `wow-bridge-daemon`."""

    def __init__(
        self,
        *,
        client_name: str = "python-async-sdk",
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

        self._reader: asyncio.StreamReader | None = None
        self._writer: asyncio.StreamWriter | None = None
        self._write_lock = asyncio.Lock()
        self._task: asyncio.Task[None] | None = None
        self._closed = False
        self._connected = False

        self._req_seq = 0
        self._pending: dict[int, _AsyncPending] = {}
        self._pings: dict[int, asyncio.Future[float]] = {}
        self._status = DaemonStatus()
        self._manifest: dict[str, Any] = {}
        self._states: dict[tuple[str, str], StateUpdate] = {}
        self._state_waiters: list[asyncio.Event] = []
        self._glyph_available = False
        self._glyph_rev = 0
        self._glyph_modules: dict[str, GlyphModuleState] = {}
        self._apps: dict[str, AsyncAppHandle] = {}

        self._event_queues: list[tuple[str, str | None, asyncio.Queue[EventMessage]]] = []
        self._stream_queues: list[tuple[str, str | None, asyncio.Queue[StreamMessage]]] = []
        self._aux_queues: list[asyncio.Queue[AuxRoiFrame]] = []
        self._glyph_queues: list[tuple[str | None, asyncio.Queue[GlyphUpdate]]] = []
        self._ext_event_cbs: dict[str | None, list[Callable[[ExtEvent], Any]]] = {}
        self._ext_event_queues: list[tuple[str | None, asyncio.Queue[ExtEvent]]] = []
        self._reconnect_cbs: list[Callable[[], Any]] = []

    async def __aenter__(self) -> AsyncWowBridgeClient:
        await self.connect()
        return self

    async def __aexit__(self, *_: object) -> None:
        await self.close()

    @property
    def connected(self) -> bool:
        return self._connected

    def status(self) -> DaemonStatus:
        return self._status

    def manifest(self) -> dict[str, Any]:
        return dict(self._manifest)

    def app(self, namespace: str) -> AsyncAppHandle:
        h = self._apps.get(namespace)
        if h is None:
            h = AsyncAppHandle(self, namespace)
            self._apps[namespace] = h
        return h

    async def connect(self) -> None:
        if self._task is not None and not self._task.done():
            return
        self._closed = False
        await self._establish_connection()
        self._task = asyncio.create_task(self._reader_loop(), name=f"wb-async-{self.client_name}")

    async def close(self) -> None:
        self._closed = True
        await self._close_transport()
        if self._task is not None:
            self._task.cancel()
            try:
                await self._task
            except asyncio.CancelledError:
                pass
            self._task = None
        self._fail_all_pending(ResponseStatus.TIMEOUT_UNCERTAIN, "client closed")
        for w in self._state_waiters:
            w.set()

    async def subscribe(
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
        if self._connected:
            await self._send_required({"type": "subscribe", **self._sub_cfg})

    @property
    def glyph_available(self) -> bool:
        return self._glyph_available

    @property
    def glyph_rev(self) -> int:
        return self._glyph_rev

    def glyph_module(self, mod_id: str) -> GlyphModuleState | None:
        return self._glyph_modules.get(mod_id)

    def glyph_modules(self) -> dict[str, GlyphModuleState]:
        return dict(self._glyph_modules)

    async def glyph_updates(
        self, mod_id: str | None = None, *, maxsize: int = 32
    ) -> AsyncIterator[GlyphUpdate]:
        q: asyncio.Queue[GlyphUpdate] = asyncio.Queue(maxsize=maxsize)
        entry = (mod_id, q)
        self._glyph_queues.append(entry)
        try:
            while not self._closed:
                yield await q.get()
        finally:
            if entry in self._glyph_queues:
                self._glyph_queues.remove(entry)

    async def control(self, action: ControlAction | str) -> None:
        act = action.value if isinstance(action, ControlAction) else str(action)
        await self._send_required({"type": "control", "action": act})

    async def press_key(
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
        loop = asyncio.get_running_loop()
        pend = _AsyncPending(
            req_id=req_id,
            idle_timeout_s=max(0.1, float(timeout)),
            future=loop.create_future(),
        )
        self._pending[req_id] = pend
        await self._send_required(
            {
                "type": "press_key",
                "client_req_id": req_id,
                "key": str(key),
                "modifiers": norm_mods,
                "hold_ms": hold_ms,
                "ttl_ms": ttl_ms,
            }
        )
        res = await self._await_with_idle_timeout(pend)
        if not isinstance(res, PressKeyResponse):
            resp = PressKeyResponse(
                status=ResponseStatus.TIMEOUT_UNCERTAIN,
                error="timed out waiting for press_key_result",
                rtt_ms=float(timeout) * 1000.0,
            )
        else:
            resp = res

        if raise_on_error and not resp.ok:
            raise CallError(resp.status, resp.error or "")
        return resp

    async def ping(self, timeout: float = 2.0) -> float:
        seq = self._next_req_id()
        loop = asyncio.get_running_loop()
        fut: asyncio.Future[float] = loop.create_future()
        t0 = time.perf_counter()
        self._pings[seq] = fut
        try:
            await self._send_required({"type": "ping", "seq": seq})
            await asyncio.wait_for(fut, timeout=timeout)
            return (time.perf_counter() - t0) * 1000.0
        finally:
            self._pings.pop(seq, None)

    async def aux_rois(self, maxsize: int = 8) -> AsyncIterator[AuxRoiFrame]:
        q: asyncio.Queue[AuxRoiFrame] = asyncio.Queue(maxsize=maxsize)
        self._aux_queues.append(q)
        await self.subscribe(include_aux_roi=True)
        try:
            while not self._closed:
                yield await q.get()
        finally:
            if q in self._aux_queues:
                self._aux_queues.remove(q)

    def on_reconnect(self, fn: Callable[[], Any]) -> Callable[[], Any]:
        """Register a sync or async callback invoked after an automatic reconnect succeeds."""
        self._reconnect_cbs.append(fn)
        return fn

    def on_ext_event(
        self, channel: str | None = None
    ) -> Callable[[Callable[[ExtEvent], Any]], Callable[[ExtEvent], Any]]:
        """Decorator registering a sync or async callback for server-pushed `ExtEvent` frames."""

        def decorator(fn: Callable[[ExtEvent], Any]) -> Callable[[ExtEvent], Any]:
            self._ext_event_cbs.setdefault(channel, []).append(fn)
            return fn

        return decorator

    async def ext_events(
        self, channel: str | None = None, *, maxsize: int = 256
    ) -> AsyncIterator[ExtEvent]:
        """Async iterator yielding `ExtEvent` messages for `channel` (or all channels if None)."""
        q: asyncio.Queue[ExtEvent] = asyncio.Queue(maxsize=maxsize)
        entry = (channel, q)
        self._ext_event_queues.append(entry)
        try:
            while not self._closed:
                yield await q.get()
        finally:
            if entry in self._ext_event_queues:
                self._ext_event_queues.remove(entry)

    async def ext_request(
        self,
        channel: str,
        payload: Any = None,
        *,
        timeout: float = 10.0,
    ) -> ExtResponse:
        """Send a generic `ClientMsg::Ext` request and await its `ServerMsg::ExtResp`."""
        req_id = self._next_req_id()
        loop = asyncio.get_running_loop()
        pend = _AsyncPending(
            req_id=req_id,
            idle_timeout_s=max(0.1, float(timeout)),
            future=loop.create_future(),
            is_ext=True,
        )
        self._pending[req_id] = pend
        await self._send_required(
            {
                "type": "ext",
                "client_req_id": req_id,
                "channel": str(channel),
                "payload": _encode_ext_payload(payload),
            }
        )
        res = await self._await_with_idle_timeout(pend)
        if not isinstance(res, ExtResponse):
            return ExtResponse(
                ok=False,
                error_code="TIMEOUT",
                error=f"timed out waiting for ext_resp on channel {channel!r}",
            )
        return res

    # -------------------------------------------------------- Connection management

    def _resolve_endpoint_and_token(self) -> tuple[str, int, str]:
        if self._explicit_endpoint and self._explicit_token:
            host, port_s = self._explicit_endpoint.rsplit(":", 1)
            return host, int(port_s), self._explicit_token
        info = load_discovery(self.discovery_path)
        host, port = info.host_port
        return host, port, info.token

    async def _establish_connection(self) -> None:
        host, port, token = self._resolve_endpoint_and_token()
        reader, writer = await asyncio.wait_for(
            asyncio.open_connection(host, port), timeout=self.connect_timeout
        )
        sock = writer.get_extra_info("socket")
        if sock is not None:
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        try:
            await write_ipc_frame_async(
                writer,
                {
                    "type": "hello",
                    "token": token,
                    "client_name": self.client_name,
                    "sdk_version": SDK_VERSION,
                    "defer_initial_replay": self._defer_initial_replay,
                },
            )
            ack = await asyncio.wait_for(read_ipc_frame_async(reader), timeout=self.connect_timeout)
            if not ack or ack.get("type") != "hello_ack" or not ack.get("ok"):
                raise AuthError(str((ack or {}).get("error") or "handshake rejected"))
            if isinstance(ack.get("status"), dict):
                self._status = DaemonStatus.from_wire(ack["status"])
            await write_ipc_frame_async(writer, {"type": "subscribe", **self._sub_cfg})
        except Exception:
            writer.close()
            try:
                await writer.wait_closed()
            except Exception:
                pass
            raise

        self._reader = reader
        self._writer = writer
        self._connected = True

    async def _close_transport(self) -> None:
        self._connected = False
        w, self._writer = self._writer, None
        self._reader = None
        if w is not None:
            w.close()
            try:
                await w.wait_closed()
            except Exception:
                pass

    async def _send_required(self, msg: dict[str, Any]) -> None:
        async with self._write_lock:
            if self._writer is None:
                raise ConnectionClosedError("not connected to wow-bridge daemon")
            await write_ipc_frame_async(self._writer, msg)

    def _next_req_id(self) -> int:
        self._req_seq += 1
        return self._req_seq

    async def _reader_loop(self) -> None:
        backoff = 0.2
        while not self._closed:
            if self._reader is None:
                if not self.auto_reconnect:
                    break
                await asyncio.sleep(backoff)
                backoff = min(2.0, backoff * 2.0)
                try:
                    await self._establish_connection()
                    backoff = 0.2
                    self._schedule_reconnect_cbs()
                except Exception as exc:
                    log.debug("async wow-bridge reconnect failed: %s", exc)
                continue

            try:
                msg = await read_ipc_frame_async(self._reader)
                if msg is None:
                    raise ConnectionClosedError("EOF from daemon")
                self._dispatch_server_msg(msg)
                backoff = 0.2
            except asyncio.CancelledError:
                raise
            except Exception as exc:
                if self._closed:
                    break
                log.debug("async wow-bridge connection lost: %s", exc)
                await self._close_transport()
                self._fail_all_pending(ResponseStatus.TIMEOUT_UNCERTAIN, "connection lost")

    def _schedule_reconnect_cbs(self) -> None:
        cbs = list(self._reconnect_cbs)
        if not cbs:
            return

        async def _runner() -> None:
            for cb in cbs:
                try:
                    res = cb()
                    if inspect.isawaitable(res):
                        await res
                except Exception:
                    log.exception("async reconnect callback error")

        asyncio.create_task(_runner(), name=f"wb-async-reconn-{self.client_name}")

    def _fail_all_pending(self, status: ResponseStatus, reason: str) -> None:
        pending = list(self._pending.values())
        self._pending.clear()
        for p in pending:
            if p.is_ext:
                if not p.future.done():
                    p.future.set_result(
                        ExtResponse(
                            ok=False,
                            error_code="CONNECTION_CLOSED",
                            error=reason,
                        )
                    )
            else:
                resp = CallResponse(status=status, codec=CodecKind.RAW, raw=b"", data=None, error=reason)
                if p.stream_queue is not None:
                    p.stream_queue.put_nowait(resp)
                if not p.future.done():
                    p.future.set_result(resp)

    def _dispatch_server_msg(self, msg: dict[str, Any]) -> None:
        mtype = msg.get("type")
        if mtype == "pong":
            fut = self._pings.get(int(msg.get("seq", 0)))
            if fut and not fut.done():
                fut.set_result(time.perf_counter())
            return

        if mtype == "state_frame":
            fast_seq = int(msg.get("fast_seq", 0))
            cap_ns = int(msg.get("captured_at_ns", 0))
            chat_open = bool(msg.get("chat_open", False))
            cmd_open = bool(msg.get("cmd_box_open", False))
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
                self._states[(upd.ns, upd.name)] = upd
            for w in list(self._state_waiters):
                w.set()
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
            for ns, nm, q in self._event_queues:
                if ns == ev.ns and (nm is None or nm == ev.name):
                    try:
                        q.put_nowait(ev)
                    except asyncio.QueueFull:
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
            for ns, nm, q in self._stream_queues:
                if ns == sm.ns and (nm is None or nm == sm.name):
                    try:
                        q.put_nowait(sm)
                    except asyncio.QueueFull:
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
            for q in self._aux_queues:
                try:
                    q.put_nowait(roi)
                except asyncio.QueueFull:
                    pass
            return

        if mtype in ("glyph_snapshot", "glyph_delta"):
            rev = int(msg.get("rev", 0))
            cap_ns = int(msg.get("captured_at_ns", 0))
            avail = bool(msg.get("available", False))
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
            upd = GlyphUpdate(
                rev=rev,
                available=avail,
                captured_at_ns=cap_ns,
                modules=dict(self._glyph_modules),
                updated_ids=updated_ids,
                removed_ids=removed_ids,
            )
            touched = set(updated_ids) | set(removed_ids)
            for filter_mid, q in self._glyph_queues:
                if filter_mid is None or filter_mid in touched:
                    try:
                        q.put_nowait(upd)
                    except asyncio.QueueFull:
                        pass
            return

        if mtype == "call_progress":
            pend = self._pending.get(int(msg["client_req_id"]))
            if pend:
                pend.last_activity = time.monotonic()
                if pend.on_progress:
                    pend.on_progress(int(msg["received_chunks"]), int(msg["total_chunks"]))
            return

        if mtype == "call_stream_chunk":
            req_id = int(msg["client_req_id"])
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
                pend.stream_queue.put_nowait(batch)
                if batch.is_final:
                    self._pending.pop(req_id, None)
                    pend.stream_queue.put_nowait(None)
            return

        if mtype == "query_result":
            req_id = int(msg["client_req_id"])
            pend = self._pending.pop(req_id, None)
            if pend and not pend.future.done():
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
                pend.future.set_result(
                    QueryBatchResponse(
                        results=items,
                        rtt_ms=float(msg.get("rtt_ms", 0.0)),
                        retries=int(msg.get("retries", 0)),
                    )
                )
            return

        if mtype == "call_result":
            req_id = int(msg["client_req_id"])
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
                if pend.stream_queue is not None:
                    pend.stream_queue.put_nowait(resp)
                if not pend.future.done():
                    pend.future.set_result(resp)
            return

        if mtype == "press_key_result":
            req_id = int(msg["client_req_id"])
            pend = self._pending.pop(req_id, None)
            if pend and not pend.future.done():
                st = ResponseStatus(msg["status"])
                pend.future.set_result(
                    PressKeyResponse(
                        status=st,
                        error=msg.get("error"),
                        rtt_ms=float(msg.get("rtt_ms", 0.0)),
                    )
                )
            return

        if mtype == "manifest":
            self._manifest = dict(msg)
            return

        if mtype == "status":
            self._status = DaemonStatus.from_wire(msg)
            return

        if mtype == "ext_resp":
            req_id = int(msg["client_req_id"])
            pend = self._pending.pop(req_id, None)
            if pend and not pend.future.done():
                raw = bytes(msg.get("payload", b""))
                pend.future.set_result(
                    ExtResponse(
                        ok=bool(msg.get("ok", False)),
                        error_code=msg.get("error_code"),
                        error=msg.get("error"),
                        raw=raw,
                        data=_decode_ext_payload(raw),
                    )
                )
            return

        if mtype == "ext_event":
            raw = bytes(msg.get("payload", b""))
            ev = ExtEvent(
                channel=str(msg["channel"]),
                rev=int(msg.get("rev", 0)),
                raw=raw,
                data=_decode_ext_payload(raw),
            )
            cbs = list(self._ext_event_cbs.get(ev.channel, ())) + list(
                self._ext_event_cbs.get(None, ())
            )
            for cb in cbs:
                try:
                    res = cb(ev)
                    if inspect.isawaitable(res):
                        asyncio.create_task(res)
                except Exception:
                    log.exception("async ext_event callback error")
            for ch, q in self._ext_event_queues:
                if ch is None or ch == ev.channel:
                    try:
                        q.put_nowait(ev)
                    except asyncio.QueueFull:
                        pass

    async def _await_with_idle_timeout(self, pend: _AsyncPending) -> Any | None:
        while not pend.future.done():
            left = pend.idle_timeout_s - (time.monotonic() - pend.last_activity)
            if left <= 0:
                self._pending.pop(pend.req_id, None)
                return None
            try:
                return await asyncio.wait_for(asyncio.shield(pend.future), timeout=min(left, 0.05))
            except asyncio.TimeoutError:
                continue
        return pend.future.result()


class AsyncAppHandle:
    """Namespace-scoped async handle exposing all 4 wow-bridge primitives."""

    def __init__(self, client: AsyncWowBridgeClient, namespace: str) -> None:
        self._client = client
        self.namespace = namespace

    def state(self, name: str) -> Any | None:
        u = self._client._states.get((self.namespace, name))
        return u.data if u is not None else None

    async def wait_state(
        self, name: str, predicate: Callable[[Any], bool], timeout: float | None = None
    ) -> Any | None:
        deadline = None if timeout is None else time.monotonic() + timeout
        ev = asyncio.Event()
        self._client._state_waiters.append(ev)
        try:
            while not self._client._closed:
                u = self._client._states.get((self.namespace, name))
                if u is not None and predicate(u.data):
                    return u.data
                ev.clear()
                if deadline is not None:
                    left = deadline - time.monotonic()
                    if left <= 0:
                        return None
                    try:
                        await asyncio.wait_for(ev.wait(), timeout=min(left, 0.1))
                    except asyncio.TimeoutError:
                        continue
                else:
                    await ev.wait()
            return None
        finally:
            if ev in self._client._state_waiters:
                self._client._state_waiters.remove(ev)

    async def events(
        self, name: str | None = None, *, maxsize: int = 256
    ) -> AsyncIterator[EventMessage]:
        q: asyncio.Queue[EventMessage] = asyncio.Queue(maxsize=maxsize)
        entry = (self.namespace, name, q)
        self._client._event_queues.append(entry)
        try:
            while not self._client._closed:
                yield await q.get()
        finally:
            if entry in self._client._event_queues:
                self._client._event_queues.remove(entry)

    async def streams(
        self, name: str | None = None, *, maxsize: int = 256
    ) -> AsyncIterator[StreamMessage]:
        q: asyncio.Queue[StreamMessage] = asyncio.Queue(maxsize=maxsize)
        entry = (self.namespace, name, q)
        self._client._stream_queues.append(entry)
        try:
            while not self._client._closed:
                yield await q.get()
        finally:
            if entry in self._client._stream_queues:
                self._client._stream_queues.remove(entry)

    async def query(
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
        batch = await self.query_many(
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

    async def query_many(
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
        loop = asyncio.get_running_loop()
        pend = _AsyncPending(
            req_id=req_id,
            idle_timeout_s=idle_timeout,
            future=loop.create_future(),
            on_progress=on_progress,
        )
        self._client._pending[req_id] = pend
        await self._client._send_required(
            {
                "type": "query",
                "client_req_id": req_id,
                "items": [
                    {
                        "ns": self.namespace,
                        "method": m,
                        "params": encode_payload(p, codec),
                        "codec": codec.value,
                    }
                    for m, p in items
                ],
                "idle_timeout_ms": int(idle_timeout * 1000),
                "max_retries": max(0, int(max_retries)),
                "retry_on_chunk_loss": bool(retry_on_chunk_loss),
                "max_sack_rounds": max(0, int(max_sack_rounds)),
            }
        )
        res = await self._client._await_with_idle_timeout(pend)
        if not isinstance(res, QueryBatchResponse):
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
        return res

    async def call(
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
        loop = asyncio.get_running_loop()
        pend = _AsyncPending(
            req_id=req_id,
            idle_timeout_s=idle_timeout,
            future=loop.create_future(),
            on_progress=on_progress,
        )
        self._client._pending[req_id] = pend
        await self._client._send_required(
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
        res = await self._client._await_with_idle_timeout(pend)
        if not isinstance(res, CallResponse):
            resp = CallResponse(
                status=ResponseStatus.TIMEOUT_UNCERTAIN,
                codec=codec,
                raw=b"",
                data=None,
                error="idle timeout waiting for call result",
            )
        else:
            resp = res
        if raise_on_error and not resp.ok:
            raise CallError(resp.status, resp.error or "", resp.data)
        return resp

    async def call_stream(
        self,
        method: str,
        params: Any = None,
        *,
        codec: CodecKind = CodecKind.MINIPACK,
        idle_timeout: float = 5.0,
    ) -> AsyncIterator[StreamBatch]:
        req_id = self._client._next_req_id()
        loop = asyncio.get_running_loop()
        sq: asyncio.Queue[StreamBatch | CallResponse | None] = asyncio.Queue()
        pend = _AsyncPending(
            req_id=req_id,
            idle_timeout_s=idle_timeout,
            future=loop.create_future(),
            stream_queue=sq,
        )
        self._client._pending[req_id] = pend
        await self._client._send_required(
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
                    item = await asyncio.wait_for(sq.get(), timeout=idle_timeout)
                except asyncio.TimeoutError as exc:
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
            self._client._pending.pop(req_id, None)
