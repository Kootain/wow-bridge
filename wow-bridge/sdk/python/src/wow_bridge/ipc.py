"""Length-prefixed MessagePack IPC framing for both sync sockets and asyncio streams."""

from __future__ import annotations

import asyncio
import socket
import struct
from typing import Any

import msgpack

from wow_bridge.minipack import decode as mp_decode
from wow_bridge.minipack import encode as mp_encode
from wow_bridge.types import CodecKind, ConnectionClosedError, WowBridgeError

MAX_IPC_FRAME_BYTES = 16 * 1024 * 1024


def encode_ipc_frame(msg: dict[str, Any]) -> bytes:
    body = msgpack.packb(msg, use_bin_type=True)
    if len(body) > MAX_IPC_FRAME_BYTES:
        raise WowBridgeError(f"IPC frame exceeds max size ({len(body)} > {MAX_IPC_FRAME_BYTES})")
    return struct.pack(">I", len(body)) + body


def decode_ipc_body(body: bytes) -> dict[str, Any]:
    val = msgpack.unpackb(body, raw=False)
    if not isinstance(val, dict):
        raise WowBridgeError(f"Expected IPC map frame, got {type(val).__name__}")
    return val


def recv_exact_sync(sock: socket.socket, n: int) -> bytes | None:
    """Read exact `n` bytes from blocking socket. Returns None on clean EOF before first byte."""
    chunks = bytearray()
    while len(chunks) < n:
        try:
            piece = sock.recv(n - len(chunks))
        except OSError as exc:
            raise ConnectionClosedError(str(exc)) from exc
        if not piece:
            if not chunks:
                return None
            raise ConnectionClosedError("unexpected EOF mid-frame")
        chunks.extend(piece)
    return bytes(chunks)


def read_ipc_frame_sync(sock: socket.socket) -> dict[str, Any] | None:
    hdr = recv_exact_sync(sock, 4)
    if hdr is None:
        return None
    (length,) = struct.unpack(">I", hdr)
    if length == 0 or length > MAX_IPC_FRAME_BYTES:
        raise WowBridgeError(f"Invalid incoming IPC frame length: {length}")
    body = recv_exact_sync(sock, length)
    if body is None:
        raise ConnectionClosedError("unexpected EOF reading IPC body")
    return decode_ipc_body(body)


def write_ipc_frame_sync(sock: socket.socket, msg: dict[str, Any]) -> None:
    frame = encode_ipc_frame(msg)
    try:
        sock.sendall(frame)
    except OSError as exc:
        raise ConnectionClosedError(str(exc)) from exc


async def read_ipc_frame_async(reader: asyncio.StreamReader) -> dict[str, Any] | None:
    try:
        hdr = await reader.readexactly(4)
    except asyncio.IncompleteReadError as exc:
        if not exc.partial:
            return None
        raise ConnectionClosedError("unexpected EOF mid-header") from exc
    except OSError as exc:
        raise ConnectionClosedError(str(exc)) from exc

    (length,) = struct.unpack(">I", hdr)
    if length == 0 or length > MAX_IPC_FRAME_BYTES:
        raise WowBridgeError(f"Invalid incoming IPC frame length: {length}")
    try:
        body = await reader.readexactly(length)
    except (asyncio.IncompleteReadError, OSError) as exc:
        raise ConnectionClosedError("unexpected EOF reading IPC body") from exc
    return decode_ipc_body(body)


async def write_ipc_frame_async(writer: asyncio.StreamWriter, msg: dict[str, Any]) -> None:
    frame = encode_ipc_frame(msg)
    try:
        writer.write(frame)
        await writer.drain()
    except OSError as exc:
        raise ConnectionClosedError(str(exc)) from exc


def encode_payload(params: Any, codec: CodecKind) -> bytes:
    if params is None:
        return b""
    if codec == CodecKind.RAW:
        if isinstance(params, (bytes, bytearray, memoryview)):
            return bytes(params)
        return str(params).encode("utf-8")
    return mp_encode(params, deterministic=True)


def decode_payload(raw: bytes, codec: CodecKind) -> Any:
    if codec == CodecKind.RAW or not raw:
        return raw if codec == CodecKind.RAW else None
    return mp_decode(raw)
