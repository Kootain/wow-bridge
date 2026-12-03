"""Golden vector parity tests: Python SDK (`minipack.py`, `lz.py`) vs Rust (`tests/vectors/*.json`)."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from wow_bridge import lz, minipack

VECTORS_DIR = Path(__file__).resolve().parents[3] / "tests" / "vectors"


def _normalize_vector_value(val):
    if isinstance(val, dict) and "__bytes_hex__" in val:
        return bytes.fromhex(val["__bytes_hex__"])
    if isinstance(val, dict):
        return {k: _normalize_vector_value(v) for k, v in val.items()}
    if isinstance(val, list):
        return [_normalize_vector_value(x) for x in val]
    return val


def test_minipack_and_base64url_golden_vectors() -> None:
    vectors = json.loads((VECTORS_DIR / "minipack_vectors.json").read_text(encoding="utf-8"))
    assert len(vectors) >= 10
    for v in vectors:
        py_val = _normalize_vector_value(v["value"])
        encoded = minipack.encode(py_val, deterministic=True)
        assert encoded.hex() == v["encoded_hex"], f"encode mismatch on {v['name']}"
        assert minipack.decode(encoded) == py_val, f"decode mismatch on {v['name']}"
        b64 = minipack.base64url_encode(encoded)
        assert b64 == v["base64url"], f"base64url encode mismatch on {v['name']}"
        assert minipack.base64url_decode(b64) == encoded, f"base64url decode mismatch on {v['name']}"


def test_lz_golden_vectors_and_oom_guard() -> None:
    vectors = json.loads((VECTORS_DIR / "lz_vectors.json").read_text(encoding="utf-8"))
    for v in vectors:
        raw = bytes.fromhex(v["raw_hex"])
        rust_comp = bytes.fromhex(v["compressed_hex"])
        assert lz.decompress(rust_comp) == raw, f"decompress Rust vector failed on {v['name']}"
        py_comp = lz.compress(raw)
        assert lz.decompress(py_comp) == raw, f"Python compress/decompress roundtrip failed on {v['name']}"

    # 16 MiB zip-bomb guard
    huge_hdr = minipack.encode_uvarint(17 * 1024 * 1024)
    with pytest.raises(lz.LzError):
        lz.decompress(huge_hdr)
