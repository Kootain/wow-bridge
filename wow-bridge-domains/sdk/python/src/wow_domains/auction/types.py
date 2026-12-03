"""Typed values returned by the auction read capability."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Literal, Self, cast

from wow_domains.base import ActionResult


AuctionKind = Literal["commodity", "item"]
AuctionMarketHouse = Literal["unknown", "alliance", "horde", "neutral"]
MarketDumpMode = Literal["aggregate", "raw"]


def wire_array(data: Any) -> list[Any] | tuple[Any, ...]:
    if isinstance(data, (list, tuple)):
        return data
    if data == {}:
        return ()  # MiniPack decodes Lua's empty array as an empty map.
    raise ValueError("expected an auction array")


def optional_int(data: Any) -> int | None:
    return None if data is None else int(data)


def _expiration(server_ts: int | None, seconds_left: int | None) -> int | None:
    if not server_ts or seconds_left is None or seconds_left < 0:
        return None
    return server_ts + seconds_left


@dataclass(frozen=True, slots=True)
class AuctionStatusState:
    open: bool = False
    busy: bool = False
    throttled: bool = False
    owned_count: int = 0
    implemented: bool = False
    watching: bool = False
    watch_paused: bool = False
    replicate_ready: bool = False
    replicate_cd_sec: int = 0
    watch_cycle_len: int = 0
    watch_cursor: int = 0
    watch_round: int = 0
    busy_op: int = 0
    dump_phase: int = 0
    dump_processed: int = 0
    dump_total: int = 0
    market_house: AuctionMarketHouse | None = None
    auction_session: int | None = None
    dump_schedule: dict[str, Any] | None = None

    @classmethod
    def from_wire(cls, data: dict[str, Any] | list[Any] | tuple[Any, ...]) -> Self:
        """Construct auction status from the daemon's named state map."""
        if not isinstance(data, dict):
            raise TypeError("expected a named domain state map")
        is_open = bool(data.get("open", False))
        market_house: AuctionMarketHouse | None = None
        if "market_house" in data:
            value = data["market_house"]
            market_house = "unknown"
            if is_open and value in ("alliance", "horde", "neutral"):
                market_house = cast(AuctionMarketHouse, value)
        auction_session: int | None = None
        if "auction_session" in data:
            session = data["auction_session"]
            auction_session = session if is_open and type(session) is int and session > 0 else 0
        dump_schedule = data.get("dump_schedule")
        return cls(
            open=is_open,
            busy=bool(data.get("busy", False)),
            throttled=bool(data.get("throttled", False)),
            owned_count=int(data.get("owned_count", 0)),
            implemented=bool(data.get("implemented", False)),
            watching=bool(data.get("watching", False)),
            watch_paused=bool(data.get("watch_paused", False)),
            replicate_ready=bool(data.get("replicate_ready", False)),
            replicate_cd_sec=int(data.get("replicate_cd_sec", 0)),
            watch_cycle_len=int(data.get("watch_cycle_len", 0)),
            watch_cursor=int(data.get("watch_cursor", 0)),
            watch_round=int(data.get("watch_round", 0)),
            busy_op=int(data.get("busy_op", 0)),
            dump_phase=int(data.get("dump_phase", 0)),
            dump_processed=int(data.get("dump_processed", 0)),
            dump_total=int(data.get("dump_total", 0)),
            market_house=market_house,
            auction_session=auction_session,
            dump_schedule=dict(dump_schedule) if isinstance(dump_schedule, dict) else None,
        )


@dataclass(frozen=True, slots=True)
class PriceTier:
    unit_price: int
    qty: int

    @classmethod
    def from_wire(cls, data: list[Any] | tuple[Any, ...]) -> Self:
        return cls(int(data[0]), int(data[1]))


@dataclass(frozen=True, slots=True)
class CommodityLevel:
    """A native search row. Different auctions can share the same unit price."""

    unit_price: int
    qty: int
    auction_id: int = 0
    total_owners: int = 0
    owners: tuple[str, ...] = ()
    time_left_seconds: int | None = None

    def expires_at(self, server_ts: int) -> int | None:
        """Return the Unix expiry time from this level's quote or depth timestamp."""
        return _expiration(server_ts, self.time_left_seconds)

    @classmethod
    def from_wire(cls, data: list[Any] | tuple[Any, ...]) -> Self:
        unit_price, qty, auction_id, total_owners, owners = data[:5]
        seconds = optional_int(data[5]) if len(data) > 5 else None
        # Match wow-ah's handling of commodity timer sentinels outside its 24-hour window.
        if seconds is not None and not 0 <= seconds <= 24 * 60 * 60:
            seconds = None
        return cls(
            int(unit_price), int(qty), int(auction_id), int(total_owners),
            tuple(str(owner) for owner in wire_array(owners)), seconds,
        )


