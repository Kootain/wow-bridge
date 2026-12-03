from __future__ import annotations

from base64 import urlsafe_b64encode
from typing import Any

import pytest
from helpers import FakeAppHandle, FakeExtBridgeClient
from wow_bridge import minipack
from wow_bridge.types import CallError, CallResponse, CodecKind, ResponseStatus, StreamBatch

from wow_domains import CapabilityNotActiveError, ChannelDisabledError, DomainCallError
from wow_domains.auction import (
    AuctionDomain,
    AuctionOutbidEvent,
    AuctionSoldEvent,
    AuctionStatusState,
    BidAuction,
    BookDepth,
    CommodityLevel,
    ItemKey,
    MarketDumpItem,
    MarketDumpRawRow,
    PriceTier,
    TradeUncertainError,
    WatchItemSpec,
)


NS = "domain.auction"


class AuctionApp(FakeAppHandle):
    def __init__(self, client: FakeExtBridgeClient) -> None:
        super().__init__(client, NS)
        self.responses: dict[str, list[StreamBatch] | CallError] = {}
        self.requests: list[tuple[str, Any]] = []

    def call_stream(self, method: str, params: Any, **_: Any):
        assert self._client._interactive_refs > 0
        self.requests.append((method, params))
        if method == "trade.prepare" and method not in self.responses:
            raise CallError(ResponseStatus.NO_HANDLER, "unknown stream call")
        response = self.responses[method]
        if isinstance(response, CallError):
            raise response
        yield from response


def batch(seq: int, data: Any, *, final: bool = False) -> StreamBatch:
    return StreamBatch(seq, final, CodecKind.MINIPACK, b"", data)


@pytest.fixture
def auction():
    client = FakeExtBridgeClient(namespaces=["domain.core", NS], include_events=False)
    client.set_hub(loaded_domains=["auction"], active_caps=["auction.read", "auction.trade"])
    app = AuctionApp(client)
    client._apps[NS] = app
    return client, app, AuctionDomain(client).read


def test_status_maps_daemon_snapshot_and_deltas(auction):
    client, _, read = auction
    assert read.status is None
    client.set_state(NS, "status", {"open": True})
    assert read.status == AuctionStatusState(open=True)
    client.set_state(NS, "status", {
        "open": True, "busy": True, "owned_count": 6, "implemented": True, "watching": True,
        "watch_paused": True, "replicate_ready": True, "watch_cycle_len": 11, "watch_cursor": 3,
        "watch_round": 5, "busy_op": 2,
    })
    assert read.status == AuctionStatusState(
        open=True, busy=True, owned_count=6, implemented=True, watching=True,
        watch_paused=True, replicate_ready=True, watch_cycle_len=11, watch_cursor=3,
        watch_round=5, busy_op=2,
    )
    client.set_state(NS, "status", {
        "open": True, "busy": True, "owned_count": 6, "replicate_cd_sec": 850,
        "busy_op": 1, "dump_phase": 3, "dump_processed": 1200, "dump_total": 462285,
    })
    status = read.status
    assert (status.dump_phase, status.dump_processed, status.dump_total) == (3, 1200, 462285)
    client.set_state(NS, "status", {"busy_op": 1, "dump_phase": 4, "dump_processed": 2, "dump_total": 2})
    assert read.status == AuctionStatusState(busy_op=1, dump_phase=4, dump_processed=2, dump_total=2)


@pytest.mark.parametrize(
    ("wire", "expected"),
    [
        ({"open": True}, None),
        ({"open": True, "market_house": "unknown"}, "unknown"),
        ({"open": True, "market_house": "alliance"}, "alliance"),
        ({"open": True, "market_house": "horde"}, "horde"),
        ({"open": True, "market_house": "neutral"}, "neutral"),
        ({"open": True, "market_house": "invalid"}, "unknown"),
        ({"open": False, "market_house": "horde"}, "unknown"),
    ],
)
def test_current_market_house_state(wire, expected):
    assert AuctionStatusState.from_wire(wire).market_house == expected


def test_status_session_distinguishes_legacy_state_from_closure(auction):
    client, _, read = auction
    client.set_state(NS, "status", {"open": True, "market_house": "horde"})
    assert read.status.auction_session is None
    client.set_state(NS, "status", {"open": True, "market_house": "horde", "auction_session": 41})
    assert read.status.auction_session == 41
    client.set_state(NS, "status", {"open": False, "market_house": "unknown", "auction_session": 0})
    assert read.status.auction_session == 0
    client.set_state(NS, "status", {"open": True, "market_house": "neutral", "auction_session": 42})
    assert read.status.auction_session == 42


