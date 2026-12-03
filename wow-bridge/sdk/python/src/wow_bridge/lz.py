"""LZ-WB v1 byte-oriented LZSS compressor & decompressor.

Wire-exact match with `docs/PROTOCOL.md` §3 and `tests/vectors/lz_vectors.json`.
"""

from __future__ import annotations

from wow_bridge.minipack import decode_uvarint, encode_uvarint

MAX_WINDOW = 4096
MIN_MATCH = 3
MAX_MATCH = 18
MAX_DECOMPRESS_BYTES = 16 * 1024 * 1024


class LzError(ValueError):
    """Raised on malformed LZ-WB v1 streams."""


def compress(raw: bytes) -> bytes:
    out = bytearray(encode_uvarint(len(raw)))
    n = len(raw)
    if n == 0:
        return bytes(out)

    head: dict[int, int] = {}
    pos = 0
    while pos < n:
        ctrl_idx = len(out)
        out.append(0)
        ctrl = 0
        for bit in range(8):
            if pos >= n:
                break
            best_len = 0
            best_dist = 0
            if pos + MIN_MATCH <= n:
                h = (raw[pos] << 16) | (raw[pos + 1] << 8) | raw[pos + 2]
                cand = head.get(h)
                head[h] = pos
                if cand is not None:
                    dist = pos - cand
                    if 1 <= dist <= MAX_WINDOW:
                        max_l = min(n - pos, MAX_MATCH)
                        m = 0
                        while m < max_l and raw[cand + m] == raw[pos + m]:
                            m += 1
                        if m >= MIN_MATCH:
                            best_len = m
                            best_dist = dist

            if best_len >= MIN_MATCH:
                ctrl |= 1 << bit
                token = ((best_dist - 1) << 4) | (best_len - MIN_MATCH)
                out.append((token >> 8) & 0xFF)
                out.append(token & 0xFF)
                stop = min(pos + best_len, n - 2)
                for k in range(pos + 1, stop):
                    hk = (raw[k] << 16) | (raw[k + 1] << 8) | raw[k + 2]
                    head[hk] = k
                pos += best_len
            else:
                out.append(raw[pos])
                pos += 1
        out[ctrl_idx] = ctrl

    return bytes(out)


def decompress(comp: bytes) -> bytes:
    target_len, pos = decode_uvarint(comp, 0)
    if target_len > MAX_DECOMPRESS_BYTES:
        raise LzError(f"uncompressed_len {target_len} exceeds 16MiB limit")
    if target_len == 0:
        return b""

    out = bytearray()
    comp_len = len(comp)
    while len(out) < target_len:
        if pos >= comp_len:
            raise LzError("unexpected EOF reading ctrl byte")
        ctrl = comp[pos]
        pos += 1
        for _ in range(8):
            if len(out) >= target_len:
                break
            is_match = (ctrl & 1) != 0
            ctrl >>= 1
            if not is_match:
                if pos >= comp_len:
                    raise LzError("unexpected EOF reading literal")
                out.append(comp[pos])
                pos += 1
            else:
                if pos + 2 > comp_len:
                    raise LzError("unexpected EOF reading match token")
                token = (comp[pos] << 8) | comp[pos + 1]
                pos += 2
                dist = (token >> 4) + 1
                mlen = (token & 0x0F) + MIN_MATCH
                if dist > len(out):
                    raise LzError("invalid match distance")
                if len(out) + mlen > target_len:
                    raise LzError("match overflows target_len")
                for _ in range(mlen):
                    out.append(out[-dist])
    return bytes(out)
