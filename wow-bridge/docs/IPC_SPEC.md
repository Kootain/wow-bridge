# wow-bridge Local IPC Specification (v1)

This document is the authoritative contract between:
- `daemon/crates/wb-ipc` (Rust server)
- `daemon/crates/wb-daemon` (Rust orchestration)
- `sdk/python/wow_bridge` (Python sync & async SDKs)

---

## 1. Transport, Discovery & Security

### 1.1 Transport
- **Protocol**: Localhost TCP (`127.0.0.1`), default port `19730` (fallback to `127.0.0.1:0` if busy).
- **Socket Options**: `TCP_NODELAY = true` MUST be set on both server and client sockets to preserve sub-millisecond `State` latency.
- **Framing**: Every IPC message is framed as:
  ```text
  [ length: u32 big-endian ][ body: MessagePack bytes ]
  ```
- **Max Frame Size**: `16 * 1024 * 1024` bytes (16 MiB, accommodates `AUX_ROI` raw pixel frames while preventing OOM). Frames exceeding this limit MUST cause immediate disconnect.

### 1.2 Discovery File (`daemon.json`)
On startup, `wb-ipc` generates a cryptographically random 128-bit session token (32 lowercase hex chars) and atomically writes (write `.tmp` then rename) the discovery file:
- **Windows**: `%LOCALAPPDATA%\wow-bridge\daemon.json`
- **macOS**: `~/Library/Application Support/wow-bridge/daemon.json`
- **Linux / Other**: `$XDG_RUNTIME_DIR/wow-bridge/daemon.json` (fallback `~/.cache/wow-bridge/daemon.json`)
- **Override (tests/multi-instance)**: Environment variable `WOW_BRIDGE_DISCOVERY_FILE`.
- **Permissions**: On Unix, directory `0700` and file `0600`.
- **Schema**:
  ```json
  {
    "pid": 18420,
    "version": "0.1.0",
    "endpoint": "127.0.0.1:19730",
    "token": "0123456789abcdef0123456789abcdef",
    "started_at_unix": 1764583200
  }
  ```
- On graceful shutdown, the daemon removes `daemon.json` (only if the file still matches its own `pid` and `token`).

---

## 2. Wire Schema (MessagePack)

Every MessagePack body is a **tagged map** with string key `"type"` (`str`) and typed fields matching `wb_types::ipc::ClientMsg` / `wb_types::ipc::ServerMsg` (`#[serde(tag = "type", rename_all = "snake_case")]`).

Binary fields MUST be serialized using MessagePack `bin` format (`serde_bytes`), never arrays of integers or Base64 strings.

### 2.1 Client → Daemon (`ClientMsg`)

1. **`hello`** (MUST be the very first message on a new connection; timeout 3s):
   ```json
   { "type": "hello", "token": "<32hex>", "client_name": "finsher", "sdk_version": "0.1.0" }
   ```
2. **`subscribe`** (replaces previous subscription filter for this connection):
   ```json
   {
     "type": "subscribe",
     "namespaces": ["wow.kit"],   // empty list = ALL namespaces
     "include_state": true,
     "include_events": true,
     "include_streams": true,
     "include_aux_roi": false,
     "include_glyph": true,
     "include_status": true
   }
   ```
3. **`ping`**:
   ```json
   { "type": "ping", "seq": 1 }
   ```
4. **`query`** (read-only idempotent single or batch query; retries & SACK default OFF to protect `/wb9`):
   ```json
   {
     "type": "query",
     "client_req_id": 101,
     "items": [
       { "ns": "wow.kit", "method": "bag.free", "params": "<MiniPack bin>", "codec": "minipack" }
     ],
     "idle_timeout_ms": 2000,
     "max_retries": 0,
     "retry_on_chunk_loss": false,
     "max_sack_rounds": 0
   }
   ```
5. **`call`** (side-effecting idempotent call or streaming call; SACK defaults OFF):
   ```json
   {
     "type": "call",
     "client_req_id": 102,
     "ns": "wow.kit",
     "method": "trade.accept",
     "params": "<MiniPack bin>",
     "codec": "minipack",
     "allow_hardware_click": true,
     "streaming": false,
     "idle_timeout_ms": 8000,
     "max_sack_rounds": 0
   }
   ```