def test_dump_schedule_uses_passive_auction_status(auction):
    client, _, read = auction
    client.set_state(NS, "status", {"open": False, "implemented": True})
    assert read.status.dump_schedule is None

    disabled = {"enabled": False, "mode": "aggregate", "running": False,
                "finishing_in_flight": False, "interval_seconds": 930, "revision": 10}
    client.set_state(NS, "status", {"open": False, "implemented": True, "dump_schedule": disabled})
    assert read.status.dump_schedule == disabled

    enabled = {**disabled, "enabled": True, "owner": "collector-1", "revision": 11, "next_due_at": 1800000000}
    client.set_state(NS, "status", {"open": True, "implemented": True, "dump_schedule": enabled})
    assert read.status.dump_schedule == enabled
    assert not client.recorded_queries
    assert not client.session_ops


def test_one_shot_queries_decode_final_and_paged_rows(auction):
    _, app, read = auction
    app.responses["scan.commodity"] = [batch(0, [21, 500, 5, [[300, 5]]], final=True)]
    quote = read.scan_commodity(21)
    assert quote.lowest_unit_price == 300
    assert quote.tiers == (PriceTier(300, 5),)
    assert quote.levels == () and quote.details_complete is None
    app.responses["scan.commodity"] = [batch(0, [21, 500, 0, {}], final=True)]
    assert read.scan_commodity(21).lowest_unit_price is None

    app.responses["scan.item"] = [
        batch(0, {"listings": [{
            "auction_id": 1, "bonus_ids": [55], "time_left_seconds": 900, "server_ts": 500,
            "owner_name": "Trader-Realm", "owners": ["Trader-Realm", "Another-Realm"],
            "total_owners": 2, "bonus_sig": "21:1:0:55", "min_bid": 75,
        }]}),
        batch(1, {"listings": [{"auction_id": 2, "bonus_ids": {}}]}),
        batch(2, {"total_rows": 2}, final=True),
    ]
    listings = read.scan_item(21, item_level=20, battle_pet_species_id=2, max_results=80)
    assert [(row.auction_id, row.bonus_ids, row.time_left_seconds) for row in listings] == [
        (1, (55,), 900), (2, (), None),
    ]
    listing = listings[0]
    assert listing.owner_name == "Trader-Realm"
    assert listing.owners == ("Trader-Realm", "Another-Realm") and listing.total_owners == 2
    assert listing.bonus_sig == "21:1:0:55" and listing.min_bid == 75
    assert listing.expires_at == 1400 and listings[1].expires_at is None
    assert app.requests[-1][1] == {
        "item_id": 21, "item_level": 20, "item_suffix": 0, "battle_pet_species_id": 2, "max_results": 80,
    }

    app.responses["scan.browse"] = [
        batch(0, {"page": 1, "results": [{"item_key": {"item_id": 21, "item_suffix": 2}, "min_price": 30}]}),
        batch(1, {"page": 2, "results": {}}),
        batch(2, {"total_rows": 1}, final=True),
    ]
    browsed = read.scan_browse("ore", filters=[2], category={"class_id": 7})
    assert (browsed[0].item_key, browsed[0].min_price) == (ItemKey(21, item_suffix=2), 30)
    assert app.requests[-1][1]["category"] == {"class_id": 7}


def test_browse_full_export_requires_native_completion(auction):
    _, app, read = auction
    rows = [
        batch(0, {"page": 1, "results": [{"item_key": {"item_id": 21}, "min_price": 30, "total_qty": 2}]}),
        batch(1, {"page": 2, "results": [{"item_key": {"item_id": 22}, "min_price": 40, "total_qty": 6}]}),
    ]
    app.responses["scan.browse"] = [*rows, batch(2, {"total_rows": 2, "complete": True}, final=True)]
    browsed = read.scan_browse(max_pages=None)
    assert [(row.item_key.item_id, row.min_price, row.total_qty) for row in browsed] == [(21, 30, 2), (22, 40, 6)]
    assert app.requests[-1] == ("scan.browse", {"search_text": "", "max_pages": 0})

    for summary in ({"total_rows": 2, "complete": False}, {"total_rows": 2}):
        app.responses["scan.browse"] = [*rows, batch(2, summary, final=True)]
        with pytest.raises(DomainCallError, match="incomplete list") as exc:
            read.scan_browse(max_pages=None)
        assert exc.value.status is ResponseStatus.UNREADABLE
        assert read.scan_browse(max_pages=2) == browsed

    with pytest.raises(ValueError, match="positive or None"):
        read.scan_browse(max_pages=0)


