# WowBridge Multi-Plugin Concurrent Transport & Scheduling Design

> **Status**: Active Specification (`v0.2`)  
> **Scope**: `addon/WowBridge/{Core.lua, Queue.lua, Renderer.lua}` (Zero wire-protocol breaking changes; 100% compatible with existing Rust `wb-proto` / `wb-daemon` & Python SDK).

---

## 1. Design Goals & Core Principles

When multiple WoW addons (e.g., `wow.kit`, `wow.ah`, `wow.bag`, `demo`) share the single `WowBridge` optical bus, the transport layer MUST satisfy five invariants:

1. **Single Unified Optical Surface (Global Aggregation, Not Per-Plugin Boxes)**  
   All active plugins share one `FAST` rectangle and one `DATA` rectangle right beside the permanent `80×16 px` Control Beacon. Payloads are multiplexed into shared frames and demultiplexed by `(ns_id, slot_id / topic_id, corr_id)` on the Rust Daemon side.
2. **Registration-Driven Static Allocation (Zero Runtime Resizing / Zero Idle Blinking)**  
   Optical lane dimensions are computed **only** on startup, plugin registration (`WowBridge.App`), plugin unregistration (`app:Unregister()`), or explicit user override (`/wb9 profile`). Runtime queue bursts never resize or flash the on-screen blocks.
3. **Additive Bandwidth Budgeting**  
   Each plugin declares its own static `DATA` byte budget (`dataBytes` or preset `dataTier`) and optional `FAST` byte budget (`fastBytes`). The base sums all active plugins' budgets into a single right-sized rectangle.
4. **Zero Head-of-Line Blocking Across Plugins (Strict Priority + Per-Plugin DRR)**  
   A heavy plugin dumping hundreds of bulk chunks cannot starve a lightweight plugin's concurrent traffic — even within the **same** priority level — while still utilizing 100% of idle capacity when other plugins are quiet (work-conserving).
5. **Shrink-Safe Chunking & Failure Isolation**  
   - Any plugin calling `app:Unregister()` shrinks the shared `DATA` panel safely without stranding already-queued chunks of remaining plugins.
   - A runaway plugin that overflows its queue only evicts/drops its own packets, never another plugin's packets.

---

## 2. End-to-End Architecture

```mermaid
flowchart LR
    subgraph Addons["Registered WoW Addons"]
        A["Plugin A (wow.ah)<br/>dataBytes=560, fastBytes=64"]
        B["Plugin B (wow.kit)<br/>dataBytes=280, fastBytes=128"]
    end

    subgraph Base["WowBridge Core (Registration-Driven Static Allocator)"]
        Alloc["Additive Budget Aggregator<br/>FAST = 192B | DATA = 840B"]
        Slice["Per-App Divisible MTU Slicer<br/>LZ-WB -> maxChunk(B_i, C_total)"]
        Q["Priority + Per-nsId DRR Queue<br/>CRITICAL > HIGH > NORMAL > LOW<br/>Quota isolated per nsId"]
        Rend["Single Shared Optical Surface<br/>Control Beacon + FAST + DATA"]
    end

    subgraph Rust["Rust Daemon (wb-daemon)"]
        Dec["OpticalEngine + DataReassembler<br/>Keyed by (kind, ns_id, topic_id, corr_id)"]
        Hub["IpcHub -> Per-Namespace Clients"]
    end

    A --> Alloc
    B --> Alloc
    A --> Slice
    B --> Slice
    Slice --> Q
    Alloc --> Rend
    Q --> Rend
    Rend -->|1 unified DATA frame| Dec
    Dec --> Hub
```

---

## 3. Registration & Lifecycle Contract

### 3.1 App Registration (`WowBridge.App(ns, opts)`)

```lua
local app = WowBridge.App("wow.ah", {
    version = 1,          -- optional manifest version (default 1)
    id = nil,             -- optional explicit nsId (auto-assigned if omitted)
    dataBytes = 560,      -- optional explicit per-block DATA byte budget
    dataTier = "L",       -- optional preset shorthand: "none"|"S"|"M"|"L"|"XL"|"TURBO"
    fastBytes = 64,       -- optional FAST lane byte budget hint (default 0)
    maxQueuePackets = 1024, -- optional per-namespace queue cap (default 1024)
})
```