@dataclass(frozen=True, slots=True)
class CommodityQuote:
    item_id: int
    server_ts: int
    total_qty: int
    tiers: tuple[PriceTier, ...] = ()
    levels: tuple[CommodityLevel, ...] = ()
    details_complete: bool | None = None

    @property
    def lowest_unit_price(self) -> int | None:
        return self.tiers[0].unit_price if self.tiers else None

    @classmethod
    def from_wire(
        cls, data: list[Any] | tuple[Any, ...], *, levels: tuple[CommodityLevel, ...] = (),
    ) -> Self:
        item_id, server_ts, total_qty, tiers = data[:4]
        return cls(
            int(item_id), int(server_ts), int(total_qty),
            tuple(PriceTier.from_wire(row) for row in wire_array(tiers)),
            levels,
            data[5] if len(data) > 5 else None,
        )


@dataclass(frozen=True, slots=True)
class ItemKey:
    item_id: int
    item_level: int = 0
    item_suffix: int = 0
    battle_pet_species_id: int = 0

    @classmethod
    def from_wire(cls, data: dict[str, Any]) -> Self:
        return cls(
            int(data["item_id"]),
            int(data.get("item_level", 0)),
            int(data.get("item_suffix", 0)),
            int(data.get("battle_pet_species_id", 0)),
        )


@dataclass(frozen=True, slots=True)
class ItemListing:
    auction_id: int
    buyout: int
    bid: int
    qty: int
    time_left: int
    ilvl: int
    bonus_ids: tuple[int, ...] = ()
    min_bid: int | None = None
    time_left_seconds: int | None = None
    owner_name: str | None = None
    owners: tuple[str, ...] = ()
    total_owners: int = 0
    server_ts: int | None = None
    bonus_sig: str | None = None

    @property
    def expires_at(self) -> int | None:
        """Return the Unix expiry time when the game supplied a precise timer."""
        return _expiration(self.server_ts, self.time_left_seconds)

    @classmethod
    def from_wire(
        cls,
        data: dict[str, Any] | list[Any] | tuple[Any, ...],
        *,
        details: dict[str, Any] | None = None,
        server_ts: int | None = None,
    ) -> Self:
        if not isinstance(data, dict):
            auction_id, buyout, bid, qty, time_left, ilvl = data
            data = {
                **(details or {}),
                "auction_id": auction_id,
                "buyout": buyout,
                "bid": bid,
                "qty": qty,
                "time_left": time_left,
                "ilvl": ilvl,
            }
        return cls(
            auction_id=int(data["auction_id"]),
            buyout=int(data.get("buyout", 0)),
            bid=int(data.get("bid", 0)),
            qty=int(data.get("qty", 0)),
            time_left=int(data.get("time_left", 0)),
            ilvl=int(data.get("ilvl", 0)),
            bonus_ids=tuple(int(bonus) for bonus in wire_array(data.get("bonus_ids", {}))),
            min_bid=optional_int(data.get("min_bid")),
            time_left_seconds=optional_int(data.get("time_left_seconds")),
            owner_name=data.get("owner_name") or None,
            owners=tuple(str(owner) for owner in wire_array(data.get("owners", {}))),
            total_owners=int(data.get("total_owners", 0)),
            server_ts=optional_int(data.get("server_ts", server_ts)),
            bonus_sig=data.get("bonus_sig") or None,
        )


@dataclass(frozen=True, slots=True)
class BrowseEntry:
    item_key: ItemKey
    min_price: int
    total_qty: int

    @classmethod
    def from_wire(cls, data: dict[str, Any]) -> Self:
        return cls(
            item_key=ItemKey.from_wire(data["item_key"]),
            min_price=int(data.get("min_price", 0)),
            total_qty=int(data.get("total_qty", 0)),
        )


@dataclass(frozen=True, slots=True)
class OwnedAuction:
    auction_id: int
    item_id: int
    qty: int
    buyout_or_unit: int
    bid: int
    time_left: int
    status: int
    item_key: ItemKey | None = None
    time_left_seconds: int | None = None

    @classmethod
    def from_wire(cls, data: list[Any] | tuple[Any, ...]) -> Self:
        auction_id, item_id, qty, buyout, bid, time_left, status = data[:7]
        return cls(
            int(auction_id), int(item_id), int(qty), int(buyout),
            int(bid), int(time_left), int(status),
            ItemKey.from_wire(data[7]) if len(data) > 7 else None,
            optional_int(data[8]) if len(data) > 8 else None,
        )