def test_commodity_details_preserve_native_levels_and_validate_count(auction):
    _, app, read = auction
    first = [300, 2, 8, 1, ["Trader-Realm"], 0]
    second = [300, 3, 9, 4, {}, 86401]
    app.responses["scan.commodity"] = [
        batch(0, {"levels": [first]}),
        batch(1, {"levels": [second]}),
        batch(2, [21, 500, 5, [[300, 5]], 2, False], final=True),
    ]
    quote = read.scan_commodity(21, max_tiers=1)
    assert app.requests[-1][1]["include_details"] is True
    assert quote.tiers == (PriceTier(300, 5),)
    assert quote.levels == (
        CommodityLevel(300, 2, 8, 1, ("Trader-Realm",), 0),
        CommodityLevel(300, 3, 9, 4),
    )
    assert quote.details_complete is False
    assert quote.levels[0].expires_at(quote.server_ts) == 500
    assert quote.levels[1].expires_at(quote.server_ts) is None

    app.responses["scan.commodity"] = [batch(0, [21, 500, 0, {}, 0, True], final=True)]
    assert read.scan_commodity(21).details_complete is True
    app.responses["scan.commodity"] = [batch(0, [21, 500, 0, {}], final=True)]
    assert read.scan_commodity(21, include_details=False).details_complete is None
    assert app.requests[-1][1]["include_details"] is False

    app.responses["scan.commodity"] = [
        batch(0, {"levels": [first]}),
        batch(1, [21, 500, 5, [[300, 5]], 2, True], final=True),
    ]
    with pytest.raises(DomainCallError, match="final detail_count"):
        read.scan_commodity(21)


def test_owned_and_bid_lists_accept_cached_and_empty_payloads(auction):
    _, app, read = auction
    row = [1, 21, 2, 30, 0, 3, 1, {"item_id": 21, "item_level": 71}, 5000]
    app.responses["owned.list"] = [batch(0, {"auctions": [row]}), batch(1, {"total_rows": 1}, final=True)]
    owned = read.owned_list(refresh=False)
    assert (owned[0].item_key, owned[0].time_left_seconds) == (ItemKey(21, item_level=71), 5000)
    assert app.requests[-1] == ("owned.list", {"refresh": False})

    app.responses["bids.list"] = [batch(0, {"auctions": [row[:7]]}), batch(1, {"total_rows": 1}, final=True)]
    assert read.bids_list() == [BidAuction(1, 21, 2, 30, 0, 3, 1)]
    app.responses["bids.list"] = [batch(0, {"total_rows": 0}, final=True)]
    assert read.bids_list() == []


def test_dump_modes_and_transport_loss(auction):
    client, app, read = auction
    summary = {"raw_count": 41, "item_count": 1, "replicated_at": 600, "elapsed_ms": 42}
    app.responses["dump.market"] = [batch(0, [[21, 300, 5, 2, {}]]), batch(1, summary, final=True)]
    aggregate = read.dump_market(top_levels=0)
    assert aggregate.rows == (MarketDumpItem(21, 300, 5, 2),)
    assert aggregate.raw_count == 41

    app.responses["dump.market"] = [batch(0, [[21, 4, 300, 5, 1]]), batch(1, summary, final=True)]
    raw = read.dump_market(mode="raw", item_ids=[21], batch_size=12)
    assert raw.rows == (MarketDumpRawRow(21, 4, 300, 5, 1),)
    assert app.requests[-1][1]["item_ids"] == [21]
    assert app.requests[-1][1]["include_details"] is True

    app.responses["dump.market"] = [batch(0, [[21, 4, 300, 5, 1, "Trader", "Trader-Realm"]]), batch(1, summary, final=True)]
    assert read.dump_market(mode="raw").rows == (MarketDumpRawRow(21, 4, 300, 5, 1, "Trader", "Trader-Realm"),)
    app.responses["dump.market"] = [batch(0, [[21, 4, 300, 5, 1, "", ""]]), batch(1, summary, final=True)]
    assert read.dump_market(mode="raw", include_details=False).rows == (MarketDumpRawRow(21, 4, 300, 5, 1),)
    assert app.requests[-1][1]["include_details"] is False

    app.responses["dump.market"] = [batch(1, summary, final=True)]
    with pytest.raises(DomainCallError, match="missing batch 0"):
        read.dump_market()
    app.responses["dump.market"] = [batch(0, summary, final=True)]
    with pytest.raises(DomainCallError, match="final item_count"):
        read.dump_market()
    app.responses["dump.market"] = []
    with pytest.raises(DomainCallError, match="missing final batch"):
        read.dump_market()

    app.responses["dump.market"] = CallError(ResponseStatus.FAILED, "REJECTED:replicate_cooldown:82")
    with pytest.raises(DomainCallError, match="replicate_cooldown:82") as err:
        read.dump_market()
    assert err.value.status is ResponseStatus.REJECTED
    assert client.session_ops == ["acquire_interactive", "release_interactive"] * len(app.requests)
    assert client._interactive_refs == 0 and client.control_actions == []


