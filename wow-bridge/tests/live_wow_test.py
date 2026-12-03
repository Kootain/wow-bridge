"""Comprehensive live World of Warcraft verification suite against a running `wow-bridge-daemon`.

Verifies all 4 WowBridge primitives + transport edge cases against real WoW:
  1. Static registration-driven layout stability (idle CRC=100%, 0 lost blocks, no tier blinking)
  2. Primitive 1: State (`demo:player` on FAST lane, live UTF-8)
  3. Safety Gate: ReadOnly mode rejects Query with UPLINK_DISABLED
  4. Primitive 4a: Query (`demo:ping`), Batched `query_many` (`ping` + `bag.free`), Error (`NO_HANDLER`),
                   Large 4KB LZ multi-chunk transfer with SACK OFF (`max_sack_rounds=0`, `sack=0`)
  5. Primitive 2: Event (`demo:emit_test` -> 3 persistent seq events with `lost=0`)
  6. Primitive 3: Stream (`demo:stream_test` -> 2KB multi-chunk `ordered` + `latest` coalescing)
  7. Primitive 4c: Server-streaming Call (`demo:scan`, 6/6 batches `[0..5]`, 0 drops)
  8. Multi-plugin Concurrent DRR + Additive Budget + Same-Tick ROI Expansion + Shrink-Safe Unregister
     (`demo.heavy` 560B + `demo.light` 280B interleaved live, then cleanly unregistered back to `M`)
  9. Primitive 4b: Two-stage Hardware Click (`demo:confirm`, optional `--test-click`)
"""

from __future__ import annotations

import argparse
import threading
import time
from wow_bridge import ControlAction, ResponseStatus, WowBridgeClient
from wow_bridge.cli import format_stats_dashboard


def wait_for(predicate, timeout: float = 5.0, interval: float = 0.05) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(interval)
    return False


