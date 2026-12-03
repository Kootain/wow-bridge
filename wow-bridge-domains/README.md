# wow-bridge-domains

World of Warcraft **Game Domain Layer (Layer 2)** built on top of [`wow-bridge`](../wow-bridge).

`wow-domains-daemon.exe` runs the optical bridge and the domain engine in one process. It decodes game state once, shares query results across clients, and arbitrates writes and Interactive leases. The Python SDK and the `wow-bridge` CLI use the same daemon. Existing WoW addons can stay installed when switching daemon binaries.

## Quick Start

1. Install the Layer 1 base addon (`WowBridge`) from `../wow-bridge/scripts/install_addon.ps1`.
2. Install the active `wow-bridge-domains` addon group into WoW:
   ```powershell
   .\scripts\install_addons.ps1 -Flavor _forever_
   ```
   Currently discoverable in WoW (5 addons):
   - `WowBridgeDomains_Core` (required)
   - `WowBridgeDomains_Combat` (`vitals`, `auras`, `casting`, `cooldowns`, `events`)
   - `WowBridgeDomains_World` (`zone`, `nav`)
   - `WowBridgeDomains_Inventory` (`summary`, `items`, `loot`, `actions`)
   - `WowBridgeDomains_Auction` (`read`, `trade`)
3. Install the Python SDK from both sibling repositories. Include the Overlay extra to run Domain Inspector.
   ```powershell
   python -m pip install -e ..\wow-bridge\sdk\python
   python -m pip install -e ".\sdk\python[overlay]"
   ```
4. Build the Windows daemon from the repository root with `wow-bridge` checked out alongside this repository.
   ```powershell
   cargo build --manifest-path .\daemon\Cargo.toml --release --bin wow-domains-daemon
   ```
5. Exit the old `wow-bridge-daemon.exe` before launching the new binary. Both daemons use `%LOCALAPPDATA%\wow-bridge\daemon.json` for discovery and the adjacent `daemon.lock` for single-instance locking.
   ```powershell
   .\daemon\target\release\wow-domains-daemon.exe
   ```
   Use `--no-tray` for a foreground console process. The daemon starts in ReadOnly by default.
6. In WoW, use `/wd` (or the AddOn Compartment button next to the minimap) to inspect loaded domains and start/stop registered apps without `/reload`.

## Python SDK and Domain Inspector

```python
from wow_domains import WowDomainsClient

with WowDomainsClient(client_name="my-app", domains=["core", "world"]) as dom:
    print(dom.core.registry.hub)
    print(dom.bridge.status().lock_state)
```

`WowDomainsClient` subscribes to decoded domain updates and keeps Layer 1 status and commands available through `dom.bridge`. Set `low_level=True` when you also need raw Layer 1 pushes. Existing facades such as `CombatDomain(bridge_client)` can attach to an Ext-capable `WowBridgeClient` connected to `wow-domains-daemon.exe`.

```powershell
python .\scripts\run_overlay.py --tab core
```

The Core tab shows connected clients, App bindings, subscribed domains, the global write lock, and Interactive lease counts. The Overlay initially subscribes only to domain updates and bridge status. Entering Auction enables the Layer 1 `book.depth` stream on that same connection. Large Auction query results and commodity quotes also use the existing Layer 1 `CallStream` API. Domain state and trade settlement continue to arrive on the domain channel.

## Live WoW verification

With the daemon running and the `_forever_` client open, use the existing Layer 1 CLI and run Domain Inspector alongside the live verifier.

```powershell
wow-bridge status --json
python .\scripts\run_overlay.py --tab core
python .\scripts\verify_live.py --duration 30
```

Run the Overlay and verifier in separate processes. Once the optical link is ready, status should show `lock_state="locked"`, `crc_pass_rate` of at least `0.99`, and `metrics.glyph_available=true`. The Overlay should show `wd-live-verify` while it is connected and remove it when the verifier exits.

For slow query and shared-cache checks, install the demo app with `-IncludeDemo`, start `demo.phase1` with `/wd start demo.phase1`, and keep WoW in the foreground. The cache check refreshes `bags.snapshot` in one process and checks that a second process reads the shared result from the daemon.

```powershell
python .\scripts\verify_live.py --interactive --shared-cache --duration 30
```

## Synthetic verification

Use a separate discovery path and a dynamic port to check IPC without WoW. Start the synthetic daemon in one terminal and run the verifier in another. Both terminals can compute the same temporary discovery path.

```powershell
$syntheticDiscovery = Join-Path $env:TEMP 'wow-domains-synthetic.json'
.\daemon\target\release\wow-domains-daemon.exe --no-tray --synthetic --port 0 --discovery-file $syntheticDiscovery
```

```powershell
$syntheticDiscovery = Join-Path $env:TEMP 'wow-domains-synthetic.json'
python .\scripts\verify_live.py --discovery $syntheticDiscovery --duration 0
python .\scripts\verify_live.py --discovery $syntheticDiscovery --test-errors
```

These commands exercise the single TCP connection and domain error mapping against the synthetic daemon. Backpacks, active game capabilities, and gameplay writes are checked in live WoW.

## Auction

Install with `-IncludeDemo` to activate `auction.read` through the default `demo.phase1` app. The standalone `demo.auction.read` and `demo.auction.trade` apps can also be started through `/wd`. The Python SDK exposes market snapshots, weighted watchlists, searches, owned auctions, bids, and trade receipts through `AuctionDomain`. The auction documentation describes the APIs and live verification steps. [Auction design](docs/AUCTION_DESIGN.md)

The demo app list shows each app's lifecycle. `auction.read` stays active while any running app depends on it. Both `demo.phase1` and `demo.auction.trade` can provide it while `demo.auction.read` is stopped.

Run `python .\scripts\run_overlay.py --tab auction` to test auction reads from the Overlay. With `demo.phase1` running in WoW, open the Auction House, select an operation, and enter its parameters. Commodity queries show the original result rows, including the seller and expiry details supplied by the game. Clear the details checkbox to view the price totals. If Windows leaves the Overlay in the foreground after submission, click the game window to resume the query.

For trade testing, run `/wd start demo.auction.trade` in WoW, open the Auction House, and select **交易** in the Overlay's Auction page. The form accepts prices in copper and uses the SDK to submit purchases, bids, posts, and cancellations. The result area shows the order ID and server settlement. The **查询与盯盘** tab keeps its own result, so you can verify an uncertain order without losing its receipt.

See [docs/DESIGN.md](docs/DESIGN.md) for the full architecture and per-capability specification, and [docs/MODULE_DEV_GUIDE.md](docs/MODULE_DEV_GUIDE.md) for the living module development guide & WoW 12.x pitfalls checklist (required reading before adding new domains/capabilities).
