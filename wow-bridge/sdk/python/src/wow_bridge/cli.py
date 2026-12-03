"""Diagnostic & control CLI (`wow-bridge status|stats|glyph|watch|query|call|key|control`)."""

from __future__ import annotations

import argparse
from dataclasses import asdict
import json
import sys
import time
from typing import Any

from wow_bridge.client import WowBridgeClient
from wow_bridge.types import ControlAction, DaemonStatus

_CONTROL_ALIASES: dict[str, ControlAction] = {
    "pause": ControlAction.PAUSE,
    "resume": ControlAction.RESUME,
    "relocate": ControlAction.RELOCATE,
    "readonly": ControlAction.SET_READONLY,
    "interactive": ControlAction.SET_INTERACTIVE,
    "sync": ControlAction.SYNC_MANIFEST,
}


def _json_default(obj: Any) -> Any:
    if isinstance(obj, bytes):
        return {"__bytes_hex__": obj.hex()}
    return str(obj)


def format_status(st_dict: dict[str, Any]) -> str:
    lanes = st_dict.get("active_lanes") or []
    lane_desc = (
        ", ".join(f"L{l.get('lane_id')}:{l.get('lane_type')}({l.get('cols')}x{l.get('rows')})" for l in lanes)
        if lanes
        else "none (beacon only)"
    )
    m = st_dict.get("metrics") or {}
    cong = str(m.get("congestion", "none")).upper()
    reasons = m.get("congestion_reasons") or []
    cong_str = f"{cong} ({', '.join(reasons)})" if reasons else cong
    backend = m.get("capture_backend") or "unknown"

    lines = [
        f"Lock State   : {st_dict['lock_state']} (foreground={st_dict['foreground_ok']}, backend={backend})",
        f"Uplink Mode  : {st_dict['uplink_mode']} | Congestion: {cong_str}",
        f"Capture      : {st_dict['fps']:.1f} FPS | CRC {st_dict['crc_pass_rate'] * 100:.2f}% | {st_dict['kbps']:.2f} KB/s | dropped={st_dict['frames_dropped']}",
        f"Active Lanes : {lane_desc}",
        f"Clients      : {st_dict['connected_clients']}",
    ]
    if m:
        lines.append(
            f"Delays       : capture={m.get('capture_us_avg', 0)}us (p95 {m.get('capture_us_p95', 0)}us) | "
            f"decode={m.get('decode_us_avg', 0)}us | "
            f"pipeline={m.get('pipeline_delay_ms_avg', 0.0):.2f}ms (p95 {m.get('pipeline_delay_ms_p95', 0.0):.2f}ms)"
        )
    if st_dict.get("last_error"):
        lines.append(f"Last Error   : {st_dict['last_error']}")
    return "\n".join(lines)


