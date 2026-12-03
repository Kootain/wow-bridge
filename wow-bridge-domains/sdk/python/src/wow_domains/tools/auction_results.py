"""Plain-text table formatting for the Overlay's auction results."""

from __future__ import annotations

from collections.abc import Callable, Sequence
from dataclasses import dataclass
from datetime import datetime
from itertools import islice
from typing import TypeVar, cast

from wow_domains.auction import (
    BookDepth,
    BrowseEntry,
    CommodityLevel,
    CommodityQuote,
    ItemListing,
    MarketDumpItem,
    MarketDumpRawRow,
    MarketDumpResult,
    OwnedAuction,
    PriceTier,
    TradeReceipt,
    TradeUncertainError,
    WatchStartResult,
    WatchStatus,
)
from wow_domains.base import DomainCallError


MAX_DISPLAY_ROWS = 2000

AuctionReadResult = (
    BookDepth | CommodityQuote | Sequence[ItemListing] | Sequence[BrowseEntry] | Sequence[OwnedAuction]
    | MarketDumpResult | WatchStartResult | WatchStatus | None
)
_Row = TypeVar("_Row")

_DUMP_FAILURES = {
    "TIMEOUT:replicate_dispatch": "等待发送全量复制请求超时。",
    "TIMEOUT:replicate_response": "等待游戏返回全量复制数据超时。",
    "TIMEOUT:replicate_processing": "全量数据处理超时。",
    "TIMEOUT:transport_queue": "桥接发送队列积压，传送结果超时。",
    "TIMEOUT:auction_response": "等待全量复制完成超时。",
}

_TRADE_ACTIONS = {
    "buy.commodity": "购买大宗商品",
    "buy.item": "购买或竞价单件物品",
    "post.commodity": "上架大宗商品",
    "post.item": "上架单件物品",
    "cancel": "撤销挂单",
}

_TRADE_REASONS = {
    "ah_closed": "拍卖行已关闭",
    "auction_query": "拍卖行查询正在进行",
    "auction_trade": "已有交易正在进行",
    "throttled": "拍卖行操作受限流",
    "in_combat": "角色处于战斗中",
    "invalid_order": "交易参数无效",
    "invalid_or_expired_token": "交易确认已失效",
    "item_changed": "物品已变更",
    "item_mismatch": "物品与预期不符",
    "item_match_not_found": "随身背包中没有该物品",
    "item_ambiguous": "随身背包中有多个符合条件的同 ID 物品，请指定背包格",
    "item_unavailable": "物品不可用",
    "invalid_sell_item": "物品无法上架",
    "item_kind_mismatch": "物品种类与操作不符",
    "insufficient_funds": "金币不足",
    "bid_too_low": "出价低于当前要求",
    "price_below_floor": "上架价格低于下限",
    "price_slippage": "价格已超过限价",
    "price_changed": "报价已变更",
    "quote_expired": "游戏报价已过期",
    "price_unavailable": "拍卖行未返回可用价格",
    "cannot_cancel": "挂单无法撤销",
    "order_id_mismatch": "订单 ID 已用于其他交易参数",
    "order_already_submitted": "订单已提交",
    "post_error": "游戏报告上架错误",
    "commodity_purchase_failed": "游戏报告大宗商品购买错误",
    "settlement was not observed": "未收到结算结果",
    "timeout_uncertain": "未确认交易结果",
    "bad_params": "参数有误",
    "busy": "拍卖行繁忙",
    "rejected": "请求被拒绝",
    "unreadable": "拍卖行数据不可读",
    "uplink_disabled": "桥接上行已关闭",
}


@dataclass(frozen=True, slots=True)
class AuctionQueryResult:
    summary: str
    headers: tuple[str, ...] = ()
    rows: tuple[tuple[str, ...], ...] = ()