@dataclass(frozen=True, slots=True)
class BidAuction(OwnedAuction):
    """An auction on which the current player has placed a bid."""


@dataclass(frozen=True, slots=True)
class MarketDumpItem:
    """Aggregate copper prices and quantities for one item in a full snapshot."""

    item_id: int
    min_unit_price: int
    total_qty: int
    auction_count: int
    tiers: tuple[PriceTier, ...] = ()
    p25_price: int | None = None
    median_price: int | None = None
    l1_qty: int | None = None
    depth_q25: tuple[PriceTier, ...] | None = None

    @classmethod
    def from_wire(cls, data: list[Any] | tuple[Any, ...]) -> Self:
        if len(data) not in (5, 9):
            raise ValueError("expected 5 or 9 fields in an aggregate market row")
        item_id, min_unit_price, total_qty, auction_count, tiers = data[:5]
        identifiers_and_totals = int(item_id), int(min_unit_price), int(total_qty), int(auction_count)
        exact_tiers = tuple(PriceTier.from_wire(row) for row in wire_array(tiers))
        if len(data) == 5:
            return cls(*identifiers_and_totals, exact_tiers)

        p25_price, median_price, l1_qty, depth_q25 = data[5:]
        return cls(
            *identifiers_and_totals, exact_tiers,
            p25_price=int(p25_price), median_price=int(median_price), l1_qty=int(l1_qty),
            depth_q25=tuple(PriceTier.from_wire(row) for row in wire_array(depth_q25)),
        )


@dataclass(frozen=True, slots=True)
class MarketDumpRawRow:
    item_id: int
    count: int
    buyout: int
    min_bid: int
    time_left: int
    owner_name: str | None = None
    owner_full_name: str | None = None

    @classmethod
    def from_wire(cls, data: list[Any] | tuple[Any, ...]) -> Self:
        item_id, count, buyout, min_bid, time_left = data[:5]
        return cls(
            int(item_id), int(count), int(buyout), int(min_bid), int(time_left),
            (data[5] or None) if len(data) > 5 else None,
            (data[6] or None) if len(data) > 6 else None,
        )


@dataclass(frozen=True, slots=True)
class MarketDumpResult:
    mode: MarketDumpMode
    raw_count: int
    item_count: int
    elapsed_ms: int
    replicated_at: int
    rows: tuple[MarketDumpItem | MarketDumpRawRow, ...]


@dataclass(frozen=True, slots=True)
class WatchItemSpec:
    item_id: int
    weight: int = 1
    kind: AuctionKind = "commodity"
    top_n: int = 20
    item_level: int = 0
    item_suffix: int = 0
    battle_pet_species_id: int = 0

    @classmethod
    def from_wire(cls, data: dict[str, Any]) -> Self:
        return cls(
            item_id=int(data["item_id"]),
            weight=int(data.get("weight", 1)),
            kind="item" if data.get("kind") == "item" else "commodity",
            top_n=int(data.get("top_n", 20)),
            item_level=int(data.get("item_level", 0)),
            item_suffix=int(data.get("item_suffix", 0)),
            battle_pet_species_id=int(data.get("battle_pet_species_id", 0)),
        )


@dataclass(frozen=True, slots=True)
class WatchStartResult:
    started: bool
    item_count: int
    cycle_len: int
    est_cycle_sec: float
    schedule_preview: tuple[int, ...]

    @classmethod
    def from_wire(cls, data: dict[str, Any]) -> Self:
        return cls(
            bool(data["started"]),
            int(data["item_count"]),
            int(data["cycle_len"]),
            float(data["est_cycle_sec"]),
            tuple(int(item_id) for item_id in wire_array(data["schedule_preview"])),
        )


@dataclass(frozen=True, slots=True)
class WatchStatus:
    watching: bool = False
    paused: bool = False
    interval_ms: int = 1050
    cycle_len: int = 0
    cursor: int = 0
    round: int = 0
    pushed_frames: int = 0
    skipped_unchanged: int = 0
    dropped_frames: int = 0
    diff_only: bool = False
    heartbeat_ms: int = 10000
    items: tuple[WatchItemSpec, ...] = ()
    include_details: bool | None = None

    @classmethod
    def from_wire(cls, data: dict[str, Any]) -> Self:
        return cls(
            watching=bool(data.get("watching", False)),
            paused=bool(data.get("paused", False)),
            interval_ms=int(data.get("interval_ms", 1050)),
            cycle_len=int(data.get("cycle_len", 0)),
            cursor=int(data.get("cursor", 0)),
            round=int(data.get("round", 0)),
            pushed_frames=int(data.get("pushed_frames", 0)),
            skipped_unchanged=int(data.get("skipped_unchanged", 0)),
            dropped_frames=int(data.get("dropped_frames", 0)),
            diff_only=bool(data.get("diff_only", False)),
            heartbeat_ms=int(data.get("heartbeat_ms", 10000)),
            items=tuple(WatchItemSpec.from_wire(row) for row in wire_array(data.get("items", {}))),
            include_details=data.get("include_details"),
        )


