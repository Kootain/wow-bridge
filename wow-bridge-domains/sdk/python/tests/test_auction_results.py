from datetime import datetime

from wow_bridge.types import ResponseStatus

from wow_domains.auction import (
    BidAuction,
    BookDepth,
    BrowseEntry,
    CommodityLevel,
    CommodityQuote,
    ItemKey,
    ItemListing,
    MarketDumpItem,
    MarketDumpRawRow,
    MarketDumpResult,
    OwnedAuction,
    PriceTier,
    TradeReceipt,
    TradeSettledEvent,
    TradeUncertainError,
    WatchItemSpec,
    WatchStartResult,
    WatchStatus,
)
from wow_domains.base import DomainCallError
from wow_domains.tools.auction_results import (
    MAX_DISPLAY_ROWS,
    format_auction_result,
    format_dump_error,
    format_trade_result,
    format_trade_uncertain,
)


def test_query_tables_use_typed_identifiers_quantities_and_prices():
    commodity = format_auction_result("scan_commodity", CommodityQuote(42, 500, 1200, (PriceTier(31415, 1200),)))
    assert "在售 1,200 件" in commodity.summary
    assert commodity.rows == (("3g 14s 15c", "1,200"),)
    empty = format_auction_result("scan_commodity", CommodityQuote(42, 500, 0))
    assert "无结果" in empty.summary
    assert not empty.rows

    listing = ItemListing(
        8, 12345, 0, 1, 4, 80, (101,), min_bid=420, time_left_seconds=4020,
        owner_name="Seller", owners=("Seller",), total_owners=1, server_ts=500, bonus_sig="42:0:0:101",
    )
    item = format_auction_result("scan_item", [listing])
    assert item.headers[:4] == ("一口价", "数量", "剩余时间", "预计到期")
    assert item.rows == ((
        "1g 23s 45c", "1", "1时 07分", datetime.fromtimestamp(4520).strftime("%m-%d %H:%M:%S"),
        "Seller", "1", "8", "—", "0g 04s 20c", "80", "101", "42:0:0:101",
    ),)

    browse = format_auction_result("scan_browse", [BrowseEntry(ItemKey(7, 30, -5, 2), 9000, 3)])
    assert browse.rows == (("7", "0g 90s 00c", "3", "30", "-5", "2"),)

    owned = format_auction_result("owned_list", [OwnedAuction(7, 42, 2, 100, 0, 3, 1)])
    bids = format_auction_result("bids_list", [BidAuction(7, 42, 0, 100, 0, 3, 1)])
    assert owned.rows == (("7", "42", "2", "0g 01s 00c", "—", "档位 3", "1"),)
    assert bids.rows[0][2] == "—"


def test_commodity_details_keep_same_price_rows_and_missing_expiry():
    tiers = (PriceTier(312, 12),)
    levels = (
        CommodityLevel(qty=4, unit_price=312, auction_id=77, total_owners=3,
                       owners=("Seller", "player"), time_left_seconds=15),
        CommodityLevel(qty=8, unit_price=312),
    )
    quote = CommodityQuote(42, 500, 12, tiers, levels=levels, details_complete=False)
    result = format_auction_result("scan_commodity", quote)
    expires = datetime.fromtimestamp(515).strftime("%m-%d %H:%M:%S")
    assert "所选价位的原始明细未收全" in result.summary
    assert "游戏未返回剩余时间" not in result.summary
    assert result.headers == ("单价", "数量", "剩余时间", "预计到期", "卖家", "卖家数", "拍卖 ID")
    assert result.rows == (
        ("0g 03s 12c", "4", "15 秒", expires, "Seller、自己", "3", "77"),
        ("0g 03s 12c", "8", "—", "—", "—", "—", "—"),
    )

    book = BookDepth(42, "commodity", 500, 3, 12, True, tiers=tiers, levels=levels)
    assert format_auction_result("book_depth", book).rows == result.rows


def test_missing_timer_is_reported_and_zero_seconds_is_displayed():
    tiers = (PriceTier(312, 4),)
    missing = format_auction_result(
        "scan_commodity", CommodityQuote(42, 500, 4, tiers, levels=(CommodityLevel(312, 4),)),
    )
    assert "游戏未返回剩余时间" in missing.summary
    assert missing.rows[0][2:4] == ("—", "—")

    expired = format_auction_result(
        "scan_commodity",
        CommodityQuote(42, 500, 4, tiers, levels=(CommodityLevel(312, 4, time_left_seconds=0),)),
    )
    assert "游戏未返回剩余时间" not in expired.summary
    assert expired.rows[0][2:4] == ("0 秒", datetime.fromtimestamp(500).strftime("%m-%d %H:%M:%S"))

    band_only = format_auction_result("scan_item", [ItemListing(8, 1200, 0, 1, 0, 50)])
    assert "游戏未返回精确剩余时间" in band_only.summary
    assert band_only.rows[0][2:4] == ("档位 0", "—")


def test_market_dump_modes_and_display_cap():
    row = MarketDumpRawRow(42, 2, 120, 100, 1, owner_name="Seller", owner_full_name="Seller-Realm")
    count = MAX_DISPLAY_ROWS + 1
    raw = format_auction_result("dump_market", MarketDumpResult("raw", count, count, 1900, 42, (row,) * count))
    assert len(raw.rows) == MAX_DISPLAY_ROWS
    assert "筛选后 2,001 行" in raw.summary
    assert "显示前 2,000 行" in raw.summary
    assert "1.90 秒" in raw.summary
    assert raw.rows[0] == ("42", "2", "0g 01s 20c", "0g 01s 00c", "档位 1", "Seller-Realm")

    aggregate = MarketDumpItem(42, 120, 19, 7, (PriceTier(120, 9), PriceTier(245, 10)))
    formatted = format_auction_result("dump_market", MarketDumpResult("aggregate", 22, 1, 1000, 42, (aggregate,)))
    assert "挂单数" in formatted.headers
    assert formatted.rows == (("42", "0g 01s 20c", "19", "7", "0g 01s 20c × 9 / 0g 02s 45c × 10"),)