#### Preset Tier → Byte Budget Mapping

| Preset (`dataTier`) | Equivalent `dataBytes` | Standalone Grid (4px cells) | Pixel Size | Hold Interval |
|---|---:|---|---:|---:|
| `"none"` / `"off"` | `0 B` | Hidden (`OFF`) | `0×0 px` | — |
| `"S"` | `131 B` | `32×6` (4-level) | `128×24 px` | `85 ms` |
| `"M"` *(default)* | `287 B` | `40×10` (4-level) | `160×40 px` | `65 ms` |
| `"L"` | `563 B` | `48×16` (4-level) | `192×64 px` | `50 ms` |
| `"XL"` | `947 B` | `64×20` (4-level) | `256×80 px` | `50 ms` |
| `"TURBO"` | `986 B` | `56×16` (8-level + `localCal8`) | `224×64 px` | `50 ms` |

- If neither `dataBytes` nor `dataTier` is supplied, the app defaults to `M` (`287 B`).
- If `dataBytes` is explicitly supplied, it takes precedence over `dataTier` (except `dataTier = "TURBO"`, which enables 8-level modulation).
- Calling `WowBridge.App(ns, newOpts)` on an already-registered namespace updates its budget/quota and triggers a single `recomputeLayout()`.

### 3.2 App Unregistration (`app:Unregister()` / `WowBridge.Unregister(ns)`)

When a plugin stops or disables itself:
1. Removes the app from `appsByNs` and `appsById`.
2. Removes all `fastSlots` owned by `nsId` and resets `lastFastPayload`.
3. Calls `Queue:PurgeNamespace(nsId)` to immediately discard any unsent packets owned by the stopped plugin and free its quota/active slots.
4. Increments `manifestVer`, sets `manifestDirty = true`, and runs `recomputeLayout()`.
5. Remaining apps continue uninterrupted on the newly shrunk unified `DATA` panel; if zero apps remain, both `FAST` and `DATA` hide (`0×0 px`).

---

## 4. Additive Unified Panel Sizing

### 4.1 FAST Lane (Lane 0)

