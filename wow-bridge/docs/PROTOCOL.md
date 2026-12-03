# wow-bridge Protocol Specification (v1)

This document is the **byte-exact Single Source of Truth (SSOT)** for all wire formats between:
- `addon/WowBridge/` (WoW Lua 5.1)
- `daemon/crates/wb-proto/` (Rust)
- `sdk/python/wow_bridge/` (Python)

All multi-byte integers are **Big-Endian (network byte order)** unless explicitly noted (LEB128 varints are little-endian base-128).

---

## 1. Checksums & Base Encodings

### 1.1 CRC8-SMBUS
- Polynomial: `0x07`, Init: `0x00`, RefIn: `false`, RefOut: `false`, XorOut: `0x00`.
- Check value: `CRC8("123456789") = 0xF4`.

### 1.2 CRC16-CCITT-FALSE
- Polynomial: `0x1021`, Init: `0xFFFF`, RefIn: `false`, RefOut: `false`, XorOut: `0x0000`.
- Check value: `CRC16("123456789") = 0x29B1`.
- Rendered in `/wb9` commands as 4 lowercase hex characters (`#%04x`).

### 1.3 IEEE CRC32
- Reflected polynomial: `0xEDB88320`, Init: `0xFFFFFFFF`, XorOut: `0xFFFFFFFF`.
- Check value: `CRC32("123456789") = 0xCBF43926`.

### 1.4 LEB128 Unsigned Varint (`uvarint`)
- Encodes non-negative integers `0 .. 2^53 - 1` (safe exact range in Lua 5.1 IEEE-754 double).
- Each byte stores 7 bits LSB-first; MSB (`0x80`) is `1` if more bytes follow, `0` on the last byte.

### 1.5 Base64Url (RFC 4648 §5, Unpadded)
- Alphabet: `ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_`.
- No `=` padding characters.
- In `/wb9` command tokens, an empty payload (`b""`) is represented by the single sentinel character `~` (not in Base64Url and not a WoW chat escape).

---

## 2. MiniPack v1 (Application Payload Codec)

Minimal self-describing binary codec mapping `Lua table ↔ Rust Value ↔ Python object`:

| Tag | Type | Encoding |
|---|---|---|
| `0x00` | `Null` (`nil`/`None`) | No payload bytes |
| `0x01` | `Bool(false)` | No payload bytes |
| `0x02` | `Bool(true)` | No payload bytes |
| `0x03` | `UInt` (`0 .. 2^53-1`) | `uvarint(value)` |
| `0x04` | `NegInt` (`-(2^53-1) .. -1`) | `uvarint(-value)` (e.g. `-1` → `0x04 0x01`) |
| `0x05` | `Float64` | 8-byte IEEE-754 Big-Endian binary64 |
| `0x06` | `Str` (UTF-8) | `uvarint(byte_len)` + `byte_len` UTF-8 bytes |
| `0x07` | `Bytes` (Raw binary) | `uvarint(byte_len)` + `byte_len` raw bytes |
| `0x08` | `Array` | `uvarint(count)` + `count` encoded values |
| `0x09` | `Map` | `uvarint(pair_count)` + `pair_count` × `(encoded_key, encoded_val)` |

Canonical encoding rule for tests/golden vectors: Map keys are sorted lexicographically by their encoded bytes when deterministic output is requested.

---

## 3. LZ-WB v1 (Lightweight Byte-Oriented LZSS Compression)

Used transparently when `FLAG_COMPRESSED = 1` on `DATA` Lane messages (typically payloads `> 512` bytes where compressed size `< raw size`).

### Wire Format
1. `uvarint(uncompressed_len)` (decoder MUST reject `uncompressed_len > 16_777_216` to prevent zip-bomb OOM).
2. Sequence of control groups until output reaches `uncompressed_len`:
   - `ctrl: u8` — 8 flags inspected LSB-first (`bit 0` through `bit 7`):
     - If bit is `0`: read 1 literal byte, append to output.
     - If bit is `1`: read 2 bytes big-endian `u16` token:
       - `dist = (token >> 4) + 1` (`1 .. 4096`)
       - `len  = (token & 0x0F) + 3` (`3 .. 18`)
       - Validate `dist <= output.len()`.
       - Copy `len` bytes sequentially from `output[output.len() - dist]` (byte-by-byte to support overlapping RLE copies when `dist < len`).
   - Stop immediately once `output.len() == uncompressed_len` (remaining unused bits in the final `ctrl` byte are `0` and have no trailing tokens).

