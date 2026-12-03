"""Integration tests for synchronous `WowBridgeClient` against MockDaemon."""

from __future__ import annotations

import threading
import time
from pathlib import Path

import pytest

from mock_daemon import MockDaemon
from wow_bridge import (
    AuthError,
    CallError,
    CodecKind,
    ControlAction,
    ResponseStatus,
    StreamMode,
    WowBridgeClient,
    minipack,
)
from wow_bridge.ipc import write_ipc_frame_sync


def test_sync_auth_rejection(tmp_path: Path) -> None:
    daemon = MockDaemon(tmp_path / "daemon.json")
    daemon.start()
    try:
        with pytest.raises(AuthError):
            WowBridgeClient(
                endpoint=daemon.endpoint,
                token="00000000000000000000000000000000",
                auto_reconnect=False,
            ).connect()
    finally:
        daemon.stop()


def test_sync_all_four_primitives_and_reconnect(tmp_path: Path) -> None:
    disc = tmp_path / "daemon.json"
    daemon = MockDaemon(disc)

    def handle_query(conn, req):
        req_id = req["client_req_id"]
        # Simulate progress updates before final result
        write_ipc_frame_sync(conn, {"type": "call_progress", "client_req_id": req_id, "received_chunks": 1, "total_chunks": 2})
        write_ipc_frame_sync(conn, {"type": "call_progress", "client_req_id": req_id, "received_chunks": 2, "total_chunks": 2})
        results = []
        for it in req["items"]:
            if it["method"] == "bag.free":
                results.append({
                    "ns": it["ns"],
                    "method": it["method"],
                    "status": "ok",
                    "codec": "minipack",
                    "payload": minipack.encode({"free": 18}),
                    "error": None,
                })
            elif it["method"] == "secret.val":
                results.append({
                    "ns": it["ns"],
                    "method": it["method"],
                    "status": "unreadable",
                    "codec": "raw",
                    "payload": b"",
                    "error": "secret",
                })
        write_ipc_frame_sync(conn, {"type": "query_result", "client_req_id": req_id, "results": results, "rtt_ms": 42.0, "retries": 0})

    def handle_call(conn, req):
        req_id = req["client_req_id"]
        if req["streaming"]:
            write_ipc_frame_sync(conn, {
                "type": "call_stream_chunk",
                "client_req_id": req_id,
                "batch_seq": 0,
                "is_final": False,
                "codec": "minipack",
                "payload": minipack.encode({"page": 1}),
            })
            write_ipc_frame_sync(conn, {
                "type": "call_stream_chunk",
                "client_req_id": req_id,
                "batch_seq": 1,
                "is_final": True,
                "codec": "minipack",
                "payload": minipack.encode({"page": 2, "done": True}),
            })
            return
        if req["method"] == "reject_me":
            write_ipc_frame_sync(conn, {
                "type": "call_result",
                "client_req_id": req_id,
                "status": "rejected",
                "codec": "minipack",
                "payload": b"",
                "error": "in combat",
                "rtt_ms": 15.0,
            })
            return
        if req["method"] == "disabled_me":
            write_ipc_frame_sync(conn, {
                "type": "call_result",
                "client_req_id": req_id,
                "status": "uplink_disabled",
                "codec": "raw",
                "payload": b"",
                "error": "readonly mode",
                "rtt_ms": 1.0,
            })
            return
        params = minipack.decode(req["params"])
        write_ipc_frame_sync(conn, {
            "type": "call_result",
            "client_req_id": req_id,
            "status": "ok",
            "codec": "minipack",
            "payload": minipack.encode({"accepted": True, "trade": params["trade"]}),
            "error": None,
            "rtt_ms": 95.0,
        })

    daemon.query_handler = handle_query
    daemon.call_handler = handle_call
    daemon.start()

    try:
        with WowBridgeClient(discovery_path=disc, client_name="test-sync") as client:
            assert client.ping() < 500.0
            assert client.status().lock_state == "locked"
            kit = client.app("wow.kit")

            # 1. State + wait_state
            def push_state():
                time.sleep(0.05)
                daemon.broadcast({
                    "type": "state_frame",
                    "fast_seq": 7,
                    "captured_at_ns": 1000,
                    "chat_open": False,
                    "cmd_box_open": False,
                    "slots": [{
                        "ns": "wow.kit",
                        "name": "player",
                        "ns_id": 2,
                        "slot_id": 1,
                        "codec": "minipack",
                        "payload": minipack.encode({"combat": True, "hp": 88}),
                    }],
                })

            threading.Thread(target=push_state, daemon=True).start()
            got_state = kit.wait_state("player", lambda s: s["combat"] is True, timeout=2.0)
            assert got_state == {"combat": True, "hp": 88}
            assert kit.state("player") == {"combat": True, "hp": 88}

            # 2. Event with seq + lost
            ev_q = kit.subscribe_event_queue("loot")
            daemon.broadcast({
                "type": "event",
                "ns": "wow.kit",
                "name": "loot",
                "ns_id": 2,
                "topic_id": 3,
                "seq": 10,
                "lost": 2,
                "received_at_ns": 2000,
                "codec": "minipack",
                "payload": minipack.encode({"item": 6532, "name": "明亮的小珠"}),
            })
            ev = ev_q.get(timeout=2.0)
            assert ev.seq == 10 and ev.lost == 2 and ev.data["item"] == 6532

            # 3. Stream (ordered & latest)
            st_q = kit.subscribe_stream_queue()
            daemon.broadcast({
                "type": "stream",
                "ns": "wow.kit",
                "name": "commerce.auto",
                "ns_id": 2,
                "topic_id": 11,
                "mode": "latest",
                "seq": 5,
                "chunk_count": 3,
                "received_at_ns": 3000,
                "codec": "minipack",
                "payload": minipack.encode({"active": True}),
            })
            sm = st_q.get(timeout=2.0)
            assert sm.mode == StreamMode.LATEST and sm.chunk_count == 3 and sm.data == {"active": True}

            # 4a. Query + query_many + progress
            progress_seen: list[tuple[int, int]] = []
            batch = kit.query_many(
                [("bag.free", None), ("secret.val", None)],
                on_progress=lambda a, b: progress_seen.append((a, b)),
            )
            assert batch.results["bag.free"].data == {"free": 18}
            assert batch.results["secret.val"].status == ResponseStatus.UNREADABLE
            assert progress_seen == [(1, 2), (2, 2)]

            # 4b. Call + error statuses
            ok_res = kit.call("trade.accept", {"trade": 1001}, allow_hardware_click=True)
            assert ok_res.ok and ok_res.data == {"accepted": True, "trade": 1001}

            rej = kit.call("reject_me")
            assert rej.status == ResponseStatus.REJECTED

            with pytest.raises(CallError) as exc_info:
                kit.call("disabled_me", raise_on_error=True)
            assert exc_info.value.status == ResponseStatus.UPLINK_DISABLED

            # 4c. Server-streaming call_stream
            pages = list(kit.call_stream("ah.scan", {"house": "alliance"}))
            assert len(pages) == 2
            assert pages[0].data == {"page": 1} and not pages[0].is_final
            assert pages[1].data == {"page": 2, "done": True} and pages[1].is_final

            # 5. Control command & physical press_key
            client.control(ControlAction.RELOCATE)
            time.sleep(0.05)
            assert "relocate" in daemon.received_controls

            pk = client.press_key("1", modifiers=["Shift"], hold_ms=35, ttl_ms=250)
            assert pk.ok and pk.status == ResponseStatus.OK and pk.rtt_ms > 0
            assert daemon.received_keys[-1]["key"] == "1"
            assert daemon.received_keys[-1]["modifiers"] == ["shift"]

            bad_mod = client.press_key("1", modifiers=["win"])
            assert not bad_mod.ok and bad_mod.status == ResponseStatus.BAD_PARAMS

            # 5b. GlyphSnapshot + GlyphDelta local mirror & targeted callbacks
            glyph_updates = []
            glyph_ev = threading.Event()

            @client.on_glyph("vitals")
            def _on_vitals(upd):
                glyph_updates.append(upd)
                if upd.rev >= 2:
                    glyph_ev.set()

            daemon.broadcast({
                "type": "glyph_snapshot",
                "rev": 1,
                "captured_at_ns": 4000,
                "available": True,
                "modules": {
                    "vitals": {"complete": True, "rows": [["hp", "12450"]]},
                    "pb": {"complete": True, "rows": [["奥术智慧", "", "28m"]]},
                },
            })
            daemon.broadcast({
                "type": "glyph_delta",
                "base_rev": 1,
                "rev": 2,
                "captured_at_ns": 5000,
                "available": True,
                "updated": {"vitals": {"complete": True, "rows": [["hp", "11900"]]}},
                "removed": ["pb"],
            })
            assert glyph_ev.wait(2.0)
            assert client.glyph_available is True
            assert client.glyph_rev == 2
            vmod = client.glyph_module("vitals")
            assert vmod is not None and vmod.complete is True and vmod.rows == (("hp", "11900"),)
            assert client.glyph_module("pb") is None
            assert len(glyph_updates) == 2

            # 6. Auto-reconnect across daemon restart on brand-new port & token!
            old_endpoint = daemon.endpoint
            old_token = daemon.token
            daemon.stop()
            time.sleep(0.05)
            daemon.start()
            assert daemon.endpoint != old_endpoint or daemon.token != old_token

            deadline = time.monotonic() + 3.0
            while not client.connected and time.monotonic() < deadline:
                time.sleep(0.05)
            assert client.connected, "client should auto-reconnect after daemon restart"
            assert client.ping(timeout=1.0) < 500.0
    finally:
        daemon.stop()


