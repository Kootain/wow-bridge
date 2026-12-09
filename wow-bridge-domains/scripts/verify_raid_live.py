"""ReadOnly live verification script for raid-assistant domain capabilities.

Verifies in real time (works in city, 5-man dungeon, or 10-man UBRS):
  1. `core.hub.character` (Forever full name `First Last`, e.g. `Kootain Sundowner`)
  2. `combat.log` (3-col `wow_ms`, braces health check, grey verb decoding, `?` gap resync)
  3. `combat.events` (`encounter`, `boss_alert`, `countdown`, `boss_engage`, all with `wow_ms`)
  4. `combat.boss` (`boss1..5` HP/Power/target/casting + independent buffs/debuffs AuraContainers)
  5. `social.group` (ReadOnly party/raid roster via State + 8s Stream keepalive + icons + ready check)

Usage:
    python scripts/verify_raid_live.py
    python scripts/verify_raid_live.py --interval 2.0 --verbose-log
"""

from __future__ import annotations

import argparse
import re
import sys
import time
from pathlib import Path

_ROOT = Path(__file__).resolve().parents[1]
for _p in (_ROOT / "sdk" / "python" / "src", _ROOT.parent / "wow-bridge" / "sdk" / "python" / "src"):
    if _p.exists() and str(_p) not in sys.path:
        sys.path.insert(0, str(_p))

from wow_domains import (
    CapabilityNotActiveError,
    DomainNotLoadedError,
    WowDomainsClient,
)

_BRACKET_RE = re.compile(r"\[([^\]]+)\]")


def _ts() -> str:
    return time.strftime("%H:%M:%S")


def _print_health_and_states(dom: WowDomainsClient) -> None:
    hub = dom.core.registry.hub
    if hub is None:
        print(f"[{_ts()}] Waiting for domain.core hub...")
        return

    zone_str = "inactive"
    try:
        z = dom.world.zone.state
        if z:
            zone_str = f"{z.zone}/{z.subzone} inst={z.instance_name or '-'}({z.instance_type}, diff={z.difficulty_id})"
    except (DomainNotLoadedError, CapabilityNotActiveError):
        pass

    print(f"\n[{_ts()}] === HUB: {hub.character} @ {hub.realm} | combat={hub.combat} | {zone_str} ===")
    print(f"  loaded_domains={list(hub.loaded_domains)} | active_caps={list(hub.active_caps)}")

    # 1. combat.log health
    try:
        ls = dom.combat.log.state
        braces_ok = ls.unit_braces and ls.spell_braces and ls.item_braces
        cfg_ok = ls.enabled and (not ls.timestamp) and (not ls.full_text) and braces_ok
        print(
            f"  [combat.log]   avail={ls.available} complete={ls.complete} filter={ls.filter_name!r} "
            f"events={ls.enabled_events_count} braces=({ls.unit_braces},{ls.spell_braces},{ls.item_braces}) "
            f"ts={ls.timestamp} full={ls.full_text} drop={ls.dropped_in_addon} last_seq={ls.last_seq} "
            f"cfg_ok={cfg_ok}"
        )
    except (DomainNotLoadedError, CapabilityNotActiveError) as e:
        print(f"  [combat.log]   {type(e).__name__}: {e}")

    # 2. social.group roster
    try:
        gs = dom.social.group.state
        print(
            f"  [social.group] in_group={gs.in_group} in_raid={gs.in_raid} size={gs.size} "
            f"rev={gs.roster_rev} synced={gs.roster_synced} leader={gs.is_leader} assist={gs.is_assistant}"
        )
        for m in gs.members:
            icon = f" icon={m.raid_target_icon}" if m.raid_target_icon else ""
            dead = " DEAD" if m.dead else ""
            off = " OFFLINE" if not m.online else ""
            rrole = f"/{m.raid_role}" if m.raid_role != "NONE" else ""
            print(
                f"    - {m.unit:6s} G{m.subgroup} {m.class_file:8s} {m.role}{rrole:11s} "
                f"{m.name}{icon}{dead}{off}"
            )
    except (DomainNotLoadedError, CapabilityNotActiveError) as e:
        print(f"  [social.group] {type(e).__name__}: {e}")

    # 3. combat.boss
    try:
        bs = dom.combat.boss.state
        print(
            f"  [combat.boss]  avail={bs.available} complete={bs.complete} wow_ms={bs.wow_ms} "
            f"active={len(bs.bosses)}"
        )
        for b in bs.bosses:
            hp_pct = f"{b.hp_pct:.1f}%" if b.hp_pct is not None else "?"
            pw_pct = f"{b.power_pct:.0f}%" if b.power_pct is not None else "?"
            cast_s = (
                f" CAST({b.casting.kind}:{b.casting.spell_name} {b.casting.remaining_text} ni={b.casting.not_interruptible})"
                if b.casting
                else ""
            )
            buffs_s = ", ".join(f"{e.name}({e.stacks or ''}/{e.remaining_text})" for e in b.buffs.entries)
            debuffs_s = ", ".join(f"{e.name}({e.stacks or ''}/{e.remaining_text})" for e in b.debuffs.entries)
            print(
                f"    - {b.unit} {b.name!r} -> target={b.target_name!r} "
                f"hp={b.hp}/{b.hp_max}({hp_pct}) pw={b.power}/{b.power_max}({pw_pct}) dead={b.dead}{cast_s}"
            )
            if buffs_s or debuffs_s:
                print(f"      buffs=[{buffs_s}] | debuffs=[{debuffs_s}]")
    except (DomainNotLoadedError, CapabilityNotActiveError) as e:
        print(f"  [combat.boss]  {type(e).__name__}: {e}")