def _price(copper: int | None) -> str:
    if not copper:
        return "—"
    gold, silver_copper = divmod(copper, 10000)
    silver, copper = divmod(silver_copper, 100)
    return f"{gold:,}g {silver:02d}s {copper:02d}c"


def _remaining(band: int | None, seconds: int | None = None) -> str:
    if seconds is None or seconds < 0:
        return f"档位 {band}" if band is not None else "—"
    minutes, seconds = divmod(seconds, 60)
    if minutes:
        hours, minutes = divmod(minutes, 60)
        return f"{hours}时 {minutes:02d}分" if hours else f"{minutes}分 {seconds:02d}秒"
    return f"{seconds} 秒"


def _expiry(timestamp: int | None) -> str:
    return datetime.fromtimestamp(timestamp).strftime("%m-%d %H:%M:%S") if timestamp is not None else "—"


def _timers_missing(rows: Sequence[CommodityLevel | ItemListing]) -> bool:
    return bool(rows) and all(
        row.time_left_seconds is None or row.time_left_seconds < 0 for row in rows
    )


def _sellers(names: tuple[str, ...], fallback: str | None = None) -> str:
    if names:
        return "、".join("自己" if name == "player" else name for name in names)
    if fallback == "player":
        return "自己"
    return fallback or "—"


def _table(
    summary: str,
    headers: tuple[str, ...],
    records: Sequence[_Row],
    render: Callable[[_Row], tuple[str, ...]],
) -> AuctionQueryResult:
    if not records:
        summary = f"{summary} · 无结果"
    elif len(records) > MAX_DISPLAY_ROWS:
        summary = f"{summary} · 显示前 {MAX_DISPLAY_ROWS:,} 行"
    return AuctionQueryResult(summary, headers, tuple(render(row) for row in islice(records, MAX_DISPLAY_ROWS)))


def _dump_row(row: MarketDumpItem | MarketDumpRawRow) -> tuple[str, ...]:
    if isinstance(row, MarketDumpRawRow):
        return (
            str(row.item_id), f"{row.count:,}", _price(row.buyout), _price(row.min_bid),
            _remaining(row.time_left), row.owner_full_name or row.owner_name or "—",
        )
    tiers = " / ".join(f"{_price(tier.unit_price)} × {tier.qty:,}" for tier in row.tiers)
    return str(row.item_id), _price(row.min_unit_price), f"{row.total_qty:,}", f"{row.auction_count:,}", tiers or "—"


def _commodity_table(
    summary: str, server_ts: int, tiers: tuple[PriceTier, ...], levels: tuple[CommodityLevel, ...],
    *, details: bool, incomplete: bool = False,
) -> AuctionQueryResult:
    if not details:
        return _table(summary, ("单价", "数量"), tiers, lambda tier: (_price(tier.unit_price), f"{tier.qty:,}"))
    label = f"{summary} · {len(levels):,} 条原始结果"
    if incomplete:
        label += " · 所选价位的原始明细未收全"
    if _timers_missing(levels):
        label += " · 游戏未返回剩余时间"
    return _table(
        label, ("单价", "数量", "剩余时间", "预计到期", "卖家", "卖家数", "拍卖 ID"), levels,
        lambda row: (
            _price(row.unit_price), f"{row.qty:,}", _remaining(None, row.time_left_seconds),
            _expiry(row.expires_at(server_ts)), _sellers(row.owners), str(row.total_owners or "—"),
            str(row.auction_id or "—"),
        ),
    )


def _item_table(summary: str, listings: Sequence[ItemListing]) -> AuctionQueryResult:
    if _timers_missing(listings):
        summary += " · 游戏未返回精确剩余时间"
    return _table(
        summary,
        ("一口价", "数量", "剩余时间", "预计到期", "卖家", "卖家数", "拍卖 ID", "当前出价", "最低出价",
         "装等", "加成 ID", "物品签名"),
        listings,
        lambda row: (
            _price(row.buyout), f"{row.qty:,}", _remaining(row.time_left, row.time_left_seconds),
            _expiry(row.expires_at), _sellers(row.owners, row.owner_name), str(row.total_owners or "—"),
            str(row.auction_id), _price(row.bid), _price(row.min_bid), str(row.ilvl or "—"),
            ", ".join(map(str, row.bonus_ids)) or "—", row.bonus_sig or "—",
        ),
    )