@dataclass(frozen=True, slots=True)
class BookDepth:
    item_id: int
    kind: AuctionKind
    server_ts: int
    round_idx: int
    total_qty: int
    complete: bool
    tiers: tuple[PriceTier, ...] = ()
    listings: tuple[ItemListing, ...] = ()
    seq: int = 0
    levels: tuple[CommodityLevel, ...] = ()
    market_house: AuctionMarketHouse | None = None
    auction_session: int | None = None

    @classmethod
    def from_wire(cls, data: list[Any] | tuple[Any, ...], *, seq: int = 0) -> Self:
        item_id, kind, server_ts, round_idx, total_qty, complete, rows = data[:7]
        raw_rows = wire_array(rows)
        details = wire_array(data[7]) if len(data) > 7 else ()
        market_house: AuctionMarketHouse | None = None
        auction_session: int | None = None
        if len(data) > 8:
            house, session = wire_array(data[8])
            if house not in ("unknown", "alliance", "horde", "neutral") or type(session) is not int or session <= 0:
                raise ValueError("invalid auction book scope")
            market_house = cast(AuctionMarketHouse, house)
            auction_session = session
        observed_at = int(server_ts)
        tiers: tuple[PriceTier, ...] = ()
        listings: tuple[ItemListing, ...] = ()
        levels: tuple[CommodityLevel, ...] = ()
        if kind not in (0, 1):
            raise ValueError(f"unknown auction book kind {kind!r}")
        if kind == 0:
            tiers = tuple(PriceTier.from_wire(row) for row in raw_rows)
            if details:
                levels = tuple(CommodityLevel.from_wire(row) for row in details)
        elif not details:
            listings = tuple(ItemListing.from_wire(row) for row in raw_rows)
        else:
            listings = tuple(
                ItemListing.from_wire(row, details=detail, server_ts=observed_at)
                for row, detail in zip(raw_rows, details, strict=True)
            )
        return cls(
            item_id=int(item_id),
            kind="commodity" if kind == 0 else "item",
            server_ts=observed_at,
            round_idx=int(round_idx),
            total_qty=int(total_qty),
            complete=bool(complete),
            tiers=tiers,
            listings=listings,
            seq=seq,
            levels=levels,
            market_house=market_house,
            auction_session=auction_session,
        )


@dataclass(frozen=True, slots=True)
class AuctionLifecycleEvent:
    kind: str
    reason: str | None = None
    server_ts: int | None = None
    seq: int = 0
    lost: int = 0


@dataclass(frozen=True, slots=True)
class AuctionSoldEvent:
    item_name: str
    item_id: int | None = None
    quantity: int | None = None
    total_copper: int | None = None
    seq: int = 0
    lost: int = 0
    auction_id: int | None = None


@dataclass(frozen=True, slots=True)
class AuctionOutbidEvent:
    item_name: str
    auction_id: int | None = None
    item_id: int | None = None
    kind: str = "outbid"
    seq: int = 0
    lost: int = 0


@dataclass(frozen=True, slots=True)
class TradeSettledEvent:
    order_id: str
    op: str
    ok: bool
    reason: str | None = None
    item_id: int | None = None
    auction_id: int | None = None
    qty: int | None = None
    unit_price: int | None = None
    total_price: int | None = None
    seq: int = 0
    lost: int = 0

    @classmethod
    def from_wire(cls, data: dict[str, Any], *, seq: int = 0, lost: int = 0) -> Self:
        return cls(
            order_id=str(data["order_id"]),
            op=str(data["op"]),
            ok=bool(data["ok"]),
            reason=data.get("reason"),
            item_id=optional_int(data.get("item_id")),
            auction_id=optional_int(data.get("auction_id")),
            qty=optional_int(data.get("qty")),
            unit_price=optional_int(data.get("unit_price")),
            total_price=optional_int(data.get("total_price")),
            seq=seq,
            lost=lost,
        )


@dataclass(frozen=True, slots=True)
class TradeReceipt(ActionResult):
    order_id: str = ""
    op: str = ""
    submitted: bool = False
    item_id: int | None = None
    auction_id: int | None = None
    qty: int | None = None
    unit_price: int | None = None
    total_price: int | None = None
    settled: TradeSettledEvent | None = None