def test_watch_control_and_typed_notifications(auction):
    client, _, read = auction
    spec = WatchItemSpec(21, 2)
    client.mock_call(NS, "watch.start", {
        "started": True, "item_count": 1, "cycle_len": 2, "est_cycle_sec": 2.1, "schedule_preview": [21, 21],
    })
    assert read.watch_start([spec]).schedule_preview == (21, 21)
    assert client.recorded_calls[-1][2]["items"] == [[21, 2, 0, 20, 0, 0, 0]]
    assert client.recorded_calls[-1][2]["include_details"] is True
    client.mock_query(NS, "watch.status", {
        "watching": True, "items": [{"item_id": 21, "weight": 2}], "include_details": True,
    })
    assert read.watch_status().items == (spec,)
    assert read.watch_status().include_details is True
    client.mock_call(NS, "watch.stop", {"stopped": True})
    read.watch_stop()

    depth, sales, outbids, lifecycle = [], [], [], []
    read.on_book_depth(depth.append)
    read.on_sold(sales.append)
    read.on_outbid(outbids.append)
    read.on_lifecycle(lifecycle.append)
    client.emit_stream(NS, "book.depth", [21, 0, 1000, 3, 6, True, [[900, 6]]])
    client.emit_stream(NS, "book.depth", [22, 1, 1000, 3, 1, False, [[8, 900, 600, 1, 3, 75]]])
    client.emit_stream(NS, "book.depth", [21, 0, 1000, 3, 6, True, [[900, 6]], [
        [900, 2, 8, 1, ["Trader-Realm"], 60], [900, 4, 9, 0, {}],
    ]])
    client.emit_stream(NS, "book.depth", [22, 1, 1000, 3, 1, True, [[8, 900, 600, 1, 3, 75]], [{
        "owner_name": "Trader-Realm", "owners": ["Trader-Realm"], "total_owners": 1,
        "time_left_seconds": 15, "min_bid": 550, "bonus_sig": "22:0:0:12",
    }]])
    client.emit_domain_event("auction.sold", "read", {"item_name": "Ore", "item_id": 21}, seq=8, lost=2)
    client.emit_domain_event("auction.sold", "read", {"item_name": "Ore", "auction_id": 999}, seq=9)
    client.emit_domain_event("auction.outbid", "read", {"item_name": "Bow"})
    client.emit_domain_event("auction.lifecycle", "read", {"kind": "watch_paused", "reason": "busy"})
    assert depth[0].tiers == (PriceTier(900, 6),)
    assert depth[0].levels == ()
    assert (depth[0].market_house, depth[0].auction_session) == (None, None)
    assert depth[1].listings[0].auction_id == 8
    assert depth[1].listings[0].server_ts is None
    assert depth[2].tiers == depth[0].tiers
    assert depth[2].levels[0].expires_at(depth[2].server_ts) == 1060
    assert depth[2].levels[1].qty == 4
    assert depth[3].listings[0].owner_name == "Trader-Realm"
    assert depth[3].listings[0].expires_at == 1015
    assert depth[3].listings[0].bonus_sig == "22:0:0:12"
    assert sales == [AuctionSoldEvent("Ore", item_id=21, seq=8, lost=2), AuctionSoldEvent("Ore", auction_id=999, seq=9)]
    assert outbids == [AuctionOutbidEvent("Bow", seq=1)]
    assert lifecycle[0].reason == "busy"
    requests = [(channel, body) for channel, body in client.recorded_ext_requests if "method" in body]
    assert [(channel, body["method"]) for channel, body in requests] == [
        ("domain.action", "watch.start"), ("domain.get", "watch.status"),
        ("domain.get", "watch.status"), ("domain.action", "watch.stop"),
    ]
    assert all(body["auto_interactive"] for _, body in requests)
    assert all(body["cache_policy"] == "refresh" for channel, body in requests if channel == "domain.get")