def format_auction_result(operation: str, result: AuctionReadResult) -> AuctionQueryResult:
    """Format an AuctionRead method's return value without creating Qt widgets."""
    if operation == "scan_commodity" and isinstance(result, CommodityQuote):
        return _commodity_table(
            f"物品 {result.item_id} · 在售 {result.total_qty:,} 件 · {len(result.tiers):,} 个价位",
            result.server_ts, result.tiers, result.levels,
            details=result.details_complete is not None or bool(result.levels),
            incomplete=result.details_complete is False,
        )
    if operation == "scan_item" and isinstance(result, Sequence):
        listings = cast(Sequence[ItemListing], result)
        return _item_table(f"共 {len(listings):,} 条挂单", listings)
    if operation == "book_depth" and isinstance(result, BookDepth):
        summary = f"物品 {result.item_id} · 第 {result.round_idx:,} 轮 · 在售 {result.total_qty:,} 件"
        if result.kind == "commodity":
            return _commodity_table(
                summary, result.server_ts, result.tiers, result.levels, details=bool(result.levels),
            )
        return _item_table(summary, result.listings)
    if operation == "scan_browse" and isinstance(result, Sequence):
        entries = cast(Sequence[BrowseEntry], result)
        return _table(
            f"共 {len(entries):,} 条匹配结果",
            ("物品 ID", "最低价", "数量", "装等", "后缀 ID", "宠物种族 ID"), entries,
            lambda row: (
                str(row.item_key.item_id), _price(row.min_price), f"{row.total_qty:,}",
                str(row.item_key.item_level or "—"), str(row.item_key.item_suffix or "—"),
                str(row.item_key.battle_pet_species_id or "—"),
            ),
        )
    if operation in ("owned_list", "bids_list") and isinstance(result, Sequence):
        auctions = cast(Sequence[OwnedAuction], result)
        label = "自有挂单" if operation == "owned_list" else "本角色竞价"
        return _table(
            f"{label} · 共 {len(auctions):,} 条",
            ("拍卖 ID", "物品 ID", "数量", "一口价或单价", "当前出价", "剩余时间", "状态码"), auctions,
            lambda row: (
                str(row.auction_id), str(row.item_id), f"{row.qty:,}" if row.qty else "—",
                _price(row.buyout_or_unit), _price(row.bid), _remaining(row.time_left, row.time_left_seconds),
                str(row.status),
            ),
        )
    if operation == "dump_market" and isinstance(result, MarketDumpResult):
        if result.mode == "raw":
            label = "逐条快照"
            headers = ("物品 ID", "数量", "一口价", "最低出价", "剩余时间", "卖家")
        else:
            label = "按物品聚合"
            headers = ("物品 ID", "最低单价", "总数量", "挂单数", "价位和数量")
        return _table(
            f"{label} · 原始 {result.raw_count:,} 条 · 筛选后 {result.item_count:,} 行"
            f" · 耗时 {result.elapsed_ms / 1000:.2f} 秒",
            headers, result.rows, _dump_row,
        )
    if operation == "watch_start" and isinstance(result, WatchStartResult):
        if not result.started:
            return AuctionQueryResult("盯盘未启动")
        return _table(
            f"盯盘已启动 · {result.item_count:,} 个物品 · 每轮 {result.cycle_len:,} 步"
            f" · 预计每轮 {result.est_cycle_sec:.2f} 秒",
            ("步次", "物品 ID"), tuple(enumerate(result.schedule_preview, start=1)),
            lambda step: (str(step[0]), str(step[1])),
        )
    if operation == "watch_status" and isinstance(result, WatchStatus):
        if not result.watching:
            return AuctionQueryResult("盯盘未开启")
        label = "盯盘已暂停" if result.paused else "盯盘运行中"
        options = f"仅变化推送 · 保活 {result.heartbeat_ms:,} 毫秒" if result.diff_only else "每次扫描均推送"
        return _table(
            f"{label} · 第 {result.round:,} 轮 · 步次 {result.cursor:,}/{result.cycle_len:,}"
            f" · 间隔 {result.interval_ms:,} 毫秒 · 已推送 {result.pushed_frames:,} 次"
            f" · 跳过 {result.skipped_unchanged:,} 次 · 未入队 {result.dropped_frames:,} 次 · {options}",
            ("物品 ID", "类型", "权重", "保留条数", "装等", "后缀 ID", "宠物种族 ID"), result.items,
            lambda item: (
                str(item.item_id), "大宗商品" if item.kind == "commodity" else "单件物品",
                str(item.weight), str(item.top_n), str(item.item_level or "—"), str(item.item_suffix or "—"),
                str(item.battle_pet_species_id or "—"),
            ),
        )
    if operation == "watch_stop" and result is None:
        return AuctionQueryResult("盯盘已停止")
    raise ValueError(f"{operation!r} received unexpected auction result {type(result).__name__}")