def format_stats_dashboard(st: DaemonStatus, ipc_ping_ms: float | None = None) -> str:
    m = st.metrics
    cong = m.congestion.upper()
    if m.congestion_reasons:
        cong = f"{cong} ({', '.join(m.congestion_reasons)})"
    ping_str = f"{ipc_ping_ms:.2f}ms" if ipc_ping_ms is not None else "n/a"

    lines = [
        "=== wow-bridge Channel Observability ===",
        f"Link         : {st.lock_state} | fg={st.foreground_ok} | mode={st.uplink_mode} | backend={m.capture_backend or 'unknown'}",
        f"Congestion   : {cong}",
        f"Throughput   : total={st.kbps:.2f} KB/s | FAST={m.fast_hz:.1f}Hz ({m.fast_kbps:.2f} KB/s) | "
        f"DATA={m.data_blocks_per_sec:.1f}blk/s ({m.data_kbps:.2f} KB/s, tier={m.addon_data_tier}) | AUX={m.aux_roi_hz:.1f}Hz",
        f"Delay (Opt)  : capture={m.capture_us_avg}us (p95 {m.capture_us_p95}us) | decode={m.decode_us_avg}us | "
        f"pipeline={m.pipeline_delay_ms_avg:.2f}ms (p95 {m.pipeline_delay_ms_p95:.2f}ms) | "
        f"state_dt={m.state_interval_ms_avg:.1f}ms (p95 {m.state_interval_ms_p95:.1f}ms)",
        f"Delay (RPC)  : ipc_ping={ping_str} | inject={m.uplink_inject_ms_avg:.1f}ms | "
        f"rpc_rtt last={m.rpc_rtt_ms_last:.1f}ms avg={m.rpc_rtt_ms_avg:.1f}ms p95={m.rpc_rtt_ms_p95:.1f}ms",
        f"Link Health  : fps={st.fps:.1f} | crc={st.crc_pass_rate * 100:.2f}% | "
        f"blocks ok={m.blocks_accepted} dup={m.blocks_duplicated} lost_est={m.blocks_lost_est} | "
        f"reassembly in_flight={m.reassembly_in_flight} corrupt={m.reassembly_corrupt} exp={m.reassembly_expired}",
        f"Queues       : addon_tx={m.addon_queue_packets}pkts/{m.addon_queue_bytes}B (drop={m.addon_dropped_packets}) | "
        f"uplink_q={m.uplink_queue_depth} pending_rpc={m.pending_rpc_count} sack={m.sack_retransmits} | "
        f"ipc_clients={st.connected_clients} evicted={m.ipc_evicted_clients}",
        f"Glyph Canvas : available={m.glyph_available} | rev={m.glyph_rev} | modules={m.glyph_modules} | "
        f"cache_hit={m.glyph_cache_hit_rate * 100:.1f}%",
    ]
    if st.last_error:
        lines.append(f"Last Error   : {st.last_error}")
    return "\n".join(lines)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="wow-bridge", description="wow-bridge CLI client")
    parser.add_argument("--discovery", default=None, help="Override path to daemon.json")
    sub = parser.add_subparsers(dest="command", required=True)

    p_status = sub.add_parser("status", help="Show daemon capture & link health")
    p_status.add_argument("--json", action="store_true", help="Output full status + metrics as JSON")

    p_stats = sub.add_parser("stats", help="Show detailed channel throughput, congestion, and delay metrics")
    p_stats.add_argument("--watch", action="store_true", help="Continuously refresh metrics")
    p_stats.add_argument("--interval", type=float, default=0.5, help="Refresh interval seconds (default: 0.5)")
    p_stats.add_argument("--json", action="store_true", help="Output metrics as JSON")

    p_glyph = sub.add_parser("glyph", help="Inspect decoded Universal Glyph Canvas modules")
    p_glyph.add_argument("--mod", default=None, help="Filter to a single glyph module id")
    p_glyph.add_argument("--watch", action="store_true", help="Continuously stream glyph updates")
    p_glyph.add_argument("--json", action="store_true", help="Output as JSON")

    p_watch = sub.add_parser("watch", help="Live-stream states, events, streams, and glyph updates")
    p_watch.add_argument("--ns", default=None, help="Filter to a single namespace (e.g. wow.kit)")
    p_watch.add_argument("--states", action="store_true", help="Include real-time State updates")
    p_watch.add_argument("--events", action="store_true", help="Include Event updates")
    p_watch.add_argument("--streams", action="store_true", help="Include Stream updates")
    p_watch.add_argument("--glyph", action="store_true", help="Include Glyph Canvas updates")

    p_query = sub.add_parser("query", help="Invoke a read-only Query RPC")
    p_query.add_argument("ns", help="Target addon namespace")
    p_query.add_argument("method", help="Query method name")
    p_query.add_argument("params", nargs="?", default=None, help="Optional JSON params")
    p_query.add_argument("--timeout", type=float, default=2.0, help="Idle timeout seconds")
    p_query.add_argument("--retries", type=int, default=0, help="Opt-in query retry count (default: 0)")
    p_query.add_argument("--sack-rounds", type=int, default=0, help="Opt-in SACK /wb9 r rounds (default: 0 = disabled)")

    p_call = sub.add_parser("call", help="Invoke an idempotent Call RPC")
    p_call.add_argument("ns", help="Target addon namespace")
    p_call.add_argument("method", help="Call method name")
    p_call.add_argument("params", nargs="?", default=None, help="Optional JSON params")
    p_call.add_argument("--hardware-click", action="store_true", help="Allow two-stage hardware click")
    p_call.add_argument("--timeout", type=float, default=8.0, help="Idle timeout seconds")
    p_call.add_argument("--sack-rounds", type=int, default=0, help="Opt-in SACK /wb9 r rounds (default: 0 = disabled)")

    p_key = sub.add_parser("key", help="Send a validated physical key press into foreground WoW")
    p_key.add_argument("key", help="Physical key name (e.g. 1, q, f1, space, tab, numpad1)")
    p_key.add_argument(
        "--mod",
        action="append",
        choices=["shift", "ctrl", "alt"],
        default=[],
        help="Optional modifier key (repeatable: --mod shift --mod ctrl)",
    )
    p_key.add_argument("--hold-ms", type=int, default=35, help="Key hold duration in ms (1..500, default: 35)")
    p_key.add_argument("--ttl-ms", type=int, default=250, help="Queue expiration TTL in ms (1..5000, default: 250)")
    p_key.add_argument("--timeout", type=float, default=2.0, help="IPC wait timeout seconds (default: 2.0)")

    p_ctrl = sub.add_parser("control", help="Send daemon control action")
    p_ctrl.add_argument("action", choices=sorted(_CONTROL_ALIASES.keys()))

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    with WowBridgeClient(
        client_name="wow-bridge-cli",
        discovery_path=args.discovery,
        auto_reconnect=False,
    ) as client:
        if args.command == "status":
            st = client.status()
            payload = asdict(st)
            if args.json:
                print(json.dumps(payload, ensure_ascii=False, default=_json_default))
            else:
                print(format_status(payload))
            return 0

        if args.command == "stats":
            try:
                while True:
                    ping_ms = client.ping(timeout=2.0)
                    st = client.status()
                    if args.json:
                        out = asdict(st)
                        out["ipc_ping_ms"] = round(ping_ms, 3)
                        print(json.dumps(out, ensure_ascii=False, default=_json_default), flush=True)
                    else:
                        if args.watch:
                            print("\x1b[2J\x1b[H", end="")
                        print(format_stats_dashboard(st, ipc_ping_ms=ping_ms), flush=True)
                    if not args.watch:
                        break
                    time.sleep(max(0.1, args.interval))
            except KeyboardInterrupt:
                return 0
            return 0

        if args.command == "control":
            client.control(_CONTROL_ALIASES[args.action])
            print(f"Sent control action: {args.action}")
            return 0

        if args.command == "key":
            res = client.press_key(
                args.key,
                modifiers=args.mod,
                hold_ms=args.hold_ms,
                ttl_ms=args.ttl_ms,
                timeout=args.timeout,
            )
            print(
                json.dumps(
                    {
                        "status": res.status.value,
                        "error": res.error,
                        "rtt_ms": res.rtt_ms,
                    },
                    ensure_ascii=False,
                    default=_json_default,
                )
            )
            return 0 if res.ok else 1

        if args.command == "query":
            params = json.loads(args.params) if args.params else None
            res = client.app(args.ns).query(
                args.method,
                params,
                idle_timeout=args.timeout,
                max_retries=args.retries,
                max_sack_rounds=args.sack_rounds,
            )
            print(
                json.dumps(
                    {"status": res.status.value, "data": res.data, "error": res.error},
                    ensure_ascii=False,
                    default=_json_default,
                )
            )
            return 0 if res.ok else 1

        if args.command == "call":
            params = json.loads(args.params) if args.params else None
            res = client.app(args.ns).call(
                args.method,
                params,
                allow_hardware_click=args.hardware_click,
                idle_timeout=args.timeout,
                max_sack_rounds=args.sack_rounds,
            )
            print(
                json.dumps(
                    {
                        "status": res.status.value,
                        "data": res.data,
                        "error": res.error,
                        "rtt_ms": res.rtt_ms,
                    },
                    ensure_ascii=False,
                    default=_json_default,
                )
            )
            return 0 if res.ok else 1

        if args.command == "glyph":
            client.subscribe(
                include_state=False,
                include_events=False,
                include_streams=False,
                include_glyph=True,
                include_status=False,
            )
            time.sleep(0.15)

            def _emit_glyph() -> None:
                mods = client.glyph_modules()
                if args.mod:
                    mods = {k: v for k, v in mods.items() if k == args.mod}
                if args.json:
                    payload = {
                        "available": client.glyph_available,
                        "rev": client.glyph_rev,
                        "modules": {
                            k: {"complete": v.complete, "rows": [list(r) for r in v.rows]}
                            for k, v in mods.items()
                        },
                    }
                    print(json.dumps(payload, ensure_ascii=False), flush=True)
                else:
                    print(f"Glyph Canvas: available={client.glyph_available} rev={client.glyph_rev} modules={len(mods)}", flush=True)
                    for k, v in sorted(mods.items()):
                        print(f"  [{k}] complete={v.complete} rows={len(v.rows)}", flush=True)
                        for idx, row in enumerate(v.rows):
                            print(f"    {idx}: {' | '.join('?' if c is None else c for c in row)}", flush=True)

            _emit_glyph()
            if not args.watch:
                return 0
            client.on_glyph(args.mod)(lambda _u: _emit_glyph())
            try:
                while True:
                    time.sleep(0.2)
            except KeyboardInterrupt:
                return 0

        if args.command == "watch":
            show_all = not (args.states or args.events or args.streams or args.glyph)
            ns_list = [args.ns] if args.ns else []
            client.subscribe(
                namespaces=ns_list,
                include_state=show_all or args.states,
                include_events=show_all or args.events,
                include_streams=show_all or args.streams,
                include_glyph=show_all or args.glyph,
            )
            target_ns = args.ns or "*"
            if args.ns:
                app = client.app(args.ns)
                if show_all or args.states:
                    app.on_state(None)(lambda u: print(f"[STATE] {u.ns}.{u.name} seq={u.fast_seq} {u.data}"))
                if show_all or args.events:
                    app.on_event(None)(lambda e: print(f"[EVENT] {e.ns}.{e.name} seq={e.seq} lost={e.lost} {e.data}"))
                if show_all or args.streams:
                    app.on_stream(None)(lambda s: print(f"[STREAM:{s.mode.value}] {s.ns}.{s.name} seq={s.seq} {s.data}"))
            if show_all or args.glyph:
                client.on_glyph(None)(
                    lambda g: print(
                        f"[GLYPH] rev={g.rev} available={g.available} updated={list(g.updated_ids)} removed={list(g.removed_ids)}"
                    )
                )
            print(f"Watching wow-bridge ({target_ns})... Press Ctrl+C to stop.")
            try:
                while True:
                    time.sleep(0.2)
            except KeyboardInterrupt:
                return 0

    return 0


if __name__ == "__main__":
    sys.exit(main())