def test_book_depth_keeps_request_scope_after_status_changes(auction):
    client, _, read = auction
    depth = []
    read.on_book_depth(depth.append)
    client.set_state(NS, "status", {"open": True, "market_house": "neutral", "auction_session": 42})
    client.emit_stream(NS, "book.depth", [21, 0, 1000, 3, 6, True, [[900, 6]], [
        [900, 6, 8, 1, ["Trader-Realm"], 60],
    ], ["horde", 41]])
    client.emit_stream(NS, "book.depth", [22, 1, 1001, 4, 1, True, [[8, 900, 600, 1, 3, 75]], {}, ["neutral", 42]])

    assert [(frame.market_house, frame.auction_session) for frame in depth] == [("horde", 41), ("neutral", 42)]
    assert depth[0].levels[0].owners == ("Trader-Realm",)
    assert depth[1].listings[0].auction_id == 8
    assert depth[1].listings[0].server_ts is None


@pytest.mark.parametrize("scope", [["invalid", 41], ["horde", 0], ["horde", True], ["horde"], {}])
def test_malformed_book_depth_scope_fails_to_decode(scope):
    with pytest.raises(ValueError):
        BookDepth.from_wire([21, 0, 1000, 3, 6, True, [[900, 6]], {}, scope])


def test_max_watch_manifest_fits_multipart_uplink(auction):
    client, _, read = auction
    largest = 2**31 - 1
    specs = [
        WatchItemSpec(largest - offset, 5, "item", 100, largest, -2**31, largest)
        for offset in range(64)
    ]
    client.mock_call(NS, "watch.start", {
        "started": True, "item_count": 64, "cycle_len": 320, "est_cycle_sec": 336,
        "schedule_preview": [],
    })
    read.watch_start(specs, interval_ms=largest, heartbeat_ms=largest, diff_only=True)
    _, _, params, options = client.recorded_calls[-1]
    encoded = urlsafe_b64encode(minipack.encode(params)).rstrip(b"=")
    max_chunk = 250 - len("/wb9 m 65535 99/99 domain.auction:watch.start 0  #0000")
    assert len(encoded) <= 15 * max_chunk
    assert options["idle_timeout"] == 30.0


def test_state_only_subscription_and_inactive_gate(auction, monkeypatch):
    client, _, read = auction
    client._sub_cfg["include_streams"] = False
    monkeypatch.setattr(read._adapter, "_include_events", False)
    client.set_state(NS, "status", {"open": True})
    assert read.status.open
    with pytest.raises(ChannelDisabledError):
        read.on_sold(lambda _: None)
    with pytest.raises(ChannelDisabledError):
        read.on_book_depth(lambda _: None)
    client.set_hub(loaded_domains=["auction"], active_caps=[])
    with pytest.raises(CapabilityNotActiveError):
        read.scan_commodity(21)
    client._sub_cfg["include_streams"] = True
    read.on_book_depth(lambda _: None)


