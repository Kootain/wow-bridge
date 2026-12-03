from __future__ import annotations

import pytest
from helpers import FakeExtBridgeClient
from wow_bridge.types import ResponseStatus

from wow_domains import DomainCallError
from wow_domains.auction import AuctionDomain, MarketDumpItem, MarketDumpRawRow, PriceTier, ScheduledDumpFailure


NS = "domain.auction"
OWNER = "agent-1"


@pytest.fixture
def auction():
    client = FakeExtBridgeClient(namespaces=["domain.core", NS])
    client.set_hub(loaded_domains=["auction"], active_caps=["auction.read"])
    return client, AuctionDomain(client).read


def test_dump_schedule_uses_read_calls(auction):
    client, read = auction
    client.mock_call(NS, "dump.schedule.start", {"enabled": True, "interval_seconds": 930})
    client.mock_query(NS, "dump.schedule.status", {"enabled": True})
    client.mock_call(NS, "dump.schedule.stop", {"enabled": False})

    assert read.dump_schedule_start(OWNER, mode="raw")["interval_seconds"] == 930
    assert read.dump_schedule_status(OWNER)["enabled"] is True
    assert read.dump_schedule_stop(OWNER)["enabled"] is False
    assert [(name, params) for _, name, params, _ in client.recorded_calls] == [
        ("dump.schedule.start", {"owner": OWNER, "mode": "raw"}),
        ("dump.schedule.stop", {"owner": OWNER}),
    ]
    assert client.recorded_queries[-1] == (NS, "dump.schedule.status", {"owner": OWNER})

    client.mock_call(NS, "dump.schedule.start", {"error": "schedule_owner_mismatch"}, status=ResponseStatus.BUSY)
    with pytest.raises(DomainCallError, match="schedule_owner_mismatch"):
        read.dump_schedule_start(OWNER)


def push(client, kind, sequence, *, run_id="run-1", owner=OWNER, **fields):
    client.emit_stream(NS, "dump.scheduled", {
        "run_id": run_id, "owner": owner, "sequence": sequence, "kind": kind, **fields,
    })


def start(client, *, mode="aggregate", run_id="run-1", owner=OWNER):
    push(client, "start", 0, run_id=run_id, owner=owner, mode=mode, realm="Illidan",
         character="Tester", market_house="neutral")


def finish(client, sequence, *, item_count=1, run_id="run-1", owner=OWNER):
    push(client, "finish", sequence, run_id=run_id, owner=owner, summary={
        "item_count": item_count, "raw_count": 6, "elapsed_ms": 2000, "replicated_at": 42,
    })


def test_ordered_dump_delivers_metadata_and_existing_row_types(auction):
    client, read = auction
    received, failures = [], []
    read.on_scheduled_dump(received.append, owner=OWNER, on_error=failures.append)
    start(client, owner="another-agent", run_id="unrelated")
    push(client, "rows", 1, owner="another-agent", run_id="unrelated", rows=[])
    finish(client, 2, item_count=0, owner="another-agent", run_id="unrelated")

    start(client)
    push(client, "rows", 1, rows=[[12, 300, 2, 1, [[300, 2]]]])
    assert not received
    finish(client, 2)
    finish(client, 2)  # A duplicate terminal frame must not deliver the same dump again.
    assert len(received) == 1 and not failures
    result = received[0]
    assert (result.run_id, result.owner, result.realm, result.character, result.market_house) == (
        "run-1", OWNER, "Illidan", "Tester", "neutral",
    )
    assert result.dump.rows == (MarketDumpItem(12, 300, 2, 1, (PriceTier(300, 2),)),)
    assert result.dump.raw_count == 6 and result.dump.replicated_at == 42

    start(client, run_id="run-2", mode="raw")
    push(client, "rows", 1, run_id="run-2", rows=[[21, 4, 300, 5, 1, "Trader", "Trader-Realm"]])
    finish(client, 2, run_id="run-2")
    assert received[-1].dump.rows == (MarketDumpRawRow(21, 4, 300, 5, 1, "Trader", "Trader-Realm"),)


def test_missing_batches_and_mismatched_counts_never_deliver_partial_dump(auction):
    client, read = auction
    received, failures = [], []
    read.on_scheduled_dump(received.append, on_error=failures.append)

    start(client)
    push(client, "rows", 2, rows=[[12, 300, 2, 1, {}]])
    finish(client, 3)
    assert not received and failures == [ScheduledDumpFailure("run-1", OWNER, "missing scheduled dump batch 1 (received 2)")]

    start(client, run_id="run-2")
    push(client, "rows", 1, run_id="run-2", rows=[[12, 300, 2, 1, {}]])
    finish(client, 2, run_id="run-2", item_count=2)
    assert not received and "item_count" in failures[-1].error

    start(client, run_id="run-3")
    start(client, run_id="run-4")
    assert failures[-1] == ScheduledDumpFailure("run-3", OWNER, "missing scheduled dump finish before next run")
    finish(client, 1, run_id="run-4", item_count=0)
    assert [entry.run_id for entry in received] == ["run-4"]

    push(client, "error", 0, run_id="run-5", error="REJECTED:auction_request")
    assert failures[-1] == ScheduledDumpFailure("run-5", OWNER, "REJECTED:auction_request")


def test_scheduled_aggregate_delivers_weighted_prices_and_depth_independently_of_tiers(auction):
    client, read = auction
    received, failures = [], []
    read.on_scheduled_dump(received.append, on_error=failures.append)

    start(client)
    push(client, "rows", 1, rows=[[12, 300, 20, 4, [[300, 2]], 304, 500, 2, [[303, 7]]]])
    finish(client, 2)
    assert not failures
    assert received[0].dump.rows == (MarketDumpItem(
        12, 300, 20, 4, (PriceTier(300, 2),), p25_price=304, median_price=500,
        l1_qty=2, depth_q25=(PriceTier(303, 7),),
    ),)

    start(client, run_id="partial")
    push(client, "rows", 1, run_id="partial", rows=[[12, 300, 20, 4, {}, 304, 500, 2, [[303]]]])
    finish(client, 2, run_id="partial")
    assert len(received) == 1 and len(failures) == 1 and failures[0].run_id == "partial"