$$\text{neededFastBytes} = \max\!\left(48,\; \sum_{i \in \text{Apps}} \text{fastBytes}_i,\; \#\text{lastFastPayload} + 16\right)$$

Allocated as a single 4-level grid directly below the Control Beacon; hidden when `#fastSlots == 0`.

### 4.2 DATA Lane (Lane 1)

$$\text{totalDataBytes} = \sum_{i \in \text{Apps}} B_i$$

- If $\text{totalDataBytes} = 0$ (or `profile == "off"`): `DATA` lane is `OFF`.
- If user set a manual override (`/wb9 profile S|M|L|XL|TURBO`): use that exact preset.
- Otherwise (`profile == "auto"`, i.e. registration-summed static mode):
  - Clamp `targetBytes = min(totalDataBytes, MAX_SUM_DATA_BYTES)` where `MAX_SUM_DATA_BYTES = 1440 B` (capped at `64×30` 4-level = `256×120 px` so the panel never overwhelms the viewport).
  - If `targetBytes <= 131` → canonical `S` (`32×6`, `131 B`).
  - If `targetBytes <= 287` → canonical `M` (`40×10`, `287 B`).
  - If `targetBytes > 287` → synthesize the smallest clean grid `(cols, rows)` (`cols ∈ {48, 56, 64}`, `rows` minimal) such that `Protocol.MaxDataBlockBytes(cols, rows, levels, localCal8) >= targetBytes`.
  - If any registered app explicitly requested `dataTier = "TURBO"`, synthesize using 8-level + `localCal8` modulation.

### 4.3 Hold-Protected Atomic Reconfiguration

To guarantee **100% CRC pass rate** during any layout change (registration, unregistration, or `/wb9 profile`):
- `ConfigureDataLane(newSpec)` is **never** called mid-hold (`elapsedDataHold < holdSec`).
- `ConfigureDataLane(newSpec)` and `RenderDataLaneBytes(dataRaw)` always execute **atomically in the same render frame** before `renderControlBeacon(true)` — an unpainted all-black `DATA` frame is never exposed.
- If `FAST` or `AUX_ROI` increments `layoutGen` mid-hold, the currently held `DATA` block is re-encoded with the same `pktBlockSeq` and the new `layoutGen`.
- On idle (empty queue), `DATA` stays motionless showing its last valid block (typically the latest `Manifest`), with zero periodic blinking or background heartbeat spam.

---

## 5. Divisible MTU Chunk Sizing Formula

Every outgoing `DATA` message follows: **LZ-WB whole-message compression (when raw ≥ 512 B) → Per-App MTU chunking → tail CRC32 → Priority/DRR enqueue**.

Let:
- $C_{\text{total}} = \text{MaxDataBlockBytes}(\text{allocatedDataSpec})$: current unified `DATA` block capacity.
- $B_i$: sender app's declared `dataBytes` (for system `nsId = 0` messages such as `CTRL_MANIFEST`, use $B_0 = \min(C_{\text{total}}, \min_{j:\, B_j > 0} B_j)$ so system messages always fit even after shrinkage).
- $H = \text{PKT\_HEADER\_SIZE} + 4 = 16\text{ B}$ (`12 B` packet header + `4 B`整包 `msg_crc32` on last chunk).
- $M_{\text{target}} = 300\text{ B}$: target maximum wire size per chunk.

Then:

$$C_{\text{eff}} = \min(B_i,\; C_{\text{total}})$$
$$k = \max\!\left(1,\; \left\lceil \frac{C_{\text{eff}}}{M_{\text{target}}} \right\rceil\right)$$
$$\text{maxChunkPayload}_i = \max\!\left(32,\; \left\lfloor \frac{C_{\text{eff}}}{k} \right\rfloor - H\right)$$

### Worked Examples

| Scenario | $C_{\text{total}}$ | $B_i$ | $k$ | Wire Chunk | Payload (`maxChunk`) | Packing Behavior |
|---|---:|---:|---:|---:|---:|---|
| Small event (`60 B`) | any | any | — | `72 B` | `60 B` | Single chunk, never padded |
| Solo `demo` (`M`) | `287 B` | `287 B` | `1` | `287 B` | `271 B` | 1 chunk fills 100% of `M` |
| `A(560B) + B(280B)` | `840 B` | A: `560 B`<br/>B: `280 B` | A: `2`<br/>B: `1` | A: `280 B`<br/>B: `280 B` | A: `264 B`<br/>B: `264 B` | Solo A: `3×280 = 840 B` (100%)<br/>A+B: `2×280 + 1×280 = 840 B` (exact 2:1)<br/>After `A:Unregister()`: B (`280 B`) fits `280 B` panel! |
| Solo `wow.ah` (`XL`) | `947 B` | `947 B` | `4` | `236 B` | `220 B` | `4×236 = 944 B / 947 B` (99.7%) |

---

## 6. Strict Priority + Per-Namespace DRR Scheduler

### 6.1 Queue Data Structure (`Queue.lua`)

```
Queue
├── prio = 0 (CRITICAL: small RPC responses, errors, pending-click)
│     ├── activeOrder: [nsId_a, nsId_b, ...]
│     └── subqueues[nsId]: FIFO ring + deficit counter
├── prio = 1 (HIGH: real-time Events, Manifest, large-response chunk 0, SACK)
├── prio = 2 (NORMAL: Streams, CallStreamChunks, large-response chunks 1..N-1)
└── prio = 3 (LOW: background bulk traffic)
```

### 6.2 Scheduling Algorithm (`Queue:PackBlock(maxBytes)`)

1. **Strict Priority Preemption**: Iterate `prio = 0 → 3`. Higher-priority packets always claim frame capacity first. Any remaining bytes in the frame fall through to lower priorities so frames stay full.
2. **Per-Namespace Weighted DRR Inside Each Priority**:
   - Each namespace's quantum equals its declared `dataBytes` (`quantum(nsId) = clamp(weight[nsId], 64, 1440)`, default `294`).
   - Rotate `nsId` from the head of `activeOrder`:
     - Inspect head packet size `sz = #head.encoded`.
     - If `used + sz > maxBytes`: this namespace cannot fit in the remaining frame space; leave `deficit` untouched and mark skipped.
     - Otherwise grant `sq.deficit += quantum(nsId)` and emit packets while `sq.count > 0` and `sz <= sq.deficit` and `used + sz <= maxBytes`.
     - **New-Flow / Sparse-Flow Boost (FQ-CoDel style)**: When an idle namespace transitions from `0 → 1` queued packets in a priority level, it joins the **front** of `activeOrder` so newly arriving interactive plugins get zero-frame latency ahead of long-backlogged bulk streams, then rotates to the tail for steady-state weighted DRR.
   - **Work-Conserving + Anti-Hoarding Guard**:
       - If the loop exits because the **frame** ran out of space (`used + sz > maxBytes`) after emitting `sent >= 1` packets in this visit, reset `sq.deficit = 0` so a solo flow doing an extra bonus pass cannot carry surplus credit into the next frame when another flow wakes up.
       - If `sent == 0` (head packet larger than 1 quantum, e.g. `quantum = 140` vs `sz = 200`), keep accumulated `sq.deficit` intact so the flow guarantees progress on the next pass (zero starvation).
     - If `sq.count == 0`, reset `sq.deficit = 0` and remove `nsId` from `activeOrder`; otherwise append `nsId` to the tail of `activeOrder`.
   - Stop scanning `prio` when `activeOrder` is empty or every active namespace in `prio` cannot fit in `maxBytes - used`.

### 6.3 Complexity & Frame Budget

- All queue operations (`Push`, `Pop`, `DRR step`, `PurgeNamespace`) are $O(1)$ amortized per packet (Lua integer-indexed ring buffers, zero `table.remove` shifts on hot paths).
- Packing a `954 B` block touches at most ~4–10 packets (< 0.05 ms in WoW Lua).

---

## 7. Per-Namespace Quota & Fault Isolation

- Each namespace has an independent packet cap `nsLimits[nsId]` (default `1024`, configurable via `opts.maxQueuePackets`).
- Global safety ceiling remains `maxPackets = 8192`.
- **Eviction Policy on `Queue:Push(prio, item)`**:
  1. If `nsCounts[nsId] >= nsLimits[nsId]`:
     - Evict oldest packet from **`nsId`'s own** `LOW (3)` subqueue; if empty and `prio < 2`, evict from **`nsId`'s own** `NORMAL (2)` subqueue.
     - If still full, drop the incoming packet and increment `nsDropped[nsId]` and `droppedPackets`.
     - **Other namespaces are never touched.**
  2. If global `totalPackets >= maxPackets`:
     - Evict from the namespace holding the **largest** packet count in `LOW (3)` (or `NORMAL (2)` if `prio < 2`), penalizing only the heaviest offender.

---

## 8. Rust / Python Compatibility Verification

- **Wire Protocol**: `ControlBeacon`, `FastFrame`, `DataFrame`, and `WirePacket` binary layouts are **unchanged**.
- **Rust `DataReassembler`** (`wb-proto/src/reassembly.rs`): Already keys in-flight multi-chunk reassembly by `MsgKey { kind, ns_id, topic_id, corr_id }`, so interleaved chunks from multiple plugins inside a single `DataFrame` reassemble concurrently out of the box.
- **Daemon Telemetry**: `CTRL_HEARTBEAT` continues to report `data_tier` (e.g. `"M"` or `"SUM(846B)"`), `queue_packets`, `queue_bytes`, and `dropped_packets` to `wow-bridge stats`.
