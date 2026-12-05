"""Shared data types, enums, and exceptions for the wow-bridge Python SDK."""

from __future__ import annotations

from dataclasses import dataclass, field
from enum import Enum
from typing import Any


class CodecKind(str, Enum):
    RAW = "raw"
    MINIPACK = "minipack"


class StreamMode(str, Enum):
    ORDERED = "ordered"
    LATEST = "latest"


class ResponseStatus(str, Enum):
    OK = "ok"
    NO_HANDLER = "no_handler"
    UNREADABLE = "unreadable"
    BAD_PARAMS = "bad_params"
    BUSY = "busy"
    REJECTED = "rejected"
    PENDING_CLICK = "pending_click"
    EXPIRED = "expired"
    FAILED = "failed"
    STREAM_FINAL = "stream_final"
    UPLINK_DISABLED = "uplink_disabled"
    TIMEOUT_UNCERTAIN = "timeout_uncertain"


class ControlAction(str, Enum):
    PAUSE = "pause"
    RESUME = "resume"
    RELOCATE = "relocate"
    SET_READONLY = "set_readonly"
    SET_INTERACTIVE = "set_interactive"
    SYNC_MANIFEST = "sync_manifest"


class WowBridgeError(Exception):
    """Base SDK exception."""


class ConnectionClosedError(WowBridgeError):
    """Raised when the IPC connection is closed or unavailable."""


class AuthError(WowBridgeError):
    """Raised when the daemon rejects the session token."""


class CallError(WowBridgeError):
    """Raised when a remote call fails with a non-OK ResponseStatus."""

    def __init__(self, status: ResponseStatus, message: str = "", data: Any = None) -> None:
        self.status = status
        self.data = data
        super().__init__(f"{status.value}: {message}" if message else status.value)


@dataclass(frozen=True, slots=True)
class DiscoveryInfo:
    pid: int
    version: str
    endpoint: str
    token: str
    started_at_unix: int = 0

    @property
    def host_port(self) -> tuple[str, int]:
        host, port_str = self.endpoint.rsplit(":", 1)
        return host, int(port_str)


@dataclass(frozen=True, slots=True)
class StateUpdate:
    ns: str
    name: str
    ns_id: int
    slot_id: int
    fast_seq: int
    captured_at_ns: int
    chat_open: bool
    cmd_box_open: bool
    codec: CodecKind
    raw: bytes
    data: Any


@dataclass(frozen=True, slots=True)
class EventMessage:
    ns: str
    name: str
    ns_id: int
    topic_id: int
    seq: int
    lost: int
    received_at_ns: int
    codec: CodecKind
    raw: bytes
    data: Any


@dataclass(frozen=True, slots=True)
class StreamMessage:
    ns: str
    name: str
    ns_id: int
    topic_id: int
    mode: StreamMode
    seq: int
    chunk_count: int
    received_at_ns: int
    codec: CodecKind
    raw: bytes
    data: Any


@dataclass(frozen=True, slots=True)
class AuxRoiFrame:
    lane_id: int
    captured_at_ns: int
    width: int
    height: int
    offset_x_px: int
    offset_y_px: int
    rgb: bytes


@dataclass(frozen=True, slots=True)
class GlyphModuleState:
    """Decoded state of a single business-agnostic Glyph Canvas module."""

    mod_id: str
    complete: bool
    rows: tuple[tuple[str | None, ...], ...]

    @classmethod
    def from_wire(cls, mod_id: str, d: dict[str, Any]) -> GlyphModuleState:
        raw_rows = d.get("rows") or []
        rows = tuple(
            tuple(None if cell is None else str(cell) for cell in r)
            for r in raw_rows
        )
        return cls(
            mod_id=mod_id,
            complete=bool(d.get("complete", False)),
            rows=rows,
        )


