"""wow-bridge Python SDK public API."""

from wow_bridge import lz, minipack
from wow_bridge.async_client import AsyncAppHandle, AsyncWowBridgeClient
from wow_bridge.client import AppHandle, WowBridgeClient
from wow_bridge.discovery import load_discovery, resolve_discovery_path
from wow_bridge.types import (
    AuthError,
    AuxRoiFrame,
    CallError,
    CallResponse,
    ChannelMetrics,
    CodecKind,
    ConnectionClosedError,
    ControlAction,
    DaemonStatus,
    DiscoveryInfo,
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
    WowBridgeError,
)

__version__ = "0.1.0"

__all__ = [
    "AppHandle",
    "AsyncAppHandle",
    "AsyncWowBridgeClient",
    "AuthError",
    "AuxRoiFrame",
    "CallError",
    "CallResponse",
    "ChannelMetrics",
    "CodecKind",
    "ConnectionClosedError",
    "ControlAction",
    "DaemonStatus",
    "DiscoveryInfo",
    "EventMessage",
    "ExtEvent",
    "ExtResponse",
    "GlyphModuleState",
    "GlyphUpdate",
    "PressKeyResponse",
    "QueryBatchResponse",
    "QueryItemResponse",
    "ResponseStatus",
    "StateUpdate",
    "StreamBatch",
    "StreamMessage",
    "StreamMode",
    "WowBridgeClient",
    "WowBridgeError",
    "load_discovery",
    "lz",
    "minipack",
    "resolve_discovery_path",
]