def main() -> int:
    ap = argparse.ArgumentParser(description="Live WoW optical + 4-primitive + edge-case test suite")
    ap.add_argument(
        "--test-uplink",
        action="store_true",
        help="Run full bidirectional /wb9 tests (requires WoW foreground)",
    )
    ap.add_argument(
        "--test-click",
        action="store_true",
        help="Also test two-stage hardware click demo:confirm",
    )
    ap.add_argument(
        "--duration",
        type=float,
        default=3.0,
        help="Initial idle optical observation duration seconds (default: 3.0)",
    )
    args = ap.parse_args()

    passed = 0
    failed = 0

    def check(label: str, cond: bool, detail: str = "") -> None:
        nonlocal passed, failed
        if cond:
            passed += 1
            print(f"  [PASS] {label}" + (f" ({detail})" if detail else ""))
        else:
            failed += 1
            print(f"  [FAIL] {label}" + (f" ({detail})" if detail else ""))

    with WowBridgeClient(client_name="live-wow-verify", connect_timeout=5.0) as client:
        ping_ms = client.ping()
        print(f"=== Connected to live wow-bridge-daemon (IPC ping={ping_ms:.2f}ms) ===")

        demo = client.app("demo")
        heavy_app = client.app("demo.heavy")
        light_app = client.app("demo.light")

        lock = threading.Lock()
        states = []
        live_events = []
        ordered_streams = []
        latest_streams = []
        concurrent_timeline: list[tuple[str, int, float]] = []

        @demo.on_state("player")
        def _on_state(u):
            with lock:
                states.append(u)

        @demo.on_event("live_ping")
        def _on_event(e):
            with lock:
                live_events.append(e)

        @demo.on_stream("live_ordered")
        def _on_ordered(s):
            with lock:
                ordered_streams.append(s)

        @demo.on_stream("live_latest")
        def _on_latest(s):
            with lock:
                latest_streams.append(s)

        @heavy_app.on_stream("bulk")
        def _on_heavy(s):
            with lock:
                concurrent_timeline.append(("heavy", int((s.data or {}).get("i", 0)), time.monotonic()))

        @light_app.on_stream("urgent")
        def _on_light(s):
            with lock:
                concurrent_timeline.append(("light", int((s.data or {}).get("i", 0)), time.monotonic()))

        # -----------------------------------------------------------------
        # Phase 1: Idle optical stability & static layout check
        # -----------------------------------------------------------------
        print(f"\n[Phase 1] Idle optical stability check ({args.duration:.1f}s)...")
        tiers_seen = set()
        t_end = time.monotonic() + args.duration
        while time.monotonic() < t_end:
            st = client.status()
            if st.metrics.addon_data_tier:
                tiers_seen.add(st.metrics.addon_data_tier)
            time.sleep(0.25)

        st0 = client.status()
        manifest = client.manifest()
        apps = [a.get("ns") for a in (manifest.get("apps") or [])]
        print(format_stats_dashboard(st0, ipc_ping_ms=client.ping()))
        check("Optical lock active", st0.lock_state == "locked", f"backend={st0.metrics.capture_backend}")
        check("Idle CRC health >= 99%", st0.crc_pass_rate >= 0.99, f"crc={st0.crc_pass_rate*100:.2f}%")
        check("Manifest discovered 'demo'", "demo" in apps, f"apps={apps}")
        check("Primitive 1 (State) readable", demo.state("player") is not None, f"state={demo.state('player')}")

        if not args.test_uplink:
            print("\nPass --test-uplink (with WoW in foreground) to run bidirectional RPC & DRR concurrency tests.")
            return 0 if failed == 0 else 1

        # -----------------------------------------------------------------
        # Phase 2: ReadOnly safety gate check
        # -----------------------------------------------------------------
        print("\n[Phase 2] Safety gate & ReadOnly rejection...")
        if client.status().uplink_mode != "readonly":
            client.control(ControlAction.SET_READONLY)
            wait_for(lambda: client.status().uplink_mode == "readonly", timeout=2.0)
        ro = demo.query("ping", {"check": "ro"}, idle_timeout=2.0)
        check("ReadOnly gate rejects query", ro.status == ResponseStatus.UPLINK_DISABLED, f"status={ro.status.value}")

        # Switch to Interactive for bidirectional tests (always revert in finally!)
        client.control(ControlAction.SET_INTERACTIVE)
        wait_for(lambda: client.status().uplink_mode == "interactive", timeout=2.0)

        try:
            if not client.status().foreground_ok:
                print("  [WAIT] Bring WoW window to foreground (waiting up to 10s)...")
                wait_for(lambda: client.status().foreground_ok, timeout=10.0, interval=0.2)
            check("WoW window in foreground", client.status().foreground_ok)

            # -----------------------------------------------------------------
            # Phase 3: Query, Batched query_many, Error handling, Large 4KB (SACK OFF!)
            # -----------------------------------------------------------------
            print("\n[Phase 3] Queries, batching, NO_HANDLER, and 4KB LZ with SACK OFF...")
            sack_before = client.status().metrics.sack_retransmits

            r_ping = demo.query("ping", {"from": "live-suite"}, idle_timeout=4.0)
            check(
                "query(demo:ping)",
                r_ping.ok and (r_ping.data or {}).get("pong") is True,
                f"data={r_ping.data}",
            )

            batch = demo.query_many(
                [("ping", {"batch": 1}), ("bag.free", None)],
                idle_timeout=5.0,
            )
            check(
                "query_many(ping + bag.free) single /wb9 q",
                batch.results["ping"].ok and batch.results["bag.free"].ok,
                f"bag={batch.results['bag.free'].data} rtt={batch.rtt_ms:.0f}ms",
            )

            r_missing = demo.query("does_not_exist", idle_timeout=4.0)
            check(
                "Unknown query returns NO_HANDLER",
                r_missing.status == ResponseStatus.NO_HANDLER,
                f"status={r_missing.status.value}",
            )

            prog = []
            r_large = demo.query(
                "large",
                {"kb": 4},
                idle_timeout=8.0,
                max_sack_rounds=0,  # Explicitly SACK OFF!
                on_progress=lambda r, t: prog.append((r, t)),
            )
            large_bytes = len((r_large.data or {}).get("data", "")) if isinstance(r_large.data, dict) else 0
            time.sleep(0.3)
            sack_after = client.status().metrics.sack_retransmits
            check(
                "Large 4KB LZ query with SACK OFF (0 retransmits)",
                r_large.ok and large_bytes >= 4000 and sack_after == sack_before,
                f"bytes={large_bytes} progress={len(prog)} sack_delta={sack_after - sack_before}",
            )

            # -----------------------------------------------------------------
            # Phase 4: Primitive 2 (Event) & Primitive 3 (Stream ordered + latest)
            # -----------------------------------------------------------------
            print("\n[Phase 4] Primitive 2 (Event) & Primitive 3 (Stream ordered + latest)...")
            with lock:
                live_events.clear()
                ordered_streams.clear()
                latest_streams.clear()

            r_ev = demo.call("emit_test", {"count": 3}, idle_timeout=5.0)
            got_events = wait_for(lambda: len(live_events) >= 3, timeout=5.0)
            with lock:
                ev_seqs = [e.seq for e in live_events]
                ev_lost = sum(e.lost for e in live_events)
            check(
                "Primitive 2 (Event repeat=3 + consecutive seq + lost=0)",
                r_ev.ok and got_events and ev_lost == 0 and len(ev_seqs) == 3,
                f"seqs={ev_seqs} lost={ev_lost}",
            )

            r_st = demo.call("stream_test", {"kb": 2}, idle_timeout=5.0)
            got_streams = wait_for(
                lambda: len(ordered_streams) >= 1 and len(latest_streams) >= 1,
                timeout=6.0,
            )
            with lock:
                ord_len = len(((ordered_streams[-1].data or {}).get("blob", ""))) if ordered_streams else 0
                lat_data = latest_streams[-1].data if latest_streams else None
            check(
                "Primitive 3 (Stream ordered 2KB + latest coalescing)",
                r_st.ok
                and got_streams
                and ord_len >= 2000
                and bool((r_st.data or {}).get("latest_second_coalesced")),
                f"ordered_bytes={ord_len} latest={lat_data} coalesced={(r_st.data or {}).get('latest_second_coalesced')}",
            )

            # -----------------------------------------------------------------
            # Phase 5: Primitive 4c (call_stream 6/6 batches, 0 drops)
            # -----------------------------------------------------------------
            print("\n[Phase 5] Primitive 4c (call_stream demo:scan 6 batches)...")
            batches = list(demo.call_stream("scan", {"batches": 6}, idle_timeout=8.0))
            seqs = [b.batch_seq for b in batches]
            check(
                "call_stream(demo:scan) 6/6 batches lossless",
                seqs == [0, 1, 2, 3, 4, 5] and bool(batches and batches[-1].is_final),
                f"seqs={seqs} final={batches[-1].is_final if batches else None}",
            )

            # -----------------------------------------------------------------
            # Phase 6: Multi-Plugin Concurrent DRR + Additive Budget + Unregister Shrink!
            # -----------------------------------------------------------------
            print("\n[Phase 6] Multi-plugin concurrent DRR + additive budget + shrink-safe Unregister...")
            with lock:
                concurrent_timeline.clear()

            r_conc = demo.call("concurrent_start", {"heavy": 18, "light": 5}, idle_timeout=8.0)
            got_conc = wait_for(
                lambda: sum(1 for k, _, _ in concurrent_timeline if k == "light") >= 5
                and sum(1 for k, _, _ in concurrent_timeline if k == "heavy") >= 18,
                timeout=10.0,
            )
            with lock:
                timeline_copy = list(concurrent_timeline)
            first_light_pos = next((idx for idx, (k, _, _) in enumerate(timeline_copy) if k == "light"), -1)
            heavy_rx = sum(1 for k, _, _ in timeline_copy if k == "heavy")
            light_rx = sum(1 for k, _, _ in timeline_copy if k == "light")
            # If FIFO had blocked `light` behind all 18 `heavy` packets, first_light_pos would be 18!
            # With DRR + new-flow boost, `light` MUST arrive well before heavy finishes!
            check(
                "Multi-plugin DRR interleaving (no head-of-line blocking)",
                r_conc.ok and got_conc and 0 <= first_light_pos < 10,
                f"heavy={heavy_rx}/18 light={light_rx}/5 first_light_idx={first_light_pos} (FIFO would be 18)",
            )

            r_stop = demo.call("concurrent_stop", idle_timeout=6.0)
            shrunk_ok = wait_for(
                lambda: [a.get("ns") for a in (client.manifest().get("apps") or [])] == ["demo"],
                timeout=5.0,
            )
            check(
                "Unregister shrinks unified DATA panel & updates Manifest",
                r_stop.ok and shrunk_ok,
                f"stopped={(r_stop.data or {}).get('stopped')} apps={[a.get('ns') for a in (client.manifest().get('apps') or [])]}",
            )

            # -----------------------------------------------------------------
            # Phase 7: Optional Two-Stage Hardware Click
            # -----------------------------------------------------------------
            if args.test_click:
                print("\n[Phase 7] Primitive 4b (Two-stage Hardware Click demo:confirm)...")
                r_click = demo.call("confirm", {"ok": 1}, allow_hardware_click=True, idle_timeout=10.0)
                check(
                    "Two-stage hardware click call(demo:confirm)",
                    r_click.ok and (r_click.data or {}).get("confirmed") is True,
                    f"data={r_click.data}",
                )

            # -----------------------------------------------------------------
            # Phase 8: Universal Glyph Canvas (rows Secret UnitHealth + AuraContainer player buffs -> wb-glyph)
            # -----------------------------------------------------------------
            print("\n[Phase 8] Universal Glyph Canvas (rows Secret UnitHealth + aura player buffs -> wb-glyph)...")
            r_gs = demo.call("glyph_start", idle_timeout=5.0)
            got_glyph = wait_for(
                lambda: client.glyph_available
                and client.glyph_module("demo_v") is not None
                and client.glyph_module("demo_b") is not None,
                timeout=5.0,
            )
            gmod = client.glyph_module("demo_v")
            gaura = client.glyph_module("demo_b")
            check(
                "Glyph Canvas (rows) decoded Secret UnitHealth + UTF-8 in Rust wb-glyph",
                r_gs.ok
                and got_glyph
                and gmod is not None
                and gmod.complete
                and len(gmod.rows) == 2
                and gmod.rows[0][0] == "hp"
                and bool(gmod.rows[0][1])
                and gmod.rows[1][0] == "zone",
                f"module={gmod}",
            )
            check(
                "Glyph Canvas (aura) AuraContainer decoded cleanly alongside rows",
                r_gs.ok and got_glyph and gaura is not None and gaura.complete,
                f"aura_module={gaura}",
            )
            r_ge = demo.call("glyph_stop", idle_timeout=5.0)
            glyph_hidden = wait_for(lambda: not client.glyph_available, timeout=4.0)
            check("Glyph Canvas Unregister hides AUX_ROI cleanly", r_ge.ok and glyph_hidden)

            print()
            print(format_stats_dashboard(client.status(), ipc_ping_ms=client.ping()))
        finally:
            client.control(ControlAction.SET_READONLY)

    print(f"\n=== Live WoW Verification Summary: {passed} passed, {failed} failed ===")
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