@pytest.mark.parametrize(("prepared_quote", "allow_hardware_click"), [
    (True, False), (True, True), (False, False), (False, True),
])
def test_trade_commodity_quote_confirmation_and_early_settlement(auction, prepared_quote, allow_hardware_click):
    client, app, _ = auction
    trade = AuctionDomain(client).trade
    quote = [
        batch(0, {"quote_token": "q1", "unit_price": 300, "total_price": 600}, final=True),
    ]
    app.responses["buy.commodity.quote"] = [batch(0, {"ready_for_click": True}, final=True)] if prepared_quote else quote

    def start(params, _kwargs):
        assert params == {"order_id": "order-1"}
        assert client._interactive_refs > 0
        app.responses["buy.commodity.quote"] = quote
        return CallResponse(ResponseStatus.OK, CodecKind.MINIPACK, b"", {"started": True})

    def confirm(params, _kwargs):
        assert params == {"quote_token": "q1", "order_id": "order-1"}
        assert client._interactive_refs > 0
        client.emit_domain_event("auction.trade_settled", "trade", {
            "order_id": "unrelated", "op": "buy.commodity", "ok": False,
        })
        client.emit_domain_event("auction.trade_settled", "trade", {
            "order_id": "order-1", "op": "buy.commodity", "ok": True, "item_id": 21, "total_price": 600,
        }, seq=8, lost=1)
        return CallResponse(ResponseStatus.OK, CodecKind.MINIPACK, b"", {
            "submitted": True, "op": "buy.commodity", "order_id": "order-1",
        })

    client._call_handlers[(NS, "buy.commodity.start")] = start
    client._call_handlers[(NS, "buy.commodity.confirm")] = confirm
    receipt = trade.buy_commodity(
        21, 2, 350, max_total_price=700, order_id="order-1", allow_hardware_click=allow_hardware_click,
    )
    assert receipt.ok and receipt.submitted and receipt.total_price == 600
    assert receipt.settled is not None and receipt.settled.seq == 8 and receipt.settled.lost == 1
    quote_request = {
        "order_id": "order-1", "item_id": 21, "qty": 2, "max_unit_price": 350, "max_total_price": 700,
    }
    assert app.requests == [("buy.commodity.quote", {**quote_request, "prepare_hardware": True})] + (
        [("buy.commodity.quote", quote_request)] if prepared_quote else []
    )
    assert trade._pending == {}
    assert client.session_ops == ["acquire_interactive", "release_interactive"]
    calls = [body for channel, body in client.recorded_ext_requests if channel == "domain.action"]
    expected = ["buy.commodity.start", "buy.commodity.confirm"] if prepared_quote else ["buy.commodity.confirm"]
    assert [call["method"] for call in calls] == expected
    assert all(call["allow_hardware_click"] is allow_hardware_click for call in calls)


@pytest.mark.parametrize("kind", ["item", "commodity"])
def test_trade_post_confirmation_and_replayed_embedded_settlement(auction, kind):
    client, _, _ = auction
    trade = AuctionDomain(client).trade
    op = f"post.{kind}"
    submitted = {"submitted": True, "order_id": "p1", "op": op, "settled": {
        "order_id": "p1", "op": op, "ok": True, "auction_id": 23,
    }}
    client.mock_call(NS, op, {"submitted": False, "needs_confirm": True, "confirm_token": "p", "order_id": "p1"})
    client.mock_call(NS, f"{op}.confirm", submitted)
    method = trade.post_item if kind == "item" else trade.post_commodity
    assert method(0, 1, 21, 2, 30, order_id="p1").auction_id == 23
    assert client.recorded_calls[0][2]["bag"] == 0 and client.recorded_calls[0][2]["slot"] == 1
    assert client.recorded_calls[-1][2] == {"confirm_token": "p", "order_id": "p1"}

    client.mock_call(NS, op, submitted)
    assert method(0, 1, 21, 2, 30, order_id="p1").ok
    assert [row[1] for row in client.recorded_calls] == [op, f"{op}.confirm", op]
    assert len(trade._adapter._callbacks["auction.trade_settled"]) == 1


def test_trade_write_waits_for_auction_slot_and_commits_with_fresh_call(auction):
    client, app, _ = auction
    trade = AuctionDomain(client).trade
    app.responses["trade.prepare"] = [
        batch(0, {"phase": "waiting_for_auction_slot"}),
        batch(1, {"order_id": "cancel-1", "write_token": "write-permit"}, final=True),
    ]
    client.mock_call(NS, "cancel", {"submitted": True, "op": "cancel", "order_id": "cancel-1"})

    result = trade.cancel(7, expected_item_id=21, order_id="cancel-1", wait_settled=False)

    assert result.ok and result.submitted
    params = {"auction_id": 7, "expected_item_id": 21, "order_id": "cancel-1"}
    assert app.requests == [("trade.prepare", {**params, "op": "cancel"})]
    assert [(method, sent) for _, method, sent, _ in client.recorded_calls] == [
        ("cancel", {**params, "write_token": "write-permit"}),
    ]
    assert client.session_ops == ["acquire_interactive", "release_interactive"]


