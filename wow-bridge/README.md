# wow-bridge

Universal, **business-agnostic** **World of Warcraft Addon ↔ Rust Daemon ↔ Python SDK** bidirectional optical bus & Secret-Text Glyph Canvas.

> **Design Principle**: `wow-bridge` is a pure transport & UI-rendering foundation with **zero** WoW game semantics (no `hp`, `buff`, `debuff`, `cooldown`, or `GameState` concepts). All game-domain logic lives strictly in independent upper-layer addons and Python consumers. Single WoW client instance per host.

## Architecture

| Layer | Path | Responsibility |
|---|---|---|
| **WoW Core Addon** | `addon/WowBridge/` | Single on-screen optical bus (`ControlBeacon` 80×16 px + registration-driven static `FAST` & `DATA` lanes + DRR multi-plugin scheduler + `GlyphPanel` `WkGlyph.ttf` `AUX_ROI` surface + `/wb9` uplink router). |
| **Rust Daemon (8 crates)** | `daemon/` | `wb-types`, `wb-proto` (CRC / MiniPack / LZ-WB / optical color calibration & reassembly), `wb-glyph` (`[20,13]` 2 MiB LUT + FNV-1a dirty-rect cache), `wb-capture` (Windows WGC/D3D11 and macOS ScreenCaptureKit background window capture), `wb-input` (`CHAT_OPEN` closed-loop Unicode/clipboard `/wb9` injection, safe physical `press_key` with allowlist & RAII release, RAII mouse guard, `F10` kill switch), `wb-ipc` (`127.0.0.1` MessagePack hub + 128-bit token), `wb-tray`, `wb-daemon`. |
| **Python SDK & CLI** | `sdk/python/` | Sync (`WowBridgeClient`) & Async (`AsyncWowBridgeClient`) clients, O(1) State/Glyph mirrors, `press_key()`, callbacks/iterators, and `wow-bridge` CLI (`status`, `stats`, `glyph`, `watch`, `query`, `call`, `key`, `control`). |
| **Reference Demo Addon** | `examples/WowBridgeDemo/` | Minimal sample addon exercising all 4 optical primitives, multi-plugin DRR concurrency, two-stage hardware click, and `rows`/`aura` Glyph Canvas modules. |

### Key Capabilities

1. **Color-Block Optical Bus (`FAST`, `DATA`, `/wb9` Uplink)**:
   - **Registration-Driven Static Allocation**: Active addons declare static `fastBytes` and `dataBytes`/`dataTier` budgets; `WowBridge` sums them into one unified `FAST` rectangle and one unified `DATA` rectangle with zero runtime resizing/blinking and zero lane overlap.
   - **4 Primitives**: `State` (~10ms `FAST` dirty-checked slots), `Event` (persistent `u16` seq + exact `lost`), `Stream` (`ordered` / `latest` + 4-level priority + per-namespace weighted DRR), and `Call` (`query` / `call` / `call_stream` + two-stage hardware click).
   - **Opt-In SACK (Default OFF)**: Multi-chunk SACK (`/wb9 r`) and `Query` retries default to `0` / `False` to keep the intrusive `/wb9` uplink silent unless explicitly enabled per request.
2. **Universal Secret-Text Glyph Canvas (`AUX_ROI` + `WkGlyph.ttf` → Rust `wb-glyph`)**:
   - Transports WoW 12.x Blizzard Secret Values (`UnitHealth`, `DurationTextBinding`, `AuraContainer`) as monochrome `4×5` FEC glyphs packed via registration-time 1:1 shelf packing.
   - Automatic DPI scaling (`MONOCHROME` + `size = 5 * m / r`), combat-deferred resize self-healing, zero-copy `AUX_ROI` decoding when no raw frame subscribers exist, and module-level `GlyphSnapshot`/`GlyphDelta` IPC sync.
3. **Safety First & Physical Game-Window Key Input (`press_key`)**:
   - Starts in `ReadOnly` mode by default; foreground window + optical beacon lock verification + `F10` hardware kill switch + strict `/wb9 ` command allowlist + RAII clipboard/mouse/key release.
   - Safe physical `press_key(key, modifiers, hold_ms, ttl_ms)` serialized on `UplinkWorker` with `/wb9` & clicks, guarded by `CHAT_OPEN == false` (`BUSY`), strict physical key/modifier allowlist (forbids `F10`, `Win`/`Meta`, `Alt+F4`/`Alt+Tab`/`Ctrl+Alt+Del`), bounded hold (`1..=500ms`), queue `ttl_ms` expiration (`EXPIRED`), and Windows Right-Ctrl/Right-Alt `EXTENDEDKEY` immunity to `LCtrl ↔ LAlt` remappers.

## Documentation

- [Developer Guide & Best Practices (开发者手册)](docs/DEVELOPER_GUIDE.md)
- [Optical, Link & Uplink Protocol Specification](docs/PROTOCOL.md)
- [Multi-Plugin Transport Scheduling & Static Allocation](docs/TRANSPORT_SCHEDULING.md)
- [Universal Secret-Text Glyph Canvas Specification](docs/GLYPH_CANVAS.md)
- [Local IPC Specification](docs/IPC_SPEC.md)
- [Standard Facts Layer (`std`) Design Draft](docs/STD_DESIGN.md)

## Quick Start (Windows)

```powershell
# 1. Build & verify all 8 Rust crates
cd daemon
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release -p wb-daemon --bin wow-bridge-daemon

# 2. Install WoW Core Addon (+ optional WowBridgeDemo)
cd ..
.\scripts\install_addon.ps1 -WowDir "E:\World of Warcraft\_forever_" -IncludeDemo

# 3. Launch Daemon (starts safely in ReadOnly mode with system tray)
.\daemon\target\release\wow-bridge-daemon.exe

# 4. Inspect live link health & Glyph Canvas via CLI
wow-bridge stats --watch
wow-bridge glyph --watch
```

## Focus WoW on incoming commands

Select **Focus WoW on Incoming Commands** in the Bridge tray menu to bring WoW
forward when an incoming command needs game input. Bridge waits for foreground
and optical lock before sending it. Switching apps during input aborts the command.
Passive capture, status subscriptions and transport retries do not request focus.
This setting starts off each time. Pass `--focus-on-command` to either daemon to
start with it enabled, including in headless mode. Uplink permissions still apply.

## macOS window capture

On macOS 14 and later, start the daemon normally with Screen Recording permission.
It tracks the WoW window by bundle ID and reads its optical data even when another
window covers it. A minimized game pauses capture until restored. The game's
background FPS setting limits the rate of new frames. Keyboard and mouse input
still require foreground WoW. Run `wow-bridge status` to check for
`macos-screencapturekit-window` and `locked`.

The same defaults apply to `wow-domains-daemon`. Use `--window-title` to select a
specific WoW window by title. Older macOS versions use display capture and need
the optical blocks to remain visible.

## Verification Suites

```powershell
# Cross-language Lua <-> Rust golden vectors, DRR concurrency & Glyph shelf packing
python tests\verify_lua_vs_rust.py

# Python Sync/Async SDK & CLI unit tests
pytest sdk\python\tests -v

# Synthetic Rust Daemon <-> Python SDK full-stack E2E (no WoW window required)
python tests\verify_daemon_python_e2e.py

# Live World of Warcraft 8-phase full verification (with WoW running & in foreground)
python tests\live_wow_test.py --test-uplink --test-click --duration 3.0
```