def _trade_result(
    op: str, order_id: str, state: str, rows: tuple[tuple[str, str], ...], reason: str | None,
) -> AuctionQueryResult:
    action = _TRADE_ACTIONS.get(op, op or "拍卖行交易")
    if reason:
        code = reason.rsplit(":", 1)[-1].strip().lower()
        rows += (("原因", _TRADE_REASONS.get(code, reason)),)
    return AuctionQueryResult(
        f"{action} · {state}\n订单 ID {order_id or '—'}",
        ("字段", "结果") if rows else (),
        rows,
    )


def format_dump_error(error: DomainCallError) -> AuctionQueryResult:
    """Explain a replication failure without inferring Blizzard's server state."""
    reason = _DUMP_FAILURES.get(error.error)
    code, _, remaining = error.error.rpartition(":")
    if code == "REJECTED:replicate_cooldown" and remaining.isascii() and remaining.isdecimal():
        reason = f"插件记录的全量复制冷却还剩 {remaining} 秒。"
    return AuctionQueryResult(f"全量快照失败 · {reason or error}")


def format_trade_result(receipt: TradeReceipt) -> AuctionQueryResult:
    """Render a typed receipt and any settlement supplied by the SDK."""
    settled = receipt.settled
    reason = (settled.reason if settled is not None else None) or receipt.error
    if receipt.is_timeout_uncertain or (reason and reason.split(":", 1)[0].upper() == "TIMEOUT_UNCERTAIN"):
        state = "结果不确定"
        reason = reason or receipt.status.value
    elif settled is not None:
        state = "结算成功" if settled.ok else "结算失败"
    elif receipt.submitted:
        state = "已提交 · 等待结算"
    else:
        state = "未提交"
        reason = reason or (receipt.status.value if not receipt.ok else None)

    fields = (
        ("物品 ID", "item_id", str),
        ("拍卖 ID", "auction_id", str),
        ("数量", "qty", lambda qty: f"{qty:,}"),
        ("单价", "unit_price", _price),
        ("总价", "total_price", _price),
    )
    rows: list[tuple[str, str]] = []
    for label, field, render in fields:
        value = getattr(settled, field, None)
        if value is None:
            value = getattr(receipt, field)
        if value is not None:
            rows.append((label, render(value)))
    return _trade_result(receipt.op, receipt.order_id, state, tuple(rows), reason)


def format_trade_uncertain(error: TradeUncertainError) -> AuctionQueryResult:
    """Render uncertainty while retaining the order ID for reconciliation."""
    return _trade_result(error.op, error.order_id, "结果不确定", (), error.error)
