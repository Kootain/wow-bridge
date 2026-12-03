"""End-to-end integration test: Real compiled Rust `wow-bridge-daemon` binary
(`--capture synthetic --no-tray --synthetic-drop-chunk`) <-> Real Python SDK
(`WowBridgeClient` sync + `AsyncWowBridgeClient` async).
"""

from __future__ import annotations

import asyncio
import os
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

from wow_bridge import (
    AsyncWowBridgeClient,
    ControlAction,
    ResponseStatus,
    WowBridgeClient,
)

REPO_ROOT = Path(__file__).resolve().parents[1]
DAEMON_BIN = (
    REPO_ROOT
    / "daemon"
    / "target"
    / "debug"
    / ("wow-bridge-daemon.exe" if os.name == "nt" else "wow-bridge-daemon")
)


def wait_for_file(path: Path, timeout_s: float = 10.0) -> None:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if path.exists() and path.stat().st_size > 0:
            return
        time.sleep(0.05)
    raise TimeoutError(f"daemon discovery file did not appear at {path}")


def run_sync_e2e(disc_path: Path) -> None:
    events_seen = []
    streams_seen = []
    aux_seen = []
    progress_seen = []
    ev_event = threading.Event()
    st_event = threading.Event()
    aux_event = threading.Event()

    with WowBridgeClient(
        client_name="py-sync-e2e",
        discovery_path=disc_path,
        connect_timeout=5.0,
    ) as client:
        assert client.connected, "sync client should connect via daemon.json"
        rtt_ms = client.ping()
        assert rtt_ms < 200.0, f"unexpectedly high ping rtt: {rtt_ms}ms"

        demo = client.app("demo")

        @demo.on_event("loot")
        def _on_loot(ev):
            events_seen.append(ev)
            ev_event.set()

        @demo.on_stream("ah.snapshot")
        def _on_stream(sm):
            streams_seen.append(sm)
            st_event.set()

        @client.on_aux_roi
        def _on_aux(roi):
            aux_seen.append(roi)
            aux_event.set()

        # 1. Wait for StateFrame (decoded from Display P3 synthetic optical pixels).
        state = demo.wait_state("player", lambda s: isinstance(s, dict) and s.get("hp") == 100, timeout=5.0)
        assert state is not None and state["hp"] == 100, f"bad player state: {state}"

        # 2. Verify Event, Stream, AuxRoi arrived.
        assert ev_event.wait(5.0), "did not receive demo:loot Event"
        assert st_event.wait(5.0), "did not receive demo:ah.snapshot Stream"
        assert aux_event.wait(5.0), "did not receive AuxRoi frame"
        assert events_seen[0].data["item"] == 6532
        assert events_seen[0].lost == 0
        assert streams_seen[0].data["qty"] == 200
        assert aux_seen[0].width == 16 and aux_seen[0].height == 8

        # 3. Default ReadOnly safety gate must reject queries and press_key.
        ro = demo.query("bag.free", idle_timeout=2.0)
        assert ro.status == ResponseStatus.UPLINK_DISABLED, f"expected UPLINK_DISABLED, got {ro}"
        ro_key = client.press_key("1")
        assert ro_key.status == ResponseStatus.UPLINK_DISABLED, f"expected UPLINK_DISABLED for press_key, got {ro_key}"

        # 4. Enable Interactive mode via IPC control.
        client.control(ControlAction.SET_INTERACTIVE)
        deadline = time.monotonic() + 3.0
        while time.monotonic() < deadline:
            if client.status().uplink_mode == "interactive":
                break
            time.sleep(0.05)
        assert client.status().uplink_mode == "interactive"

        # 5. Batched query_many (`bag.free` + `ping`).
        batch = demo.query_many(
            [("bag.free", None), ("ping", {"hello": "python-sdk"})],
            idle_timeout=4.0,
        )
        assert batch.results["bag.free"].status == ResponseStatus.OK
        assert batch.results["bag.free"].data["free"] == 42
        assert batch.results["ping"].status == ResponseStatus.OK
        assert batch.results["ping"].data["echo"] == {"hello": "python-sdk"}

        # 6a. Default max_sack_rounds=0 MUST NOT send `/wb9 r` when chunk 1 is dropped!
        no_sack = demo.query("large", idle_timeout=0.9)
        assert no_sack.status == ResponseStatus.TIMEOUT_UNCERTAIN, (
            f"expected timeout when SACK disabled by default, got: {no_sack}"
        )
        time.sleep(0.3)
        assert client.status().metrics.sack_retransmits == 0, (
            f"SACK must not fire by default: {client.status().metrics}"
        )

        # 6b. Opt-in `max_sack_rounds=2` recovers dropped chunk via `/wb9 r`!
        large = demo.query(
            "large",
            {"drop": True},
            idle_timeout=6.0,
            max_sack_rounds=2,
            on_progress=lambda r, t: progress_seen.append((r, t)),
        )
        assert large.status == ResponseStatus.OK, f"large query failed: {large}"
        assert len(large.data["data"]) > 2000
        assert progress_seen, "expected progress callbacks during multi-chunk SACK transfer"

        # 7. Two-stage hardware click call (`trade.accept`).
        click_res = demo.call(
            "trade.accept",
            allow_hardware_click=True,
            idle_timeout=5.0,
        )
        assert click_res.status == ResponseStatus.OK, f"hardware click failed: {click_res}"
        assert click_res.data == {"accepted": True, "clicked": True}

        # 8. Server-streaming call (`ah.scan`).
        batches = list(demo.call_stream("ah.scan", idle_timeout=5.0))
        assert [b.batch_seq for b in batches] == [0, 1, 2]
        assert batches[-1].is_final is True
        assert [b.data["batch"] for b in batches] == [0, 1, 2]

        # 8b. Physical press_key (valid key + modifiers, plus safety rejections).
        ok_key = client.press_key("1", modifiers=["shift"], hold_ms=30, ttl_ms=500)
        assert ok_key.ok and ok_key.status == ResponseStatus.OK, f"press_key failed: {ok_key}"

        f10_key = client.press_key("f10")
        assert f10_key.status == ResponseStatus.BAD_PARAMS, f"F10 kill-switch must be rejected: {f10_key}"

        alt_f4 = client.press_key("f4", modifiers=["alt"])
        assert alt_f4.status == ResponseStatus.BAD_PARAMS, f"Alt+F4 must be rejected: {alt_f4}"

        long_hold = client.press_key("1", hold_ms=900)
        assert long_hold.status == ResponseStatus.BAD_PARAMS, f"hold_ms > 500 must be rejected: {long_hold}"

        # 9. Verify rich ChannelMetrics observability (rates, delays, SACK, addon heartbeat, congestion).
        deadline = time.monotonic() + 2.0
        while time.monotonic() < deadline:
            m = client.status().metrics
            if m.fast_hz > 0 and m.rpc_rtt_ms_last > 0 and m.sack_retransmits >= 1:
                break
            time.sleep(0.05)
        m = client.status().metrics
        assert m.capture_backend == "synthetic-sim", f"unexpected backend: {m.capture_backend}"
        assert m.fast_hz > 0, f"expected fast_hz > 0: {m}"
        assert m.capture_us_avg > 0, f"expected capture_us_avg > 0: {m}"
        assert m.pipeline_delay_ms_p95 > 0, f"expected pipeline_delay_ms_p95 > 0: {m}"
        assert m.blocks_accepted > 0, f"expected blocks_accepted > 0: {m}"
        assert m.sack_retransmits >= 1, f"expected sack_retransmits >= 1: {m}"
        assert m.rpc_rtt_ms_last > 0 and m.rpc_rtt_ms_p95 > 0, f"expected rpc_rtt > 0: {m}"
        assert m.addon_data_tier == "M", f"expected heartbeat tier 'M': {m}"
        assert m.congestion in ("none", "elevated", "congested")
        print(
            f"  [PASS] Observability metrics: FAST={m.fast_hz:.1f}Hz DATA={m.data_kbps:.2f}KB/s "
            f"capture={m.capture_us_avg}us pipeline_p95={m.pipeline_delay_ms_p95:.2f}ms "
            f"rpc_p95={m.rpc_rtt_ms_p95:.1f}ms sack={m.sack_retransmits} congestion={m.congestion}"
        )

    print("  [PASS] Sync WowBridgeClient E2E against live Rust wow-bridge-daemon")