---

## 4. Optical Physical Layer (Fixed Control Beacon + Dynamic Lanes)

### 4.1 Quantization Tables
- **4-level (6 bits/cell, R 2b | G 2b | B 2b MSB-first)**: `LEVELS_4 = [0, 85, 170, 255]`
  - Byte packing: 3 bytes ↔ 4 cells (MSB-first bit stream, zero-padded to cell boundary).
- **8-level (9 bits/cell, R 3b | G 3b | B 3b MSB-first)**: `LEVELS_8 = [0, 36, 73, 109, 146, 182, 219, 255]`
  - Byte packing: MSB-first 9-bit stream, zero-padded to cell boundary.

### 4.2 Color Matrix Calibration (macOS Display P3 / ICC / Night Shift)
Using observed Control Beacon black `K = cell(0, 2)` and primary patches `R = cell(3, 2)`, `G = cell(3, 3)`, `B = cell(3, 4)`:
1. Convert sRGB `[0..255]` → linear `[0..1]`.
2. Form 3×3 column matrix `M = [lin(R)-lin(K), lin(G)-lin(K), lin(B)-lin(K)]`.
3. If `|det(M)| >= 0.25`, compute `M_inv = inv(M)` and transform every sampled pixel: `corrected = linear_to_srgb(M_inv * (lin(px) - lin(K)))`.
4. Quantize each channel against the corrected gray ramp (`LEVELS_4` from Control Beacon `cell(0, 2..5)`, or `LEVELS_8` from Lane local row 0 `cols 0..7` when `LOCAL_CAL8 = 1`).

### 4.3 Fixed Control Beacon (`20 × 4`, always 4-level, default `cell_px = 4` → `80 × 16 px`)

**Chrome cells (15 cells)**:
- `(row=0, col=0..1)` TL Anchor: Magenta `(255,0,255)`, Cyan `(0,255,255)`
- `(row=0, col=2..5)` 4-level Gray Ramp: `0`, `85`, `170`, `255`
- `(row=0, col=18..19)` TR Anchor: Yellow `(255,255,0)`, Blue `(0,0,255)`
- `(row=3, col=0..1)` BL Anchor: Green `(0,255,0)`, Red `(255,0,0)`
- `(row=3, col=2..4)` Primary RGB Patches: Red `(255,0,0)`, Green `(0,255,0)`, Blue `(0,0,255)`
- `(row=3, col=18..19)` BR Anchor: White `(255,255,255)`, Magenta `(255,0,255)`

**Data cells (65 cells in scanline order = 390 bits → 48 bytes + 6 zero pad bits)**:
- Row 0: cols `6..17` (12 cells)
- Row 1: cols `0..19` (20 cells)
- Row 2: cols `0..19` (20 cells)
- Row 3: cols `5..17` (13 cells)

**48-Byte Control Beacon Payload**:

| Offset | Size | Field | Description |
|---|---|---|---|
| `0` | `2` | `magic` | `0x57 0x42` (`"WB"`) |
| `2` | `1` | `proto_ver` | `1` |
| `3` | `1` | `flags` | `b7=ACTIVE, b6=ERROR, b5=TOGGLE, b4=UPLINK_READY, b1=CMD_BOX_OPEN, b0=CHAT_OPEN` |
| `4` | `2` | `epoch_id` | `u16`, incremented on every `/reload` or addon init (persisted in SV) |
| `6` | `2` | `ctrl_seq` | `u16`, monotonic heartbeat / control update sequence |
| `8` | `1` | `layout_gen` | `u8`, incremented whenever any dynamic lane changes geometry/encoding/visibility |
| `9` | `1` | `lane_count` | `u8` (`0..4`) |
| `10` | `32` | `lanes[0..4]` | 4 × 8-byte Lane Descriptors (unused slots zeroed) |
| `42` | `2` | `reserved` | `0x0000` |
| `44` | `4` | `ctrl_crc32` | IEEE CRC32 over bytes `[0..44)` |

**Lane Descriptor (8 bytes)**:

| Offset | Size | Field | Description |
|---|---|---|---|
| `0` | `1` | `lane_id_type` | `[7:4]` `lane_id (0..15)` \| `[3:0]` `lane_type` (`0=FAST`, `1=DATA`, `2=AUX_ROI`) |
| `1` | `1` | `encoding` | `[7:6]` `levels` (`0=4-level`, `1=8-level`) \| `[5:2]` `cell_px (2..15)` \| `[1]` `LOCAL_CAL8` \| `[0]` reserved |
| `2` | `2` | `offset_x_px` | `i16` physical pixel X offset relative to Control Beacon top-left |
| `4` | `2` | `offset_y_px` | `i16` physical pixel Y offset relative to Control Beacon top-left |
| `6` | `1` | `cols` | `u8` (`1..255`). For `AUX_ROI`: ROI width = `cols * cell_px` |
| `7` | `1` | `rows` | `u8` (`1..255`). For `AUX_ROI`: ROI height = `rows * cell_px` |

---

## 5. Dynamic Lane Framing

### 5.1 `FAST` Lane (`lane_type = 0`, Ultra-Low Latency `State`)
- Cell scan order: row-major across all `cols × rows` cells (skipping `(0, 0..7)` if `LOCAL_CAL8 = 1`).
- Frame layout (13 bytes overhead):

| Offset | Size | Field | Description |
|---|---|---|---|
| `0` | `2` | `magic` | `0x57 0x46` (`"WF"`) |
| `2` | `1` | `layout_gen` | Must equal Control Beacon `layout_gen` |
| `3` | `1` | `flags` | Reserved (`0`) |
| `4` | `2` | `fast_seq` | `u16`, incremented whenever any State bytes change |
| `6` | `2` | `payload_len` | `u16`, byte length of State TLV block |
| `8` | `1` | `hdr_crc8` | CRC8-SMBUS over `[0..8)` |
| `9` | `N` | `tlv_entries` | Concatenated `[ns_id: u8][slot_id: u8][codec: u8][len: u16be][data: len bytes]` (`codec: 0=RAW, 1=MINIPACK`; Lua safety cap `2048 B`/slot, soft hint `> 512 B`) |
| `9+N` | `4` | `frame_crc32` | IEEE CRC32 over `[0..9+N)` |

### 5.2 `DATA` Lane (`lane_type = 1`, `Event` / `Stream` / `Call` / `CTRL`)
- Cell scan order: row-major across all `cols × rows` cells (skipping `(0, 0..7)` if `LOCAL_CAL8 = 1`, where those 8 cells carry the 8-level gray ramp).
- Frame layout (13 bytes frame overhead):

| Offset | Size | Field | Description |
|---|---|---|---|
| `0` | `2` | `magic` | `0x57 0x44` (`"WD"`) |
| `2` | `1` | `layout_gen` | Must equal Control Beacon `layout_gen` |
| `3` | `1` | `flags` | Reserved (`0`) |
| `4` | `2` | `pkt_block_seq` | `u16`, incremented ONLY when advancing to a new packed block |
| `6` | `2` | `pkt_len` | `u16`, byte length of packed Packets |
| `8` | `1` | `hdr_crc8` | CRC8-SMBUS over `[0..8)` |
| `9` | `P` | `packets` | 1..M concatenated Packets |
| `9+P` | `4` | `frame_crc32` | IEEE CRC32 over `[0..9+P)` |

**Packet Envelope (12-byte Header + Payload + Optional 4-byte Whole-Message CRC32)**:

| Offset | Size | Field | Description |
|---|---|---|---|
| `0` | `1` | `ns_id` | `0 = System`, `1..255 = Registered App Namespace` |
| `1` | `1` | `kind_prio_flags` | `[7:5] kind (3b)` \| `[4:3] priority (2b: 0=CRIT,1=HIGH,2=NORM,3=LOW)` \| `[2] COMPRESSED` \| `[1] MINIPACK` \| `[0] HAS_MSG_CRC32` |
| `2` | `1` | `topic_id` | `0..255` (method / event / stream / ctrl opcode inside namespace) |
| `3` | `1` | `status_meta` | Status code for `RESPONSE`/`CALL_STREAM_CHUNK`; `repeat_idx` for `EVENT`; `schema_ver` for `STREAM`/`PUBLISH` |
| `4` | `2` | `corr_id` | `u16`: `STREAM`=msg_id, `EVENT`=persistent seq, `RESPONSE`/`CALL_STREAM_CHUNK`=call_id, `PUBLISH`=pub_seq, `CTRL`=ctrl_seq |
| `6` | `2` | `chunk_idx` | `u16` (`0 .. chunk_total-1`) |
| `8` | `2` | `chunk_total` | `u16` (`1 .. 65535`) |
| `10` | `2` | `payload_len` | `u16` bytes of payload in this chunk |
| `12` | `L` | `payload` | Chunk bytes |
| `12+L` | `0\|4` | `msg_crc32` | Present iff `HAS_MSG_CRC32 == 1` (`chunk_total > 1` & last chunk): IEEE CRC32 over full reassembled payload (before LZ decompression) |