def main() -> int:
    parser = argparse.ArgumentParser(description="Live ReadOnly verifier for raid domain capabilities.")
    parser.add_argument("--interval", type=float, default=3.0, help="State summary print interval in seconds.")
    parser.add_argument("--verbose-log", action="store_true", help="Print every combat.log line immediately.")
    args = parser.parse_args()

    enc_start_wow_ms: list[int] = [0]

    with WowDomainsClient(
        client_name="verify-raid-live",
        domains=["core", "world", "combat", "social"],
        include_events=True,
        low_level=False,
    ) as dom:
        def _rel(wow_ms: int) -> str:
            if enc_start_wow_ms[0] > 0 and wow_ms >= enc_start_wow_ms[0]:
                return f"+{(wow_ms - enc_start_wow_ms[0]) / 1000.0:.2f}s"
            return f"wow_ms={wow_ms}"

        # Subscribe to all raid-relevant events (check_active=False so callbacks stay armed even before cap enable)
        dom.combat._check_active = False
        dom.social._check_active = False

        @dom.combat.log.on_entry
        def _on_log(ev) -> None:
            resolved_hint = ""
            if "?" in ev.text:
                try:
                    gs = dom.social.group.state
                    for token in _BRACKET_RE.findall(ev.text):
                        if "?" in token:
                            hits = gs.match_wildcard_name(token)
                            if hits:
                                resolved_hint += f"  [wildcard {token!r} -> {[h.name for h in hits]}]"
                except Exception:
                    pass
            if args.verbose_log or "?" in ev.text or ev.lost > 0:
                print(
                    f"[{_ts()}] [LOG #{ev.seq} {_rel(ev.wow_ms)} lost={ev.lost}] {ev.text}{resolved_hint}",
                    flush=True,
                )

        @dom.combat.events.on_encounter
        def _on_enc(ev) -> None:
            if ev.phase == "start":
                enc_start_wow_ms[0] = ev.wow_ms
            print(
                f"[{_ts()}] [ENCOUNTER {ev.phase.upper()}] id={ev.encounter_id} name={ev.name!r} "
                f"diff={ev.difficulty_id} size={ev.group_size} success={ev.success} wow_ms={ev.wow_ms}",
                flush=True,
            )

        @dom.combat.events.on_boss_alert
        def _on_boss_alert(ev) -> None:
            print(
                f"[{_ts()}] [BOSS_ALERT {ev.kind} {_rel(ev.wow_ms)}] {ev.sender}: {ev.text}",
                flush=True,
            )

        @dom.combat.events.on_countdown
        def _on_countdown(ev) -> None:
            print(
                f"[{_ts()}] [COUNTDOWN] type={ev.timer_type} {ev.duration_sec}/{ev.total_sec}s wow_ms={ev.wow_ms}",
                flush=True,
            )

        @dom.combat.events.on_boss_engage
        def _on_boss_engage(ev) -> None:
            print(
                f"[{_ts()}] [BOSS_ENGAGE {_rel(ev.wow_ms)}] units={ev.active_units}",
                flush=True,
            )

        @dom.social.group.on_changed
        def _on_group_changed(ev) -> None:
            print(
                f"[{_ts()}] [GROUP_CHANGED] in_group={ev.in_group} in_raid={ev.in_raid} "
                f"size={ev.size} rev={ev.roster_rev} reason={ev.reason} wow_ms={ev.wow_ms}",
                flush=True,
            )

        @dom.social.group.on_raid_target_changed
        def _on_raid_target(ev) -> None:
            print(
                f"[{_ts()}] [RAID_TARGET] targets={ev.targets} wow_ms={ev.wow_ms}",
                flush=True,
            )

        @dom.social.group.on_ready_check
        def _on_ready_check(ev) -> None:
            print(
                f"[{_ts()}] [READY_CHECK {ev.phase}] initiator={ev.initiator!r} "
                f"unit={ev.unit} name={ev.name!r} ready={ev.ready} dur={ev.duration_sec}s",
                flush=True,
            )

        print("Connected to wow-domains-daemon (ReadOnly). Press Ctrl+C to stop.", flush=True)
        try:
            while True:
                _print_health_and_states(dom)
                time.sleep(max(0.5, args.interval))
        except KeyboardInterrupt:
            print("\nStopped.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