@pytest.mark.parametrize("error", [
    CallError(ResponseStatus.TIMEOUT_UNCERTAIN, "idle timeout"),
    CallError(ResponseStatus.FAILED, "BUSY:auction_query"),
    CallError(ResponseStatus.REJECTED, "reservation unavailable"),
])
def test_trade_prepare_failure_never_submits_a_write(auction, error):
    client, app, _ = auction
    trade = AuctionDomain(client).trade
    app.responses["trade.prepare"] = error

    result = trade.cancel(7, order_id="cancel-1", wait_settled=False)

    assert not result.submitted and not result.is_timeout_uncertain
    assert not client.recorded_calls


def test_trade_prepare_returns_cached_settlement_without_a_second_write(auction):
    client, app, _ = auction
    trade = AuctionDomain(client).trade
    app.responses["trade.prepare"] = [
        batch(0, {"submitted": True, "op": "cancel", "order_id": "cancel-1", "settled": {
            "ok": True, "op": "cancel", "order_id": "cancel-1", "auction_id": 7,
        }}, final=True),
    ]

    result = trade.cancel(7, order_id="cancel-1")

    assert result.ok and result.settled and result.settled.auction_id == 7
    assert not client.recorded_calls


def test_trade_prepare_missing_handler_keeps_legacy_write(auction):
    client, app, _ = auction
    trade = AuctionDomain(client).trade
    app.responses["trade.prepare"] = CallError(ResponseStatus.NO_HANDLER, "unknown stream call")
    client.mock_call(NS, "cancel", {"submitted": True, "op": "cancel", "order_id": "cancel-1"})

    assert trade.cancel(7, order_id="cancel-1", wait_settled=False).submitted
    assert [(method, sent) for _, method, sent, _ in client.recorded_calls] == [
        ("cancel", {"auction_id": 7, "order_id": "cancel-1"}),
    ]


@pytest.mark.parametrize(("kind", "price_key"), [("commodity", "unit_price"), ("item", "buyout")])
def test_trade_posts_by_expected_item_id_when_both_slot_fields_are_none(auction, kind, price_key):
    client, _, _ = auction
    trade = AuctionDomain(client).trade
    method = trade.post_item if kind == "item" else trade.post_commodity
    op = f"post.{kind}"
    order_id = "post-by-id"
    client.mock_call(NS, op, {"submitted": True, "order_id": order_id, "op": op})

    for bag, slot in ((None, 1), (0, None)):
        with pytest.raises(ValueError, match="bag and slot must be supplied together"):
            method(bag, slot, 21, 2, 30, order_id=order_id, wait_settled=False)
    assert not client.recorded_calls

    assert method(None, None, 21, 2, 30, order_id=order_id, wait_settled=False).submitted
    namespace, called, params, _ = client.recorded_calls[0]
    assert (namespace, called) == (NS, op)
    assert params["expected_item_id"] == 21 and params["qty"] == 2 and params[price_key] == 30
    assert "bag" not in params and "slot" not in params


def test_trade_rejection_uncertainty_and_event_channel_gate(auction, monkeypatch):
    client, _, _ = auction
    trade = AuctionDomain(client).trade
    client.mock_call(NS, "buy.item", {"error": "item_mismatch"}, status=ResponseStatus.REJECTED)
    result = trade.buy_item(7, 21, 40, order_id="item-1")
    assert not result.ok and not result.submitted and result.error == "item_mismatch"

    client.mock_call(NS, "cancel", {"submitted": True, "order_id": "c1", "op": "cancel"})
    with pytest.raises(TradeUncertainError, match="settlement was not observed") as err:
        trade.cancel(7, order_id="c1", settle_timeout=0.001)
    assert err.value.order_id == "c1"
    assert err.value.is_timeout_uncertain
    assert trade._pending == {}
    assert [row[1] for row in client.recorded_calls] == ["buy.item", "cancel"]

    monkeypatch.setattr(trade._adapter, "_include_events", False)
    with pytest.raises(ChannelDisabledError):
        trade.cancel(7, order_id="c1")
    assert trade.cancel(7, order_id="c1", wait_settled=False).submitted

    client.mock_call(NS, "cancel", {
        "submitted": True, "op": "cancel", "order_id": "c1", "settled": {
            "order_id": "c1", "op": "cancel", "ok": False, "reason": "TIMEOUT_UNCERTAIN:auction_api",
        },
    })
    with pytest.raises(TradeUncertainError, match="auction_api"):
        trade.cancel(7, order_id="c1", wait_settled=False)