6. **`control`** (daemon control command, e.g., from CLI):
   ```json
   { "type": "control", "action": "relocate" } // "pause" | "resume" | "relocate" | "set_readonly" | "set_interactive" | "sync_manifest"
   ```
7. **`press_key`** (validated physical key press into foreground WoW window; serialized on `UplinkWorker` alongside `/wb9` & hardware clicks):
   ```json
   {
     "type": "press_key",
     "client_req_id": 103,
     "key": "1",
     "modifiers": ["shift"],       // subset of ["shift", "ctrl", "alt"]; no Win/Meta/Cmd
     "hold_ms": 35,                // 1..=500 (default: 35)
     "ttl_ms": 250                 // 1..=5000 (default: 250); expires in queue if blocked by slower uplink
   }
   ```

### 2.2 Daemon → Client (`ServerMsg`)

1. **`hello_ack`**:
   ```json
   { "type": "hello_ack", "ok": true, "daemon_version": "0.1.0", "error": null, "status": { ... } }
   ```
2. **`pong`**:
   ```json
   { "type": "pong", "seq": 1 }
   ```
3. **`state_frame`** (pushed with per-client single-slot conflation):
   ```json
   {
     "type": "state_frame",
     "fast_seq": 1204,
     "captured_at_ns": 1764583200123456789,
     "chat_open": false,
     "cmd_box_open": false,
     "slots": [
       { "ns": "wow.kit", "name": "player", "ns_id": 2, "slot_id": 1, "codec": "raw", "payload": "<bin>" }
     ]
   }
   ```
4. **`event`**:
   ```json
   {
     "type": "event",
     "ns": "wow.kit",
     "name": "loot",
     "ns_id": 2,
     "topic_id": 3,
     "seq": 45,
     "lost": 0,
     "received_at_ns": 1764583200123456789,
     "codec": "minipack",
     "payload": "<bin>"
   }
   ```
5. **`stream`**:
   ```json
   {
     "type": "stream",
     "ns": "wow.ah",
     "name": "commodity.snapshot",
     "ns_id": 1,
     "topic_id": 4,
     "mode": "ordered",          // "ordered" | "latest"
     "seq": 88,
     "chunk_count": 3,
     "received_at_ns": 1764583200123456789,
     "codec": "raw",
     "payload": "<bin>"
   }
   ```
6. **`aux_roi`** (optional raw extended visual ROI; emitted **only** when ≥1 client subscribes with `include_aux_roi = true` so normal `wb-glyph` decoding stays zero-copy):
   ```json
   {
     "type": "aux_roi",
     "lane_id": 2,
     "captured_at_ns": 1764583200123456789,
     "width": 1280,
     "height": 480,
     "offset_x_px": 0,
     "offset_y_px": 24,
     "rgb": "<raw RGB24 bin>"
   }
   ```
7. **`glyph_snapshot`** (sent on new client connect / recovery when `include_glyph = true`):
   ```json
   {
     "type": "glyph_snapshot",
     "rev": 12,
     "captured_at_ns": 1764583200123456789,
     "available": true,
     "modules": {
       "demo_v": { "complete": true, "rows": [["hp", "372"], ["zone", "奥格瑞玛"]] }
     }
   }
   ```
8. **`glyph_delta`** (pushed only when `available` or ≥1 module changes; 0 bytes IPC on steady frames):
   ```json
   {
     "type": "glyph_delta",
     "base_rev": 12,
     "rev": 13,
     "captured_at_ns": 1764583200123456789,
     "available": true,
     "updated": { "demo_v": { "complete": true, "rows": [["hp", "350"], ["zone", "奥格瑞玛"]] } },
     "removed": []
   }
   ```
9. **`call_progress`** (progress updates for large responses):
   ```json
   { "type": "call_progress", "client_req_id": 101, "received_chunks": 40, "total_chunks": 200 }
   ```
8. **`call_stream_chunk`** (server-streaming RPC batch):
   ```json
   {
     "type": "call_stream_chunk",
     "client_req_id": 102,
     "batch_seq": 0,
     "is_final": false,
     "codec": "minipack",
     "payload": "<bin>"
   }
   ```
