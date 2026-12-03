"""Auction market snapshots, server queries, and passive market feeds."""

from __future__ import annotations

from collections.abc import Callable, Iterator, Sequence
from contextlib import closing
from typing import Any, Literal, TypeVar

from wow_bridge.types import CallError, EventMessage, ResponseStatus, StreamBatch, StreamMessage

from wow_domains.auction.scheduled_dump import ScheduledDumpFailure, ScheduledMarketDump, _ScheduledDumpReceiver
from wow_domains.auction.types import (
    AuctionLifecycleEvent,
    AuctionOutbidEvent,
    AuctionSoldEvent,
    AuctionStatusState,
    BidAuction,
    BookDepth,
    BrowseEntry,
    CommodityLevel,
    CommodityQuote,
    ItemListing,
    MarketDumpItem,
    MarketDumpMode,
    MarketDumpRawRow,
    MarketDumpResult,
    OwnedAuction,
    WatchItemSpec,
    WatchStartResult,
    WatchStatus,
    optional_int,
    wire_array,
)
from wow_domains.base import CapabilityBase, DomainCallError, interactive_session, verify_client_subscription


_Row = TypeVar("_Row")


class AuctionRead(CapabilityBase):
    DOMAIN = "auction"
    CAPABILITY = "read"
    REQUIRED_CHANNELS = ("state",)

    @property
    def status(self) -> AuctionStatusState | None:
        data = self._state("status")
        return AuctionStatusState.from_wire(data) if data is not None else None

    def operation_status(self, *, idle_timeout: float = 2.0) -> dict[str, Any]:
        """Read the Lua scheduler state without issuing an auction house request."""
        return self._query("operations.status", idle_timeout=idle_timeout, auto_interactive=True, cache_policy="refresh")

    def dump_schedule_start(
        self, owner: str, *, mode: MarketDumpMode = "aggregate", idle_timeout: float = 5.0,
    ) -> dict[str, Any]:
        """Enable the in-game replica timer for this owner."""
        self._ensure_ready()
        return self._read_call("dump.schedule.start", {"owner": owner, "mode": mode}, idle_timeout)

    def dump_schedule_stop(self, owner: str, *, idle_timeout: float = 5.0) -> dict[str, Any]:
        """Disable future scheduled replicas while any in-flight replica finishes."""
        self._ensure_ready()
        return self._read_call("dump.schedule.stop", {"owner": owner}, idle_timeout)

    def dump_schedule_status(self, owner: str | None = None, *, idle_timeout: float = 3.0) -> dict[str, Any]:
        """Explicitly query the timer. ``status.dump_schedule`` reads the passive state."""
        params = {} if owner is None else {"owner": owner}
        return self._query("dump.schedule.status", params, idle_timeout=idle_timeout, auto_interactive=True,
                           cache_policy="refresh")

    def dump_market(
        self,
        *,
        mode: MarketDumpMode = "aggregate",
        top_levels: int = 5,
        item_ids: Sequence[int] | None = None,
        min_qty: int = 1,
        exclude_zero_buyout: bool = True,
        exclude_pets: bool = False,
        batch_size: int | None = None,
        include_details: bool = True,
        idle_timeout: float = 120.0,
    ) -> MarketDumpResult:
        """Collect a validated replication, with available seller names on raw rows by default."""
        self._ensure_ready()
        params: dict[str, Any] = {
            "mode": mode,
            "top_levels": top_levels,
            "min_qty": min_qty,
            "exclude_zero_buyout": exclude_zero_buyout,
            "exclude_pets": exclude_pets,
        }
        if item_ids is not None:
            params["item_ids"] = list(item_ids)
        if batch_size is not None:
            params["batch_size"] = batch_size
        if mode == "raw":
            params["include_details"] = include_details

        method = "dump.market"
        factory = MarketDumpRawRow.from_wire if mode == "raw" else MarketDumpItem.from_wire
        rows: list[MarketDumpRawRow | MarketDumpItem] = []
        with closing(self._batches(method, params, idle_timeout)) as batches:
            for batch in batches:
                if batch.is_final:
                    summary = batch.data
                    self._verify_row_count(method, summary, "item_count", len(rows))
                    return MarketDumpResult(
                        mode=mode,
                        raw_count=int(summary["raw_count"]),
                        item_count=len(rows),
                        elapsed_ms=int(summary["elapsed_ms"]),
                        replicated_at=int(summary["replicated_at"]),
                        rows=tuple(rows),
                    )
                rows.extend(factory(row) for row in wire_array(batch.data))
        raise self._stream_error(method, "missing final batch")

    def scan_commodity(
        self, item_id: int, *, max_tiers: int = 50, include_details: bool = True, idle_timeout: float = 15.0,
    ) -> CommodityQuote:
        """Read aggregated price tiers and, when requested, native auction levels."""
        self._ensure_ready()
        method = "scan.commodity"
        params = {"item_id": item_id, "max_tiers": max_tiers, "include_details": include_details}
        levels: list[CommodityLevel] = []
        with closing(self._batches(method, params, idle_timeout)) as batches:
            for batch in batches:
                if batch.is_final:
                    data = wire_array(batch.data)
                    if len(data) > 4:
                        if type(data[4]) is not int or data[4] != len(levels):
                            raise self._stream_error(method, f"final detail_count does not match the {len(levels)} received levels")
                    elif levels:
                        raise self._stream_error(method, "missing final detail count")
                    return CommodityQuote.from_wire(data, levels=tuple(levels))
                if not isinstance(batch.data, dict) or "levels" not in batch.data:
                    raise self._stream_error(method, "unexpected intermediate batch")
                levels.extend(CommodityLevel.from_wire(row) for row in wire_array(batch.data["levels"]))
        raise self._stream_error(method, "missing final batch")

    def scan_item(
        self,
        item_id: int,
        *,
        item_level: int = 0,
        item_suffix: int = 0,
        battle_pet_species_id: int = 0,
        max_results: int = 100,
        idle_timeout: float = 15.0,
    ) -> list[ItemListing]:
        self._ensure_ready()
        params = {
            "item_id": item_id,
            "item_level": item_level,
            "item_suffix": item_suffix,
            "battle_pet_species_id": battle_pet_species_id,
            "max_results": max_results,
        }
        return self._scan_rows("scan.item", params, "listings", ItemListing.from_wire, idle_timeout)

    def scan_browse(
        self,
        search_text: str = "",
        *,
        filters: Sequence[int] | None = None,
        category: int | dict[str, int] | None = None,
        max_pages: int | None = 5,
        idle_timeout: float = 15.0,
    ) -> list[BrowseEntry]:
        """Read browse rows. With max_pages=None, require a complete native export."""
        self._ensure_ready()
        if max_pages == 0:
            raise ValueError("max_pages must be positive or None")
        params: dict[str, Any] = {"search_text": search_text, "max_pages": 0 if max_pages is None else max_pages}
        if filters is not None:
            params["filters"] = list(filters)
        if category is not None:
            params["category"] = category
        return self._scan_rows(
            "scan.browse", params, "results", BrowseEntry.from_wire, idle_timeout,
            require_complete="required" if max_pages is None else None,
        )

    def owned_list(self, *, refresh: bool = True, idle_timeout: float = 15.0) -> list[OwnedAuction]:
        self._ensure_ready()
        return self._scan_rows(
            "owned.list", {"refresh": refresh}, "auctions", OwnedAuction.from_wire, idle_timeout,
            require_complete="if_reported" if refresh else None,
        )

    def bids_list(self, *, refresh: bool = True, idle_timeout: float = 15.0) -> list[BidAuction]:
        self._ensure_ready()
        return self._scan_rows(
            "bids.list", {"refresh": refresh}, "auctions", BidAuction.from_wire, idle_timeout,
            require_complete="if_reported" if refresh else None,
        )

    def watch_start(
        self,
        items: Sequence[WatchItemSpec],
        *,
        interval_ms: int = 1050,
        diff_only: bool = False,
        heartbeat_ms: int = 10000,
        include_details: bool = True,
        idle_timeout: float = 30.0,
    ) -> WatchStartResult:
        self._ensure_ready()
        method = "watch.start"
        kinds = {"commodity": 0, "item": 1}
        # A full 64-entry manifest fits in 15 multipart uplink lines even at maximum field widths.
        wire_items = [
            [item.item_id, item.weight, kinds[item.kind], item.top_n,
             item.item_level, item.item_suffix, item.battle_pet_species_id]
            for item in items
        ]
        params = {
            "items": wire_items,
            "interval_ms": interval_ms,
            "diff_only": diff_only,
            "heartbeat_ms": heartbeat_ms,
            "include_details": include_details,
        }
        return WatchStartResult.from_wire(self._read_call(method, params, idle_timeout))

    def watch_stop(self, *, idle_timeout: float = 5.0) -> None:
        self._ensure_ready()
        self._read_call("watch.stop", {}, idle_timeout)

    def watch_status(self, *, idle_timeout: float = 3.0) -> WatchStatus:
        data = self._query("watch.status", idle_timeout=idle_timeout, auto_interactive=True, cache_policy="refresh")
        return WatchStatus.from_wire(data)

    def on_book_depth(self, callback: Callable[[BookDepth], None]) -> Callable[[StreamMessage], None]:
        self._ensure_auction_streams()

        def wrapped(message: StreamMessage) -> None:
            callback(BookDepth.from_wire(wire_array(message.data), seq=message.seq))

        return self._app.on_stream("book.depth")(wrapped)

    def on_scheduled_dump(
        self,
        callback: Callable[[ScheduledMarketDump], None],
        *,
        owner: str | None = None,
        on_error: Callable[[ScheduledDumpFailure], None] | None = None,
    ) -> Callable[[StreamMessage], None]:
        """Deliver only complete scheduled snapshots on the Bridge reader thread."""
        self._ensure_auction_streams()
        receiver = _ScheduledDumpReceiver(owner)

        def wrapped(message: StreamMessage) -> None:
            for result in receiver.receive(message.data):
                if isinstance(result, ScheduledMarketDump):
                    callback(result)
                elif on_error is not None:
                    on_error(result)

        return self._app.on_stream("dump.scheduled")(wrapped)

    def _ensure_auction_streams(self) -> None:
        from wow_domains.client import WowDomainsClient

        if isinstance(self._source, WowDomainsClient):
            self.check_subscription()
            self._source.enable_auction_streams()
        verify_client_subscription(self._client, self.namespace, self.capability_id, ("streams",))

    def on_lifecycle(
        self, callback: Callable[[AuctionLifecycleEvent], None]
    ) -> Callable[[EventMessage], None]:
        def wrapped(event: EventMessage) -> None:
            data = event.data
            callback(AuctionLifecycleEvent(
                kind=str(data["kind"]),
                reason=data.get("reason"),
                server_ts=optional_int(data.get("server_ts")),
                seq=event.seq,
                lost=event.lost,
            ))

        return self._on_event("auction.lifecycle", "ah.lifecycle", wrapped)

    def on_sold(self, callback: Callable[[AuctionSoldEvent], None]) -> Callable[[EventMessage], None]:
        def wrapped(event: EventMessage) -> None:
            data = event.data
            callback(AuctionSoldEvent(
                item_name=str(data["item_name"]),
                item_id=optional_int(data.get("item_id")),
                quantity=optional_int(data.get("quantity")),
                total_copper=optional_int(data.get("total_copper")),
                seq=event.seq,
                lost=event.lost,
                auction_id=optional_int(data.get("auction_id")),
            ))

        return self._on_event("auction.sold", "sold", wrapped)

    def on_outbid(self, callback: Callable[[AuctionOutbidEvent], None]) -> Callable[[EventMessage], None]:
        def wrapped(event: EventMessage) -> None:
            data = event.data
            callback(AuctionOutbidEvent(
                item_name=str(data.get("item_name", "")),
                auction_id=optional_int(data.get("auction_id")),
                item_id=optional_int(data.get("item_id")),
                kind=str(data.get("kind", "outbid")),
                seq=event.seq,
                lost=event.lost,
            ))

        return self._on_event("auction.outbid", "outbid", wrapped)

    def _read_call(self, method: str, params: dict[str, Any], idle_timeout: float) -> Any:
        response = self._action(method, params, idle_timeout=idle_timeout)
        if not response.ok:
            error = response.error or (response.data.get("error") if isinstance(response.data, dict) else "")
            raise DomainCallError(f"{self.namespace}.{method}", response.status, error or "", response.data)
        return response.data

    def _batches(self, method: str, params: dict[str, Any], idle_timeout: float) -> Iterator[StreamBatch]:
        expected_seq = 0
        try:
            with interactive_session(self._client):
                for batch in self._app.call_stream(method, params, idle_timeout=idle_timeout):
                    if batch.batch_seq != expected_seq:
                        raise self._stream_error(method, f"missing batch {expected_seq} (received {batch.batch_seq})")
                    yield batch
                    if batch.is_final:
                        return
                    expected_seq = (expected_seq + 1) % 65536
        except CallError as exc:
            error = exc.data.get("error") if isinstance(exc.data, dict) else None
            error = error or str(exc).removeprefix(f"{exc.status.value}: ")
            status = exc.status
            if status is ResponseStatus.FAILED:
                # HandleStreamCall's Fail only puts an error string on the wire.
                code = error.split(":", 1)[0].lower()
                if code in ("bad_params", "busy", "unreadable", "rejected"):
                    status = ResponseStatus(code)
            raise DomainCallError(f"{self.namespace}.{method}", status, error, exc.data) from exc

    def _scan_rows(
        self,
        method: str,
        params: dict[str, Any],
        row_key: str,
        decode_row: Callable[[Any], _Row],
        idle_timeout: float,
        *,
        require_complete: Literal["if_reported", "required"] | None = None,
    ) -> list[_Row]:
        rows: list[_Row] = []
        with closing(self._batches(method, params, idle_timeout)) as batches:
            for batch in batches:
                if batch.is_final:
                    self._verify_row_count(method, batch.data, "total_rows", len(rows))
                    complete = batch.data.get("complete")
                    if (require_complete == "required" and complete is not True) or (
                        require_complete == "if_reported" and complete is False
                    ):
                        raise DomainCallError(f"{self.namespace}.{method}", ResponseStatus.UNREADABLE, "incomplete list")
                    return rows
                rows.extend(decode_row(row) for row in wire_array(batch.data[row_key]))
        raise self._stream_error(method, "missing final batch")

    def _verify_row_count(self, method: str, summary: Any, key: str, actual: int) -> None:
        if not isinstance(summary, dict) or summary.get(key) != actual:
            raise self._stream_error(method, f"final {key} does not match the {actual} received rows")

    def _stream_error(self, method: str, message: str) -> DomainCallError:
        return DomainCallError(f"{self.namespace}.{method}", ResponseStatus.FAILED, message)
