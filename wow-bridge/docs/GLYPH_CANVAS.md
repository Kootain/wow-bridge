# WowBridge Universal Glyph Canvas (`wb-glyph` + `GlyphPanel`) Design

> **Status**: Active Specification (`v0.1`)  
> **Core Principle**: Pure **business-agnostic Secret-Text optical transport** riding on `AUX_ROI` (`Lane 2`). `wow-bridge` knows **zero** WoW game semantics (`hp`, `buff`, `debuff`, `cooldown`, `GameState` all live in upper-layer plugins/consumers).

---

## 1. Motivation & Separation of Concerns

In WoW 12.x (`_forever_` / Midnight), combat-sensitive values (unit health, aura names/stacks/durations, cooldown timers) are Blizzard **Secret Values** (`issecretvalue(v) == true`): Lua cannot inspect, concatenate, measure (`GetStringWidth()`), or binary-encode them into color blocks, and can only pass them unmodified into native UI widgets (`FontString:SetText`, `DurationTextBinding`, `AuraContainer`).

| Layer | Responsibility | Game Semantics? |
|---|---|---|
| **`wow-bridge` Base** (`GlyphPanel.lua` + Rust `wb-glyph` + IPC + Python SDK) | Universal Secret-Text optical codec, registration-time `1:1` shelf packing, `AUX_ROI` announcement, Rust `<0.3 ms` LUT decoding + per-box dirty-rect caching, and module-level `Snapshot`/`Delta` IPC sync. | **None (0%)** — sees only `mod_id` and `rows: Vec<Vec<Option<String>>>`. |
| **Upper-Layer Plugins / Consumers** (e.g., `wow-game-state`, `finsher`) | Decides which WoW APIs to bind into `GlyphModule`s and interprets `rows[i][0..N]` into domain objects (`GameState`). Adding/changing game APIs never touches `wow-bridge`. | **100%** |

---

## 2. Physical Encoding (`WkGlyph.ttf`)

- **Glyph Matrix**: `4 × 5 = 20 bits` monochrome pure-white on pure-black (`m ∈ {1, 2, 3}` physical pixels per dot cell).
- **FEC**: `[20, 13]` linear CRC code (`POLY = 0x53`, min Hamming distance 4 → **1-bit error correction + 2–3-bit error detection**), XOR'd with `MASK = 0b11101` so pure black (+1 noise pixel) never decodes as a character.
- **Charset**: 7,543 characters (`.notdef` at index 0 + printable ASCII + full GB2312 + common game punctuation), identical between `addon/WowBridge/Fonts/WkGlyph.ttf` and Rust `wb-glyph/src/wkglyph_charset.txt`.
- **WoW 12.x Font Rendering & Resize Self-Healing**:
  - Uses `"MONOCHROME"` flag, `SetShadowOffset(0, 0)`, left/top justification, `SetMaxLines(1)`, `+1px` right black backing margin, and `2px` inner `AUX_ROI` padding (`ROI_PAD_PX = 2`) so `+0.25px` anchor bias never clips row 0.
  - Runtime DPI calibration measures `h0` at `size = 5` (`r = h0 / 5`), solves `size = 5 * m / r` for `m ∈ {1, 2, 3}`, and applies WoW's `+1px` glyph advance rule (`adv = 4 * m + 1` when `per < 4 * m + 0.5`).
  - Automatically rebuilds on `DISPLAY_SIZE_CHANGED` / `UI_SCALE_CHANGED` (deferred until `PLAYER_REGEN_ENABLED` if in combat lockdown) plus a 5-second out-of-combat `CheckGeometry()` drift check.
- **Calibration Row (Row 0 of `AUX_ROI`)**:
  ```text
  WB<ver2><m><adv2><gap> 0123456789.:smhd
  ```
  Example: `WB011051 0123456789.:smhd` (`ver=01`, `m=1`, `adv=05`, `gapY=1` → `rowH = (5+1)*1 = 6 px`).
  Self-calibrates physical pixel scaling (`m=1..3`) and runtime font advance (`adv`) across DPI/window resizes.
- **Row Wire Format (Self-Describing, Backwards-Compatible)**:
  ```text
  |<modId>|<f0>§<f1>§...§
  ```
  - `|` (`0x7C`) delimits the module identifier prefix (decoded with exact CRC match, zero error-correction false positives).
  - `§` (`0xA7`) terminates every field (supports arbitrary column count `1..N`; empty field `""` has `§` adjacent `1..3 px` right of the prior `§`).
  - `1 px` inter-widget gap between chained `FontString`s prevents WoW `DurationTextBinding` off-by-1 width from clipping the trailing glyph.
  - Pure-black backing extends **only** behind rendered text; unused rows are `Hide()` (100% transparent, 0 GPU draw calls).

---

## 3. Registration-Time HTML-Flow Shelf Packing (`Target Ratio ≈ 1:1`)

Why static registration-time boxes instead of runtime cross-module reflow?
1. **WoW 12.x Engine Constraint**: `AuraContainer` row count and height are Secret, and frames anchored below an `AuraContainer` fail to render.
2. **Capture & Decode Performance**: Static `AUX_ROI` avoids runtime `layoutGen` churn and WGC staging reallocations, while giving Rust fixed `(x, y, w, h)` module bounding boxes for **pixel-hash dirty caching (0 ms skip for unchanged modules!)**.
3. **Zero Visual Clutter**: Inside each module box, active rows pack tightly from the top downward, while unused rows remain `Hide()` and fully transparent.