9. **`query_result`**:
   ```json
   {
     "type": "query_result",
     "client_req_id": 101,
     "results": [
       { "ns": "wow.kit", "method": "bag.free", "status": "ok", "codec": "minipack", "payload": "<bin>", "error": null }
     ],
     "rtt_ms": 420.5,
     "retries": 0
   }
   ```
10. **`call_result`**:
    ```json
    {
      "type": "call_result",
      "client_req_id": 102,
      "status": "ok",             // "ok"|"no_handler"|"unreadable"|"bad_params"|"busy"|"rejected"|"expired"|"failed"|"uplink_disabled"|"timeout_uncertain"
      "codec": "minipack",
      "payload": "<bin>",
      "error": null,
      "rtt_ms": 780.2
    }
    ```
11. **`press_key_result`**:
    ```json
    {
      "type": "press_key_result",
      "client_req_id": 103,
      "status": "ok",             // "ok"|"bad_params"|"busy"|"rejected"|"expired"|"uplink_disabled"|"failed"
      "error": null,
      "rtt_ms": 36.4
    }
    ```
12. **`manifest`**:
    ```json
    { "type": "manifest", "epoch_id": 3, "manifest_ver": 2, "apps": [ ... ] }
    ```
12. **`status`**:
    ```json
    {
      "type": "status",
      "lock_state": "locked",     // "idle"|"paused"|"searching"|"locked"|"error"
      "uplink_mode": "readonly",  // "readonly"|"interactive"
      "foreground_ok": true,
      "fps": 59.8,
      "crc_pass_rate": 0.9995,
      "kbps": 12.4,
      "frames_dropped": 0,
      "connected_clients": 2,
      "active_lanes": [ ... ],
      "last_error": null,
      "metrics": {
        "capture_backend": "windows-wgc-d3d11-gpu-roi",
        "capture_us_avg": 620, "capture_us_p95": 950, "decode_us_avg": 110,
        "fast_hz": 58.2, "fast_kbps": 3.1, "data_blocks_per_sec": 18.0, "data_kbps": 9.3, "aux_roi_hz": 0.0,
        "pipeline_delay_ms_avg": 0.85, "pipeline_delay_ms_p95": 1.35,
        "state_interval_ms_avg": 16.8, "state_interval_ms_p95": 19.2,
        "uplink_inject_ms_avg": 78.4, "rpc_rtt_ms_last": 142.0, "rpc_rtt_ms_avg": 156.2, "rpc_rtt_ms_p95": 210.5,
        "blocks_accepted": 412, "blocks_duplicated": 1200, "blocks_lost_est": 0,
        "reassembly_in_flight": 0, "reassembly_corrupt": 0, "reassembly_expired": 0,
        "addon_queue_packets": 0, "addon_queue_bytes": 0, "addon_dropped_packets": 0, "addon_data_tier": "M",
        "uplink_queue_depth": 0, "pending_rpc_count": 0, "sack_retransmits": 0, "ipc_evicted_clients": 0,
        "glyph_available": true, "glyph_rev": 13, "glyph_modules": 2, "glyph_cache_hit_rate": 0.985,
        "congestion": "none", "congestion_reasons": []
      }
    }
    ```

---

## 3. Backpressure & Fault Isolation Rules

1. **Per-client isolation**: Each connected client runs its own writer task. A stalled client MUST NEVER block the capture/decode thread or delay frames to healthy clients.
2. **State Conflation**: Each client maintains a single-slot watch buffer for `state_frame`. When a new `state_frame` arrives before the previous one is written to that client's TCP socket, the old `state_frame` is overwritten in place.
3. **Bounded Ordered Queue**: `event`, `stream`, `call_*`, `query_result`, `manifest`, and `status` go into a bounded FIFO channel (default capacity `1024`). If full on a stalled client, `wb-ipc` logs a warning, increments `dropped_clients`, and closes ONLY that stalled client's socket.
4. **Client Reconnection (SDK)**: On socket EOF or error, the SDK re-reads `daemon.json` with exponential backoff (`0.2s → 0.5s → 1s → 2s` cap), re-authenticates with `hello`, and automatically re-sends its `subscribe` filter.