@dataclass(frozen=True, slots=True)
class GlyphUpdate:
    """Snapshot or delta update emitted by Rust `wb-glyph` over IPC."""

    rev: int
    available: bool
    captured_at_ns: int
    modules: dict[str, GlyphModuleState]
    updated_ids: tuple[str, ...]
    removed_ids: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class StreamBatch:
    batch_seq: int
    is_final: bool
    codec: CodecKind
    raw: bytes
    data: Any


@dataclass(frozen=True, slots=True)
class QueryItemResponse:
    ns: str
    method: str
    status: ResponseStatus
    codec: CodecKind
    raw: bytes
    data: Any
    error: str | None = None

    @property
    def ok(self) -> bool:
        return self.status == ResponseStatus.OK


@dataclass(frozen=True, slots=True)
class QueryBatchResponse:
    results: dict[str, QueryItemResponse]
    rtt_ms: float
    retries: int


@dataclass(frozen=True, slots=True)
class CallResponse:
    status: ResponseStatus
    codec: CodecKind
    raw: bytes
    data: Any
    error: str | None = None
    rtt_ms: float = 0.0

    @property
    def ok(self) -> bool:
        return self.status == ResponseStatus.OK


@dataclass(frozen=True, slots=True)
class PressKeyResponse:
    """Result of a physical `press_key` injection request."""

    status: ResponseStatus
    error: str | None = None
    rtt_ms: float = 0.0

    @property
    def ok(self) -> bool:
        return self.status == ResponseStatus.OK


@dataclass(frozen=True, slots=True)
class ExtResponse:
    """Response to a generic `ClientMsg::Ext` extension request."""

    ok: bool
    error_code: str | None = None
    error: str | None = None
    raw: bytes = b""
    data: Any = None


@dataclass(frozen=True, slots=True)
class ExtEvent:
    """Server-pushed extension notification on a named channel."""

    channel: str
    rev: int
    raw: bytes = b""
    data: Any = None