def test_market_dump_errors_distinguish_cooldown_and_timeout_stages():
    translations = {
        "REJECTED:replicate_cooldown:82": "插件记录的全量复制冷却还剩 82 秒。",
        "TIMEOUT:replicate_dispatch": "等待发送全量复制请求超时。",
        "TIMEOUT:replicate_response": "等待游戏返回全量复制数据超时。",
        "TIMEOUT:replicate_processing": "全量数据处理超时。",
        "TIMEOUT:transport_queue": "桥接发送队列积压，传送结果超时。",
        "TIMEOUT:auction_response": "等待全量复制完成超时。",
    }
    for reason, detail in translations.items():
        error = DomainCallError("domain.auction.dump.market", ResponseStatus.FAILED, reason)
        assert format_dump_error(error).summary == f"全量快照失败 · {detail}"


def test_watch_results_cover_start_running_paused_and_stopped():
    start = format_auction_result("watch_start", WatchStartResult(True, 2, 3, 3.15, (42, 19, 42)))
    assert "预计每轮 3.15 秒" in start.summary
    assert start.rows == (("1", "42"), ("2", "19"), ("3", "42"))
    settings = WatchStatus(
        watching=True, paused=True, cycle_len=3, cursor=2, round=1, pushed_frames=20,
        skipped_unchanged=2, dropped_frames=1, diff_only=True,
        items=(WatchItemSpec(42, weight=2), WatchItemSpec(19, kind="item", item_level=88)),
    )
    status = format_auction_result("watch_status", settings)
    assert "盯盘已暂停" in status.summary
    assert "步次 2/3" in status.summary
    assert "保活 10,000 毫秒" in status.summary
    assert status.rows[1] == ("19", "单件物品", "1", "20", "88", "—", "—")
    assert format_auction_result("watch_status", WatchStatus()).summary == "盯盘未开启"
    assert format_auction_result("watch_stop", None).summary == "盯盘已停止"


def test_trade_success_renders_order_reference_and_available_settlement_fields():
    settled = TradeSettledEvent("order-42", "buy.commodity", True, auction_id=82, qty=1200, total_price=321543)
    receipt = TradeReceipt(
        ok=True, status=ResponseStatus.OK, order_id="order-42", op="buy.commodity",
        submitted=True, item_id=42, auction_id=81, unit_price=12345, settled=settled,
    )
    result = format_trade_result(receipt)
    assert result.summary == "购买大宗商品 · 结算成功\n订单 ID order-42"
    assert result.headers == ("字段", "结果")
    assert result.rows == (
        ("物品 ID", "42"), ("拍卖 ID", "82"), ("数量", "1,200"),
        ("单价", "1g 23s 45c"), ("总价", "32g 15s 43c"),
    )


def test_trade_rejection_waiting_and_settlement_failure_are_distinct():
    rejected = format_trade_result(TradeReceipt(
        ok=False, status=ResponseStatus.REJECTED, error="REJECTED:price_slippage",
        order_id="buy-1", op="buy.item",
    ))
    assert "未提交\n订单 ID buy-1" in rejected.summary
    assert rejected.rows == (("原因", "价格已超过限价"),)

    submitted = format_trade_result(TradeReceipt(
        ok=True, status=ResponseStatus.OK, order_id="cancel-1", op="cancel", submitted=True, auction_id=4,
    ))
    assert submitted.summary == "撤销挂单 · 已提交 · 等待结算\n订单 ID cancel-1"
    assert submitted.rows == (("拍卖 ID", "4"),)

    failed = format_trade_result(TradeReceipt(
        ok=False, status=ResponseStatus.FAILED, order_id="post-1", op="post.item", submitted=True,
        settled=TradeSettledEvent("post-1", "post.item", False, "post_error"),
    ))
    assert failed.summary == "上架单件物品 · 结算失败\n订单 ID post-1"
    assert failed.rows == (("原因", "游戏报告上架错误"),)


def test_trade_uncertainty_never_looks_like_confirmed_failure():
    result = format_trade_uncertain(TradeUncertainError("pending-1", "post.commodity"))
    assert result.summary == "上架大宗商品 · 结果不确定\n订单 ID pending-1"
    assert result.rows == (("原因", "未收到结算结果"),)

    uncertain_receipt = format_trade_result(TradeReceipt(
        ok=False, status=ResponseStatus.TIMEOUT_UNCERTAIN, order_id="pending-2", op="cancel",
        submitted=True, auction_id=12,
    ))
    assert "结果不确定\n订单 ID pending-2" in uncertain_receipt.summary
    assert uncertain_receipt.rows[0] == ("拍卖 ID", "12")


def test_post_rejections_explain_location_resolution():
    cases = {
        "item_match_not_found": "随身背包中没有该物品",
        "item_ambiguous": "随身背包中有多个符合条件的同 ID 物品，请指定背包格",
        "item_unavailable": "物品不可用",
        "item_kind_mismatch": "物品种类与操作不符",
    }
    for reason, label in cases.items():
        receipt = TradeReceipt(
            ok=False, status=ResponseStatus.REJECTED, error=f"REJECTED:{reason}",
            order_id="post-1", op="post.item",
        )
        result = format_trade_result(receipt)
        assert "未提交" in result.summary
        assert result.rows == (("原因", label),)