def test_trade_quote_rejection_never_sends_confirmation(auction):
    client, app, _ = auction
    trade = AuctionDomain(client).trade
    app.responses["buy.commodity.quote"] = CallError(ResponseStatus.FAILED, "REJECTED:price_slippage")
    result = trade.buy_commodity(21, 2, 3, order_id="order-1")
    assert result.status is ResponseStatus.REJECTED
    assert result.error == "REJECTED:price_slippage"
    assert client.recorded_calls == []


def test_trade_quote_start_timeout_is_a_pre_submission_failure(auction):
    client, app, _ = auction
    trade = AuctionDomain(client).trade
    app.responses["buy.commodity.quote"] = [batch(0, {"ready_for_click": True}, final=True)]
    client.mock_call(NS, "buy.commodity.start", None, status=ResponseStatus.TIMEOUT_UNCERTAIN, error="idle timeout")
    receipt = trade.buy_commodity(21, 2, 350, order_id="order-1")
    assert not receipt.submitted and receipt.status is ResponseStatus.FAILED
    assert receipt.error == "TIMEOUT:commodity_quote_start"
    assert [method for _, method, _, _ in client.recorded_calls] == ["buy.commodity.start"]
    assert len(app.requests) == 1


def test_trade_commodity_confirmation_timeout_remains_uncertain(auction):
    client, app, _ = auction
    trade = AuctionDomain(client).trade
    app.responses["buy.commodity.quote"] = [
        batch(0, {"quote_token": "q1", "unit_price": 300, "total_price": 600}, final=True),
    ]
    client.mock_call(NS, "buy.commodity.confirm", None, status=ResponseStatus.TIMEOUT_UNCERTAIN, error="idle timeout")
    with pytest.raises(TradeUncertainError, match="idle timeout") as raised:
        trade.buy_commodity(21, 2, 350, order_id="order-1", wait_settled=False)
    assert raised.value.order_id == "order-1"
    assert [method for _, method, _, _ in client.recorded_calls] == ["buy.commodity.confirm"]


@pytest.mark.parametrize(("unit", "total"), [(351, 500), (300, 601)])
def test_trade_quote_validates_both_caps_before_confirming(auction, unit, total):
    client, app, _ = auction
    trade = AuctionDomain(client).trade
    app.responses["buy.commodity.quote"] = [
        batch(0, {"quote_token": "q1", "unit_price": unit, "total_price": total}, final=True),
    ]
    receipt = trade.buy_commodity(21, 2, 350, max_total_price=600, order_id="order-1")
    assert not receipt.submitted and receipt.status is ResponseStatus.REJECTED
    assert receipt.error == "REJECTED:price_slippage"
    assert client.recorded_calls == []


def test_trade_daemon_timeout_never_retries(auction):
    client, _, _ = auction
    trade = AuctionDomain(client).trade
    client.mock_call(NS, "cancel", None, status=ResponseStatus.TIMEOUT_UNCERTAIN, error="idle timeout")
    with pytest.raises(TradeUncertainError, match="idle timeout"):
        trade.cancel(7, order_id="c1", wait_settled=False)
    assert len(client.recorded_calls) == 1


def test_trade_recovers_from_response_timeout_with_matching_settlement(auction):
    client, _, _ = auction
    trade = AuctionDomain(client).trade

    def cancel(params, _kwargs):
        client.emit_domain_event("auction.trade_settled", "trade", {
            "order_id": params["order_id"], "op": "buy.item", "ok": False,
        })
        client.emit_domain_event("auction.trade_settled", "trade", {
            "order_id": params["order_id"], "op": "cancel", "ok": True, "auction_id": 7,
        })
        return CallResponse(ResponseStatus.TIMEOUT_UNCERTAIN, CodecKind.MINIPACK, b"", None, "idle timeout")

    client._call_handlers[(NS, "cancel")] = cancel
    receipt = trade.cancel(7, order_id="c1")
    assert receipt.ok and receipt.submitted and receipt.auction_id == 7
    assert receipt.settled is not None
    assert len(client.recorded_calls) == 1