### 3.1 Lua Registration API

```lua
-- 1. General Lua-managed row module (KV pairs, cooldown timers, castbars, etc.)
local mod = app:GlyphModule("vitals", {
    fields  = { 4, 8 },   -- max chars per column
    maxRows = 4,          -- max rows
    kind    = "rows",     -- default "rows"
})
mod:SetRowCount(2)
mod:SetFieldText(1, 1, "hp")
local hpFs = mod:GetField(1, 2) -- bind to UnitHealth / DurationTextBinding directly!

-- 2. Native WoW 12.x AuraContainer module (multiple groups share ONE AuraContainer)
local auras = app:GlyphModule("player_auras", {
    kind   = "aura",
    unit   = "player",
    fields = { 10, 2, 5 }, -- { name, stacks, duration }
    groups = {
        { modId = "pb", filter = "HELPFUL", maxRows = 16 },
        { modId = "pd", filter = "HARMFUL", maxRows = 6 },
    },
})

-- Clean teardown (also automatically called on app:Unregister()):
mod:Unregister()
```

### 3.2 Shelf Packing Formula

Given registered modules $M_1, \dots, M_k$ with physical bounding boxes $(w_i, h_i)$ and configurable target aspect ratio $R$ (default `1.0`, configurable via `/wb9 glyph ratio <r>`):

$$S = \sum_{i=1}^{k} w_i \cdot h_i, \qquad W_{\text{target}} = \max\!\left(\max_i w_i,\; W_{\text{cal}},\; \left\lceil \sqrt{S \cdot R} \right\rceil\right)$$

1. Sort modules by `boxH` descending (tie-break by `key`) for compact shelves.
2. Place modules left-to-right starting at `(0, calH)`; when `cursorX + w_i > W_target`, wrap to a new shelf (`cursorX = 0`, `cursorY += shelfH + MODULE_GAP_Y`).
3. Anchor the unified canvas at `offsetX = 0, offsetY = max(beaconAndFastBottom, dataBottom) + 4` (guaranteed **0 pixel overlap** with `ControlBeacon`, `FAST`, and `DATA`).
4. Announce `(auxOffsetX, auxOffsetY, totalW, totalH)` via `WowBridge:SetAuxRoi(true, ...)` and emit static module box metadata in `CTRL_MANIFEST` (`glyph_boxes`).
5. When 0 glyph modules remain registered, call `WowBridge:SetAuxRoi(false)` (`0×0 px`).

---

## 4. Rust `wb-glyph` Decoding & Dirty-Rect Optimization

```mermaid
flowchart LR
    WGC["WGC GPU ROI Crop<br/>(AUX_ROI RGB)"] --> Cal["Locate / Verify Calibration Row<br/>WB&lt;ver&gt;&lt;m&gt;&lt;adv&gt;&lt;gap&gt; (~3us)"]
    Cal --> Mode{"Manifest<br/>glyph_boxes?"}
    Mode -->|Yes| BoxLoop["Per-Module Box Loop<br/>64-bit FNV-1a Pixel Hash"]
    BoxLoop -->|Hash Unchanged| Skip["0.00ms Cache Hit!"]
    BoxLoop -->|Hash Changed| DecodeBox["Scan Inked Rows -> 2MiB LUT<br/>Decode |modId|f0§f1§...§"]
    Mode -->|No fallback| FullScan["Full-ROI Row Scan<br/>(Self-Describing |modId|)"]
    DecodeBox --> Diff["Module-Level Diff vs prev_state"]
    FullScan --> Diff
    Skip --> Diff
    Diff -->|Unchanged| Zero["0 bytes IPC"]
    Diff -->|Changed| IPC["ServerMsg::GlyphDelta<br/>(Snapshot on connect)"]
```

### Three-State Integrity Semantics
- **Panel Unavailable (`available = false`)**: Calibration row unreadable or `AUX_ROI` absent/out-of-bounds.
- **Module Incomplete (`complete = false`)**: Any inked pure-B&W row inside the box failed to parse (cursor/tooltip occlusion), any decoded field is `None`, or decoded row count reached `max_rows` (possible truncation).
- **Module Complete (`complete = true`)**: All visible rows parsed cleanly below `max_rows` — absent entries are definitively absent.

---

## 5. IPC & Python SDK Contract

- **IPC Subscription**: `ClientMsg::Subscribe { include_glyph: bool }` (default `true`).
- **IPC Server Messages**:
  - `ServerMsg::GlyphSnapshot { rev, captured_at_ns, available, modules }` (sent on connect & recovery).
  - `ServerMsg::GlyphDelta { base_rev, rev, captured_at_ns, available, updated, removed }` (sent only when `available` or ≥1 module changes).
- **Python SDK (`WowBridgeClient` & `AsyncWowBridgeClient`)**:
  - O(1) local mirror: `client.glyph_available`, `client.glyph_module(mod_id)`, `client.glyph_modules()`.
  - Reactive subscriptions: `@client.on_glyph(mod_id=None)` / `async for upd in client.glyph_updates(mod_id=None)`.
