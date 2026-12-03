"""`domain.auction` facade for auction house capabilities."""

from __future__ import annotations

from typing import Any

from wow_domains.auction.read import AuctionRead
from wow_domains.auction.scheduled_dump import ScheduledDumpFailure, ScheduledMarketDump
from wow_domains.auction.trade import AuctionTrade, TradeUncertainError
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
    ItemKey,
    ItemListing,
    MarketDumpItem,
    MarketDumpRawRow,
    MarketDumpResult,
    OwnedAuction,
    PriceTier,
    TradeReceipt,
    TradeSettledEvent,
    WatchItemSpec,
    WatchStartResult,
    WatchStatus,
)
from wow_domains.base import DomainBase


class AuctionDomain(DomainBase):
    DOMAIN = "auction"

    def __init__(
        self,
        client: Any,
        *,
        check_on_init: bool = True,
        check_active: bool = True,
        require_core_hub: bool = False,
    ) -> None:
        super().__init__(
            client,
            check_on_init=check_on_init,
            check_active=check_active,
            require_core_hub=require_core_hub,
        )
        self._read: AuctionRead | None = None
        self._trade: AuctionTrade | None = None

    @property
    def read(self) -> AuctionRead:
        if self._read is None:
            self._read = AuctionRead(
                self._source,
                check_on_init=self._check_on_init,
                check_active=self._check_active,
                require_core_hub=self._require_core_hub,
            )
        return self._read

    @property
    def trade(self) -> AuctionTrade:
        if self._trade is None:
            self._trade = AuctionTrade(
                self._source,
                check_on_init=self._check_on_init,
                check_active=self._check_active,
                require_core_hub=self._require_core_hub,
            )
        return self._trade


__all__ = [
    "AuctionDomain",
    "AuctionLifecycleEvent",
    "AuctionOutbidEvent",
    "AuctionRead",
    "AuctionSoldEvent",
    "AuctionStatusState",
    "AuctionTrade",
    "BidAuction",
    "BookDepth",
    "BrowseEntry",
    "CommodityLevel",
    "CommodityQuote",
    "ItemKey",
    "ItemListing",
    "MarketDumpItem",
    "MarketDumpRawRow",
    "MarketDumpResult",
    "OwnedAuction",
    "PriceTier",
    "ScheduledDumpFailure",
    "ScheduledMarketDump",
    "TradeReceipt",
    "TradeSettledEvent",
    "TradeUncertainError",
    "WatchItemSpec",
    "WatchStartResult",
    "WatchStatus",
]
