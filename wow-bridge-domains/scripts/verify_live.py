"""Verify the domains daemon and monitor live Core, Combat, World and Inventory state.

Usage:
    # 1. ReadOnly live monitor (no foreground/uplink needed):
    python scripts/verify_live.py

    # 2. Also run Interactive read-only Query checks (apps.list, catalog, bags, equipment):
    python scripts/verify_live.py --interactive

    # 3. Verify SDK and daemon error mapping:
    python scripts/verify_live.py --test-errors

    # 4. Verify one process warms the inventory cache for another process:
    python scripts/verify_live.py --shared-cache --duration 0
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
from pathlib import Path

# Allow running directly from repo root without editable install
_ROOT = Path(__file__).resolve().parents[1]
for _p in (_ROOT / "sdk" / "python" / "src", _ROOT.parent / "wow-bridge" / "sdk" / "python" / "src"):
    if _p.exists() and str(_p) not in sys.path:
        sys.path.insert(0, str(_p))

from wow_domains import (
    CapabilityNotActiveError,
    CombatDomain,
    DomainCallError,
    DomainNotLoadedError,
    InventoryDomain,
    NamespaceNotSubscribedError,
    WorldDomain,
    WowDomainsClient,
    interactive_session,
)


def _fmt_cast(combat: CombatDomain) -> str:
    try:
        c = combat.casting.state
    except (DomainNotLoadedError, CapabilityNotActiveError) as e:
        return f"[inactive: {type(e).__name__}]"
    if c is None:
        return "waiting..."
    if c.is_busy:
        kind = "EMPOWER" if c.empowered else ("CHANNEL" if c.channeling else "CAST")
        return f"{kind} {c.spell_name} (id={c.spell_id}, {c.duration_ms}ms)"
    t = f" | target={c.target_spell_name}" if c.target_is_casting else ""
    return f"idle{t}"


def _fmt_vitals(combat: CombatDomain) -> str:
    try:
        v = combat.vitals.state
    except (DomainNotLoadedError, CapabilityNotActiveError) as e:
        return f"[inactive: {type(e).__name__}]"
    if not v.available:
        return f"glyph=unavailable (combat={v.combat})"
    p = v.player
    pct = f"{p.hp_pct:.1f}%" if p.hp_pct is not None else "?"
    t_str = ""
    if v.target is not None:
        t_str = f" | target_hp={v.target.hp}/{v.target.hp_max}"
    return f"hp={p.hp}/{p.hp_max} ({pct}) pw={p.power}/{p.power_max} complete={v.complete}{t_str}"


def _fmt_auras(combat: CombatDomain) -> str:
    try:
        a = combat.auras.state
    except (DomainNotLoadedError, CapabilityNotActiveError) as e:
        return f"[inactive: {type(e).__name__}]"
    pb = a.player_buffs
    if not pb.available:
        return "glyph=unavailable"
    names = [f"{e.name}({e.remaining_text or '-'})" for e in pb.entries[:5]]
    return f"pb={len(pb.entries)}(complete={pb.complete}) [{', '.join(names)}]"


def _fmt_cooldowns(combat: CombatDomain) -> str:
    try:
        cd = combat.cooldowns.state
    except (DomainNotLoadedError, CapabilityNotActiveError) as e:
        return f"[inactive: {type(e).__name__}]"
    if not cd.available:
        return "glyph=unavailable"
    gcd_s = cd.gcd_remaining_text or "-"
    spells = [f"{e.name or e.tag}({e.remaining_text or '?'})" for e in cd.spells]
    return f"gcd={gcd_s} cooling={len(cd.spells)}(complete={cd.complete}) [{', '.join(spells)}]"


def _fmt_world(world: WorldDomain) -> str:
    parts = []
    try:
        z = world.zone.state
        parts.append(f"{z.zone}#{z.map_id}({z.instance_type})" if z else "zone=waiting")
    except (DomainNotLoadedError, CapabilityNotActiveError):
        parts.append("zone=inactive")
    try:
        n = world.nav.state
        if n:
            xy = f"({n.pos_x:.2f},{n.pos_y:.2f})" if n.pos_x is not None and n.pos_y is not None else "(?,?)"
            parts.append(f"pos={xy} spd={n.speed:.1f} moving={n.moving} mount={n.mounted}")
        else:
            parts.append("nav=waiting")
    except (DomainNotLoadedError, CapabilityNotActiveError):
        parts.append("nav=inactive")
    return " | ".join(parts)


def _fmt_inventory(inv: InventoryDomain) -> str:
    try:
        s = inv.summary.state
    except (DomainNotLoadedError, CapabilityNotActiveError) as e:
        return f"[inactive: {type(e).__name__}]"
    if s is None:
        return "waiting..."
    return f"gold={s.gold:.2f}g free={s.free_slots}/{s.total_slots} reagent={s.reagent_free}/{s.reagent_total} bank={s.bank_open}"


def run_error_check_demo(discovery: Path | None) -> None:
    with WowDomainsClient(client_name="wd-err-check", domains=["core"], discovery_path=discovery) as client:
        try:
            CombatDomain(client)
        except NamespaceNotSubscribedError:
            print("[PASS] NamespaceNotSubscribedError")
        else:
            raise RuntimeError("Expected NamespaceNotSubscribedError for an unsubscribed domain")

        try:
            client.get("core", "registry", "wp3.verifier.cache_miss", cache_policy="cache_only", require_active=False)
        except DomainCallError as exc:
            if exc.error_code != "CACHE_MISS":
                raise
            print("[PASS] CACHE_MISS maps to DomainCallError")
        else:
            raise RuntimeError("Expected CACHE_MISS for a cache-only verification request")


def read_cached_bags(discovery: Path | None) -> None:
    with WowDomainsClient(client_name="wd-cache-reader", domains=["inventory"], discovery_path=discovery) as client:
        result = client.get("inventory", "items", "bags.snapshot", cache_policy="cache_only", timeout=3.0)
        print(json.dumps({"from_cache": result.from_cache, "age_ms": result.age_ms,
                          "rtt_ms": result.rtt_ms, "data": result.data}))


def verify_shared_cache(client: WowDomainsClient, discovery: Path | None) -> None:
    warmed = client.get("inventory", "items", "bags.snapshot", cache_policy="refresh",
                        auto_interactive=True, timeout=3.0)
    command = [sys.executable, str(Path(__file__).resolve()), "--cache-reader"]
    if discovery is not None:
        command.extend(["--discovery", str(discovery)])
    child = subprocess.run(command, capture_output=True, text=True, timeout=15)
    if child.returncode:
        raise RuntimeError(f"Cache reader exited with status {child.returncode}\n{child.stderr}")
    cached = json.loads(child.stdout)
    if warmed.from_cache or not cached["from_cache"] or cached["data"] != warmed.data:
        raise RuntimeError("The second process did not read the inventory snapshot warmed by the first process")
    print(f"[PASS] Shared inventory cache hit from another process, age={cached['age_ms']}ms, "
          f"daemon RTT={cached['rtt_ms']:.1f}ms")


def verify_dual_layer(client: WowDomainsClient) -> None:
    client_id = client.session("register", role="script")["client_id"]
    rtt_ms = client.bridge.ping()
    status = client.bridge.status()
    external_clients = client.info()["external_clients"]
    if not any(entry["client_id"] == client_id for entry in external_clients):
        raise RuntimeError("Domain session was absent from the daemon's connected client list")
    print(f"[PASS] Layer 1 ping={rtt_ms:.1f}ms, status={status.lock_state}, domain client_id={client_id}")


def main() -> None:
    parser = argparse.ArgumentParser(description="Live verification for wow-domains-daemon")
    parser.add_argument("--discovery", type=Path, help="Use an explicit daemon discovery JSON file")
    parser.add_argument("--interactive", action="store_true", help="Also run Interactive read-only Query tests")
    parser.add_argument("--test-errors", action="store_true", help="Verify SDK dependency and cache errors")
    parser.add_argument("--shared-cache", action="store_true", help="Verify bags.snapshot cache across two processes")
    parser.add_argument("--cache-reader", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--duration", type=float, default=30.0, help="Monitor duration in seconds (default 30)")
    args = parser.parse_args()

    if args.cache_reader:
        read_cached_bags(args.discovery)
        return
    if args.test_errors:
        run_error_check_demo(args.discovery)
        return

    domains = ["core", "combat", "world", "inventory"]
    print(f"Connecting to wow-domains-daemon with domains={domains} ...")

    with WowDomainsClient(client_name="wd-live-verify", domains=domains, discovery_path=args.discovery) as client:
        core, combat, world, inv = client.core, client.combat, client.world, client.inventory
        verify_dual_layer(client)
        if args.shared_cache:
            verify_shared_cache(client, args.discovery)
        if args.duration <= 0 and not args.interactive:
            return

        # Optical capture can publish the hub after the IPC subscription is ready.
        deadline = time.monotonic() + 3.0
        while time.monotonic() < deadline:
            h = core.registry.hub
            if h is not None and len(h.loaded_domains) > 0:
                break
            time.sleep(0.1)

        hub = core.registry.hub
        if hub is None:
            print("[WARN] No domain.core hub received yet. Check WoW is running and WowDomains_Core is enabled.")
        else:
            print(f"[OK] Connected to {hub.character}-{hub.realm}")
            print(f"     Loaded domains : {list(hub.loaded_domains)}")
            print(f"     Active caps    : {list(hub.active_caps)}")
            print(f"     Open UI panels : {hub.ui}")

        # Hook cast & loot events if active
        try:
            combat.casting.on_cast(lambda ev: print(f"  [EVENT cast] {ev.unit} {ev.kind} {ev.spell_name}({ev.spell_id})"))
        except (DomainNotLoadedError, CapabilityNotActiveError):
            pass
        try:
            inv.loot.on_item(lambda ev: print(f"  [EVENT loot.item] item_id={ev.item_id} x{ev.count}"))
            inv.loot.on_money(lambda ev: print(f"  [EVENT loot.money] +{ev.copper}c"))
        except (DomainNotLoadedError, CapabilityNotActiveError):
            pass

        if args.interactive:
            print("\n=== Running Interactive Read-Only Queries (WoW must be foreground) ===")
            with interactive_session(client):
                cat = core.registry.catalog()
                print(f"[Query domains.catalog] {len(cat)} domains:")
                for d in cat:
                    caps = [f"{c.name}{'(ON)' if c.active else ''}" for c in d.capabilities]
                    print(f"  - {d.namespace} ({d.addon_name}): {', '.join(caps)}")

                apps = core.registry.list_apps()
                print(f"[Query apps.list] {len(apps)} apps: {[(a.id, a.state) for a in apps]}")

                try:
                    bags = inv.items.bags_snapshot()
                    eq = inv.items.equipment_snapshot()
                    print(f"[Query inventory.items] bags={len(bags)} occupied slots, avg_ilvl={eq.avg_ilvl}")
                except (DomainNotLoadedError, CapabilityNotActiveError) as e:
                    print(f"[SKIP inventory.items query] {e}")

        print(f"\n=== Live ReadOnly Monitor ({args.duration:.0f}s, Ctrl+C to stop) ===")
        print("Tip: In WoW run `/wd cap on combat.casting`, `/wd cap on combat.vitals`, `/wd cap on world.nav`, etc.\n")
        t_end = time.monotonic() + args.duration
        try:
            while time.monotonic() < t_end:
                hub = core.registry.hub
                caps = list(hub.active_caps) if hub else []
                print(f"[hub caps={len(caps)}] {caps}")
                print(f"  world     : {_fmt_world(world)}")
                print(f"  casting   : {_fmt_cast(combat)}")
                print(f"  vitals    : {_fmt_vitals(combat)}")
                print(f"  auras     : {_fmt_auras(combat)}")
                print(f"  cooldowns : {_fmt_cooldowns(combat)}")
                print(f"  inventory : {_fmt_inventory(inv)}")
                print("-" * 72)
                time.sleep(1.0)
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()