async def run_async_e2e(disc_path: Path) -> None:
    async with AsyncWowBridgeClient(
        client_name="py-async-e2e",
        discovery_path=disc_path,
        connect_timeout=5.0,
    ) as client:
        demo = client.app("demo")
        res = await demo.query("ping", {"async": True}, idle_timeout=4.0)
        assert res.status == ResponseStatus.OK
        assert res.data["echo"] == {"async": True}

        stream_batches = []
        async for batch in demo.call_stream("ah.scan", idle_timeout=5.0):
            stream_batches.append(batch.batch_seq)
        assert stream_batches == [0, 1, 2]

        pk = await client.press_key("q", modifiers=["ctrl"], hold_ms=25, ttl_ms=500)
        assert pk.ok and pk.status == ResponseStatus.OK, f"async press_key failed: {pk}"

    print("  [PASS] Async AsyncWowBridgeClient E2E against live Rust wow-bridge-daemon")


def main() -> int:
    if not DAEMON_BIN.exists():
        print(f"ERROR: daemon binary not found at {DAEMON_BIN}", file=sys.stderr)
        return 1

    with tempfile.TemporaryDirectory(prefix="wb_py_e2e_") as tmpdir:
        disc_path = Path(tmpdir) / "daemon.json"
        cmd = [
            str(DAEMON_BIN),
            "--capture",
            "synthetic",
            "--no-tray",
            "--port",
            "0",
            "--fps",
            "120",
            "--discovery-file",
            str(disc_path),
            "--synthetic-drop-chunk",
            "--log-level",
            "warn",
        ]
        proc = subprocess.Popen(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            wait_for_file(disc_path, timeout_s=10.0)
            run_sync_e2e(disc_path)
            asyncio.run(run_async_e2e(disc_path))
            from wow_bridge.cli import main as cli_main

            rc = cli_main(["--discovery", str(disc_path), "stats"])
            assert rc == 0, f"wow-bridge stats exited with {rc}"
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5.0)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5.0)

    print("ALL PYTHON SDK <-> RUST DAEMON E2E CHECKS PASSED!")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
