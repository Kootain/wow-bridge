"""Integration tests for asynchronous `AsyncWowBridgeClient` under asyncio."""

from __future__ import annotations

import asyncio
from pathlib import Path

import pytest

from mock_daemon import MockDaemon
from wow_bridge import AsyncWowBridgeClient, ResponseStatus, minipack
from wow_bridge.ipc import write_ipc_frame_sync


@pytest.mark.asyncio
async def test_async_client_full_parity(tmp_path: Path) -> None:
    disc = tmp_path / "daemon.json"
    daemon = MockDaemon(disc)

    def handle_query(conn, req):
        req_id = req["client_req_id"]
        write_ipc_frame_sync(
            conn,
            {
                "type": "query_result",
                "client_req_id": req_id,
                "results": [
                    {
                        "ns": "wow.ah",
                        "method": "ping_ah",
                        "status": "ok",
                        "codec": "minipack",
                        "payload": minipack.encode({"open": True}),
                        "error": None,
                    }
                ],
                "rtt_ms": 12.0,
                "retries": 0,
            },
        )

    def handle_call(conn, req):
        req_id = req["client_req_id"]
        if req["streaming"]:
            write_ipc_frame_sync(
                conn,
                {
                    "type": "call_stream_chunk",
                    "client_req_id": req_id,
                    "batch_seq": 0,
                    "is_final": True,
                    "codec": "minipack",
                    "payload": minipack.encode({"rows": [1, 2, 3]}),
                },
            )
            return
        write_ipc_frame_sync(
            conn,
            {
                "type": "call_result",
                "client_req_id": req_id,
                "status": "ok",
                "codec": "minipack",
                "payload": minipack.encode({"updated": True}),
                "error": None,
                "rtt_ms": 20.0,
            },
        )

    daemon.query_handler = handle_query
    daemon.call_handler = handle_call
    daemon.start()

    try:
        async with AsyncWowBridgeClient(discovery_path=disc, client_name="test-async") as client:
            assert await client.ping() < 500.0
            ah = client.app("wow.ah")

            # Async wait_state
            async def push_later():
                await asyncio.sleep(0.05)
                daemon.broadcast(
                    {
                        "type": "state_frame",
                        "fast_seq": 3,
                        "captured_at_ns": 123,
                        "chat_open": False,
                        "cmd_box_open": False,
                        "slots": [
                            {
                                "ns": "wow.ah",
                                "name": "ah_state",
                                "ns_id": 1,
                                "slot_id": 1,
                                "codec": "minipack",
                                "payload": minipack.encode({"open": True}),
                            }
                        ],
                    }
                )

            asyncio.create_task(push_later())
            st = await ah.wait_state("ah_state", lambda v: v["open"] is True, timeout=2.0)
            assert st == {"open": True}

            # Async streams iterator
            async def consume_one_stream():
                async for msg in ah.streams("commodity.delta"):
                    return msg

            stream_task = asyncio.create_task(consume_one_stream())
            await asyncio.sleep(0.03)
            daemon.broadcast(
                {
                    "type": "stream",
                    "ns": "wow.ah",
                    "name": "commodity.delta",
                    "ns_id": 1,
                    "topic_id": 5,
                    "mode": "ordered",
                    "seq": 9,
                    "chunk_count": 1,
                    "received_at_ns": 999,
                    "codec": "raw",
                    "payload": b"\xde\xad\xbe\xef",
                }
            )
            sm = await asyncio.wait_for(stream_task, timeout=2.0)
            assert sm.raw == b"\xde\xad\xbe\xef" and sm.data == b"\xde\xad\xbe\xef"

            # Async query, call & call_stream
            qr = await ah.query("ping_ah")
            assert qr.status == ResponseStatus.OK and qr.data == {"open": True}

            cr = await ah.call("set_strategy", {"floor": 700})
            assert cr.ok and cr.data == {"updated": True}

            batches = [b async for b in ah.call_stream("dump_all")]
            assert len(batches) == 1 and batches[0].data == {"rows": [1, 2, 3]}

            # Async physical press_key
            pk = await client.press_key("q", modifiers=["alt"], hold_ms=40, ttl_ms=300)
            assert pk.ok and pk.status == ResponseStatus.OK
            assert daemon.received_keys[-1]["key"] == "q"
            assert daemon.received_keys[-1]["modifiers"] == ["alt"]

            bad_mod = await client.press_key("q", modifiers=["cmd"])
            assert bad_mod.status == ResponseStatus.BAD_PARAMS
    finally:
        daemon.stop()


@pytest.mark.asyncio
async def test_async_client_ext_request_events_reconnect_and_deferred_replay(tmp_path: Path) -> None:
    import msgpack
    from wow_bridge import ExtEvent

    disc = tmp_path / "daemon_async_ext.json"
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
        async with AsyncWowBridgeClient(
            discovery_path=disc,
            client_name="async-ext-test",
            include_state=False,
            include_events=False,
            include_streams=False,
            include_glyph=False,
            include_status=True,
        ) as client:
            assert daemon.received_hellos[-1].get("defer_initial_replay") is True

            # 1. Async ext_request success & error
            resp = await client.ext_request("ext.echo", {"n": 42})
            assert resp.ok is True and resp.data == {"echo": {"n": 42}}

            err = await client.ext_request("ext.unknown")
            assert err.ok is False and err.error_code == "UNKNOWN_CHANNEL"

            # 2. Async ext_events iterator & on_ext_event callback
            cb_events: list[ExtEvent] = []

            @client.on_ext_event("ext.stream")
            def _on_ev(ev: ExtEvent) -> None:
                cb_events.append(ev)

            async def _consume_one() -> ExtEvent:
                async for ev in client.ext_events("ext.stream"):
                    return ev
                raise AssertionError("unreachable")

            iter_task = asyncio.create_task(_consume_one())
            await asyncio.sleep(0.03)
            daemon.broadcast(
                {
                    "type": "ext_event",
                    "channel": "ext.stream",
                    "rev": 5,
                    "payload": msgpack.packb({"v": "ok"}, use_bin_type=True),
                }
            )
            ev = await asyncio.wait_for(iter_task, timeout=2.0)
            assert ev.channel == "ext.stream" and ev.rev == 5 and ev.data == {"v": "ok"}
            assert len(cb_events) == 1 and cb_events[0].rev == 5

            # 3. Async on_reconnect can await ext_request without deadlocking reader task!
            reconn_ev = asyncio.Event()
            reconn_resp_holder: list[object] = []

            @client.on_reconnect
            async def _on_reconn() -> None:
                r = await client.ext_request("ext.echo", {"reconnected": True}, timeout=2.0)
                reconn_resp_holder.append(r)
                reconn_ev.set()

            daemon.stop()
            await asyncio.sleep(0.05)
            daemon.start()
            await asyncio.wait_for(reconn_ev.wait(), timeout=4.0)
            assert len(reconn_resp_holder) == 1
            assert getattr(reconn_resp_holder[0], "ok") is True
            assert getattr(reconn_resp_holder[0], "data") == {"echo": {"reconnected": True}}
    finally:
        daemon.stop()
