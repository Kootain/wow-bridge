"""MiniPack v1 binary codec & unpadded RFC 4648 Base64Url.

Byte-exact match with `docs/PROTOCOL.md` §§1.4, 1.5, 2 and `tests/vectors/minipack_vectors.json`.
"""

from __future__ import annotations

import base64
import struct
from typing import Any

TAG_NULL = 0x00
TAG_FALSE = 0x01
TAG_TRUE = 0x02
TAG_UINT = 0x03
TAG_NEGINT = 0x04
TAG_FLOAT64 = 0x05
TAG_STR = 0x06
TAG_BYTES = 0x07
TAG_ARRAY = 0x08
TAG_MAP = 0x09

MAX_SAFE_INT = 9_007_199_254_740_991  # 2^53 - 1
_MAX_DEPTH = 64


class MiniPackError(ValueError):
    """Raised on malformed MiniPack binary data."""


def encode_uvarint(n: int) -> bytes:
    if n < 0:
        raise MiniPackError(f"uvarint cannot encode negative int: {n}")
    out = bytearray()
    while n >= 128:
        out.append((n & 0x7F) | 0x80)
        n >>= 7
    out.append(n)
    return bytes(out)


def decode_uvarint(data: bytes | memoryview, pos: int = 0) -> tuple[int, int]:
    res = 0
    shift = 0
    end = len(data)
    for _ in range(9):
        if pos >= end:
            raise MiniPackError("truncated uvarint")
        b = data[pos]
        pos += 1
        res |= (b & 0x7F) << shift
        if (b & 0x80) == 0:
            return res, pos
        shift += 7
    raise MiniPackError("uvarint overflow")


def encode(value: Any, *, deterministic: bool = True) -> bytes:
    """Encode a Python object into MiniPack v1 bytes."""
    out = bytearray()
    _encode_into(value, out, deterministic)
    return bytes(out)


def _encode_into(val: Any, out: bytearray, deterministic: bool) -> None:
    if val is None:
        out.append(TAG_NULL)
    elif isinstance(val, bool):
        out.append(TAG_TRUE if val else TAG_FALSE)
    elif isinstance(val, int):
        if -MAX_SAFE_INT <= val <= MAX_SAFE_INT:
            if val >= 0:
                out.append(TAG_UINT)
                out.extend(encode_uvarint(val))
            else:
                out.append(TAG_NEGINT)
                out.extend(encode_uvarint(-val))
        else:
            out.append(TAG_FLOAT64)
            out.extend(struct.pack(">d", float(val)))
    elif isinstance(val, float):
        out.append(TAG_FLOAT64)
        out.extend(struct.pack(">d", val))
    elif isinstance(val, str):
        raw = val.encode("utf-8")
        out.append(TAG_STR)
        out.extend(encode_uvarint(len(raw)))
        out.extend(raw)
    elif isinstance(val, (bytes, bytearray, memoryview)):
        raw = bytes(val)
        out.append(TAG_BYTES)
        out.extend(encode_uvarint(len(raw)))
        out.extend(raw)
    elif isinstance(val, (list, tuple)):
        out.append(TAG_ARRAY)
        out.extend(encode_uvarint(len(val)))
        for item in val:
            _encode_into(item, out, deterministic)
    elif isinstance(val, dict):
        out.append(TAG_MAP)
        out.extend(encode_uvarint(len(val)))
        if deterministic and len(val) > 1:
            encoded_pairs = [(encode(k, deterministic=True), v) for k, v in val.items()]
            encoded_pairs.sort(key=lambda pair: pair[0])
            for k_bytes, v in encoded_pairs:
                out.extend(k_bytes)
                _encode_into(v, out, deterministic)
        else:
            for k, v in val.items():
                _encode_into(k, out, deterministic)
                _encode_into(v, out, deterministic)
    else:
        raise MiniPackError(f"unsupported MiniPack type: {type(val).__name__}")


def decode(data: bytes | bytearray | memoryview) -> Any:
    """Decode a MiniPack v1 byte buffer into a Python object."""
    mv = memoryview(data)
    val, _ = _decode_at(mv, 0, 0)
    return val


def _decode_at(data: memoryview, pos: int, depth: int) -> tuple[Any, int]:
    if depth > _MAX_DEPTH:
        raise MiniPackError("MiniPack max nesting depth exceeded")
    if pos >= len(data):
        raise MiniPackError("MiniPack unexpected EOF")
    tag = data[pos]
    pos += 1
    if tag == TAG_NULL:
        return None, pos
    if tag == TAG_FALSE:
        return False, pos
    if tag == TAG_TRUE:
        return True, pos
    if tag == TAG_UINT:
        return decode_uvarint(data, pos)
    if tag == TAG_NEGINT:
        mag, pos = decode_uvarint(data, pos)
        return -mag, pos
    if tag == TAG_FLOAT64:
        if pos + 8 > len(data):
            raise MiniPackError("truncated float64")
        (val,) = struct.unpack_from(">d", data, pos)
        return val, pos + 8
    if tag == TAG_STR:
        n, pos = decode_uvarint(data, pos)
        if pos + n > len(data):
            raise MiniPackError("truncated string")
        return bytes(data[pos : pos + n]).decode("utf-8", errors="replace"), pos + n
    if tag == TAG_BYTES:
        n, pos = decode_uvarint(data, pos)
        if pos + n > len(data):
            raise MiniPackError("truncated bytes")
        return bytes(data[pos : pos + n]), pos + n
    if tag == TAG_ARRAY:
        n, pos = decode_uvarint(data, pos)
        if n > 1_000_000:
            raise MiniPackError("array too large")
        items = []
        for _ in range(n):
            item, pos = _decode_at(data, pos, depth + 1)
            items.append(item)
        return items, pos
    if tag == TAG_MAP:
        n, pos = decode_uvarint(data, pos)
        if n > 1_000_000:
            raise MiniPackError("map too large")
        result: dict[Any, Any] = {}
        for _ in range(n):
            k, pos = _decode_at(data, pos, depth + 1)
            v, pos = _decode_at(data, pos, depth + 1)
            result[k] = v
        return result, pos
    raise MiniPackError(f"unknown MiniPack tag: {tag:#04x}")


def base64url_encode(raw: bytes) -> str:
    if not raw:
        return ""
    return base64.urlsafe_b64encode(raw).decode("ascii").rstrip("=")


def base64url_decode(text: str) -> bytes:
    if not text:
        return b""
    rem = len(text) % 4
    if rem == 1:
        raise MiniPackError("invalid base64url length")
    padded = text + ("=" * ((4 - rem) % 4))
    return base64.urlsafe_b64decode(padded.encode("ascii"))