@dataclass(frozen=True, slots=True)
class ChannelMetrics:
    capture_backend: str = ""
    capture_us_avg: int = 0
    capture_us_p95: int = 0
    decode_us_avg: int = 0
    fast_hz: float = 0.0
    fast_kbps: float = 0.0
    data_blocks_per_sec: float = 0.0
    data_kbps: float = 0.0
    aux_roi_hz: float = 0.0
    pipeline_delay_ms_avg: float = 0.0
    pipeline_delay_ms_p95: float = 0.0
    state_interval_ms_avg: float = 0.0
    state_interval_ms_p95: float = 0.0
    uplink_inject_ms_avg: float = 0.0
    rpc_rtt_ms_last: float = 0.0
    rpc_rtt_ms_avg: float = 0.0
    rpc_rtt_ms_p95: float = 0.0
    blocks_accepted: int = 0
    blocks_duplicated: int = 0
    blocks_lost_est: int = 0
    reassembly_in_flight: int = 0
    reassembly_corrupt: int = 0
    reassembly_expired: int = 0
    addon_queue_packets: int = 0
    addon_queue_bytes: int = 0
    addon_dropped_packets: int = 0
    addon_data_tier: str = "OFF"
    uplink_queue_depth: int = 0
    pending_rpc_count: int = 0
    sack_retransmits: int = 0
    ipc_evicted_clients: int = 0
    glyph_available: bool = False
    glyph_rev: int = 0
    glyph_modules: int = 0
    glyph_cache_hit_rate: float = 0.0
    congestion: str = "none"
    congestion_reasons: list[str] = field(default_factory=list)

    @classmethod
    def from_wire(cls, d: dict[str, Any] | None) -> ChannelMetrics:
        if not isinstance(d, dict):
            return cls()
        return cls(
            capture_backend=str(d.get("capture_backend", "")),
            capture_us_avg=int(d.get("capture_us_avg", 0)),
            capture_us_p95=int(d.get("capture_us_p95", 0)),
            decode_us_avg=int(d.get("decode_us_avg", 0)),
            fast_hz=float(d.get("fast_hz", 0.0)),
            fast_kbps=float(d.get("fast_kbps", 0.0)),
            data_blocks_per_sec=float(d.get("data_blocks_per_sec", 0.0)),
            data_kbps=float(d.get("data_kbps", 0.0)),
            aux_roi_hz=float(d.get("aux_roi_hz", 0.0)),
            pipeline_delay_ms_avg=float(d.get("pipeline_delay_ms_avg", 0.0)),
            pipeline_delay_ms_p95=float(d.get("pipeline_delay_ms_p95", 0.0)),
            state_interval_ms_avg=float(d.get("state_interval_ms_avg", 0.0)),
            state_interval_ms_p95=float(d.get("state_interval_ms_p95", 0.0)),
            uplink_inject_ms_avg=float(d.get("uplink_inject_ms_avg", 0.0)),
            rpc_rtt_ms_last=float(d.get("rpc_rtt_ms_last", 0.0)),
            rpc_rtt_ms_avg=float(d.get("rpc_rtt_ms_avg", 0.0)),
            rpc_rtt_ms_p95=float(d.get("rpc_rtt_ms_p95", 0.0)),
            blocks_accepted=int(d.get("blocks_accepted", 0)),
            blocks_duplicated=int(d.get("blocks_duplicated", 0)),
            blocks_lost_est=int(d.get("blocks_lost_est", 0)),
            reassembly_in_flight=int(d.get("reassembly_in_flight", 0)),
            reassembly_corrupt=int(d.get("reassembly_corrupt", 0)),
            reassembly_expired=int(d.get("reassembly_expired", 0)),
            addon_queue_packets=int(d.get("addon_queue_packets", 0)),
            addon_queue_bytes=int(d.get("addon_queue_bytes", 0)),
            addon_dropped_packets=int(d.get("addon_dropped_packets", 0)),
            addon_data_tier=str(d.get("addon_data_tier", "OFF")),
            uplink_queue_depth=int(d.get("uplink_queue_depth", 0)),
            pending_rpc_count=int(d.get("pending_rpc_count", 0)),
            sack_retransmits=int(d.get("sack_retransmits", 0)),
            ipc_evicted_clients=int(d.get("ipc_evicted_clients", 0)),
            glyph_available=bool(d.get("glyph_available", False)),
            glyph_rev=int(d.get("glyph_rev", 0)),
            glyph_modules=int(d.get("glyph_modules", 0)),
            glyph_cache_hit_rate=float(d.get("glyph_cache_hit_rate", 0.0)),
            congestion=str(d.get("congestion", "none")),
            congestion_reasons=[str(r) for r in (d.get("congestion_reasons") or [])],
        )


@dataclass(frozen=True, slots=True)
class DaemonStatus:
    lock_state: str = "idle"
    uplink_mode: str = "readonly"
    foreground_ok: bool = False
    fps: float = 0.0
    crc_pass_rate: float = 1.0
    kbps: float = 0.0
    frames_dropped: int = 0
    connected_clients: int = 0
    active_lanes: list[dict[str, Any]] = field(default_factory=list)
    last_error: str | None = None
    metrics: ChannelMetrics = field(default_factory=ChannelMetrics)
    focus_on_command: bool = False

    @classmethod
    def from_wire(cls, d: dict[str, Any]) -> DaemonStatus:
        return cls(
            lock_state=str(d.get("lock_state", "idle")),
            uplink_mode=str(d.get("uplink_mode", "readonly")),
            foreground_ok=bool(d.get("foreground_ok", False)),
            focus_on_command=bool(d.get("focus_on_command", False)),
            fps=float(d.get("fps", 0.0)),
            crc_pass_rate=float(d.get("crc_pass_rate", 1.0)),
            kbps=float(d.get("kbps", 0.0)),
            frames_dropped=int(d.get("frames_dropped", 0)),
            connected_clients=int(d.get("connected_clients", 0)),
            active_lanes=list(d.get("active_lanes") or []),
            last_error=d.get("last_error"),
            metrics=ChannelMetrics.from_wire(d.get("metrics")),
        )