def test_sync_client_ext_request_events_reconnect_and_deferred_replay(tmp_path: Path) -> None:
    import msgpack
    from wow_bridge import ExtEvent

    disc = tmp_path / "daemon_ext.json"
    daemon = MockDaemon(disc)

    def handle_ext(conn, req):
        req_id = req["client_req_id"]
        ch = req["channel"]
        raw = bytes(req.get("payload", b""))
        data = msgpack.unpackb(raw, raw=False) if raw else None
        if ch == "ext.echo":
            write_ipc_frame_sync(
                conn,
                {
                    "type": "ext_resp",
                    "client_req_id": req_id,
                    "ok": True,
                    "error_code": None,
                    "error": None,
                    "payload": msgpack.packb({"echo": data}, use_bin_type=True),
                },
            )
        elif ch == "ext.resub":
            write_ipc_frame_sync(
                conn,
                {
                    "type": "ext_resp",
                    "client_req_id": req_id,
                    "ok": True,
                    "error_code": None,
                    "error": None,
                    "payload": msgpack.packb({"resubscribed": True}, use_bin_type=True),
                },
            )
        else:
            write_ipc_frame_sync(
                conn,
                {
                    "type": "ext_resp",
                    "client_req_id": req_id,
                    "ok": False,
                    "error_code": "UNKNOWN_CHANNEL",
                    "error": f"unknown: {ch}",
                    "payload": b"",
                },
            )

    daemon.ext_handler = handle_ext
    daemon.start()
    try:
        # Pure ext client: all low-level flags False -> defer_initial_replay auto-True!
        with WowBridgeClient(
            discovery_path=disc,
            client_name="sync-ext-test",
            include_state=False,
            include_events=False,
            include_streams=False,
            include_glyph=False,
            include_status=True,
        ) as client:
            assert daemon.received_hellos[-1].get("defer_initial_replay") is True

            # 1. ext_request success & structured error
            resp = client.ext_request("ext.echo", {"k": 123, "items": ["a", "b"]})
            assert resp.ok is True
            assert resp.error_code is None
            assert resp.data == {"echo": {"k": 123, "items": ["a", "b"]}}

            err = client.ext_request("ext.nope", {"x": 1})
            assert err.ok is False
            assert err.error_code == "UNKNOWN_CHANNEL"
            assert "ext.nope" in (err.error or "")

            # 2. on_ext_event targeted & wildcard callbacks
            targeted: list[ExtEvent] = []
            wildcard: list[ExtEvent] = []
            ev_done = threading.Event()

            @client.on_ext_event("ext.delta")
            def _on_delta(ev: ExtEvent) -> None:
                targeted.append(ev)

            @client.on_ext_event(None)
            def _on_any(ev: ExtEvent) -> None:
                wildcard.append(ev)
                if len(wildcard) >= 2:
                    ev_done.set()

            daemon.broadcast(
                {
                    "type": "ext_event",
                    "channel": "ext.delta",
                    "rev": 10,
                    "payload": msgpack.packb({"seq": 10}, use_bin_type=True),
                }
            )
            daemon.broadcast(
                {
                    "type": "ext_event",
                    "channel": "ext.other",
                    "rev": 11,
                    "payload": msgpack.packb({"seq": 11}, use_bin_type=True),
                }
            )
            assert ev_done.wait(2.0)
            assert len(targeted) == 1 and targeted[0].rev == 10 and targeted[0].data == {"seq": 10}
            assert len(wildcard) == 2

            # 3. on_reconnect hook can safely invoke ext_request() without deadlocking reader thread!
            reconn_done = threading.Event()
            reconn_results: list[Any] = []

            @client.on_reconnect
            def _on_reconn() -> None:
                r = client.ext_request("ext.resub", {"again": True}, timeout=2.0)
                reconn_results.append(r)
                reconn_done.set()

            daemon.stop()
            time.sleep(0.05)
            daemon.start()
            assert reconn_done.wait(4.0), "on_reconnect callback did not fire after restart"
            assert len(reconn_results) == 1
            assert reconn_results[0].ok is True
            assert reconn_results[0].data == {"resubscribed": True}
    finally:
        daemon.stop()