**Packet `kind` Values**:
- `0 = STREAM` (`ordered` stream)
- `1 = EVENT` (persistent `u16` seq per `(ns_id, topic_id)`, default `repeat=3`, dedup window `2.0s`, exact `lost` calculation)
- `2 = RESPONSE` (unary `Call`/`Query` reply)
- `3 = PUBLISH` (`latest`-mode stream; coalesced in sender queue so stale snapshots never pile up)
- `4 = CTRL` (`ns_id = 0`: `1=HEARTBEAT`, `2=MANIFEST`, `3=TEST_PATTERN`)
- `5 = CALL_STREAM_CHUNK` (server-streaming RPC batch: payload begins with `batch_seq: u16` before actual MiniPack/raw body; `status_meta = 9 (STREAM_FINAL)` marks completion)

**Response `status_meta` Codes**:
`0=OK`, `1=NO_HANDLER`, `2=UNREADABLE`, `3=BAD_PARAMS`, `4=BUSY`, `5=REJECTED`, `6=PENDING_CLICK`, `7=EXPIRED`, `8=FAILED`, `9=STREAM_FINAL`.

For `6=PENDING_CLICK`, the response payload is MiniPack map: `{ "x": <0..10000>, "y": <0..10000>, "ttl_ms": <int> }`.

---

## 6. Uplink Protocol (`/wb9` Commands)

All uplink lines have the form:
```text
/wb9 <body> #<crc16_4hex>
```
Where `crc16_4hex` is `CRC16-CCITT-FALSE(utf8(body))` formatted as 4 lowercase hex digits. Maximum total line length is **250 bytes** (safely under WoW's 255-byte chat/EditBox cap).

### Command Forms
1. **Batch Read-Only Query (`q`)**:
   ```text
   /wb9 q <call_id> <ns>:<method> <b64url_or_~>[;<ns>:<method> <b64url_or_~>...] #<crc16>
   ```
2. **Idempotent Command / Stream Call (`c`)**:
   ```text
   /wb9 c <call_id> <ns>:<method> <flags_hex> <b64url_or_~> #<crc16>
   ```
   - `flags_hex`: `0` = normal unary call, `1` = allow hardware click, `2` = streaming call (`HandleStreamCall`).
3. **Multi-Part Uplink Chunk (`m`)** (used automatically when single line exceeds 250 bytes):
   ```text
   /wb9 m <call_id> <part_0idx>/<total> <ns>:<method> <flags_hex> <chunk_b64url> #<crc16>
   ```
4. **SACK Selective Retransmit (`r`)** (opt-in per request via `max_sack_rounds > 0`, **default OFF = 0** to protect the intrusive `/wb9` uplink):
   ```text
   /wb9 r <call_id> <ranges> #<crc16>
   ```
   - `<ranges>` is comma-separated 0-based indices or inclusive ranges, e.g., `17,83-85,142`.
5. **Manifest Sync (`sync`)**:
   ```text
   /wb9 sync <seq> #<crc16>
   ```

---

## 7. Related Specifications

- **Multi-Plugin Static Allocation, DRR Scheduling & Shrink-Safe MTU**: [TRANSPORT_SCHEDULING.md](TRANSPORT_SCHEDULING.md)
- **Universal Secret-Text Glyph Canvas (`AUX_ROI` + `WkGlyph.ttf`)**: [GLYPH_CANVAS.md](GLYPH_CANVAS.md)
- **Local Loopback MessagePack IPC & Telemetry**: [IPC_SPEC.md](IPC_SPEC.md)
