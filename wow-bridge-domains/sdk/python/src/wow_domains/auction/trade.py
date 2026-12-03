"""Auction submissions and server settlement, correlated by order ID."""

from __future__ import annotations

from collections.abc import Callable, Iterator
from contextlib import contextmanager, nullcontext
from dataclasses import asdict, replace
from queue import Empty, Full, Queue
from threading import Lock
from typing import Any, Literal
from uuid import uuid4

from wow_bridge.types import CallError, EventMessage, ResponseStatus

from wow_domains.auction.types import TradeReceipt, TradeSettledEvent, optional_int
from wow_domains.base import ActionResult, CapabilityBase, ChannelDisabledError, DomainCallError, interactive_session


class TradeUncertainError(DomainCallError):
    """The final outcome must be reconciled using the original order ID."""

    def __init__(self, order_id: str, op: str, reason: str = "settlement was not observed") -> None:
        self.order_id = order_id
        self.op = op
        super().__init__(
            f"domain.auction.{op}", ResponseStatus.TIMEOUT_UNCERTAIN, reason,
            {"order_id": order_id, "op": op},
        )


class AuctionTrade(CapabilityBase):
    DOMAIN = "auction"
    CAPABILITY = "trade"
    REQUIRED_CHANNELS = ()

    def __init__(
        self,
        client: Any,
        *,
        check_on_init: bool = True,
        check_active: bool = True,
        require_core_hub: bool = False,
    ) -> None:
        super().__init__(
            client, check_on_init=check_on_init, check_active=check_active, require_core_hub=require_core_hub,
        )
        self._lock = Lock()
        self._listening = False
        self._pending: dict[tuple[str, str], set[Queue[TradeSettledEvent]]] = {}

    def buy_commodity(
        self,
        item_id: int,
        qty: int,
        max_unit_price: int,
        *,
        max_total_price: int | None = None,
        order_id: str | None = None,
        wait_settled: bool = True,
        idle_timeout: float = 12.0,
        settle_timeout: float = 12.0,
        allow_hardware_click: bool = False,
    ) -> TradeReceipt:
        self._ensure_ready()
        return self._submit(
            "buy.commodity",
            {
                "item_id": item_id,
                "qty": qty,
                "max_unit_price": max_unit_price,
                "max_total_price": max_total_price,
            },
            order_id, wait_settled, idle_timeout, settle_timeout, allow_hardware_click,
        )

    def buy_item(
        self,
        auction_id: int,
        expected_item_id: int,
        max_buyout: int,
        *,
        bid_amount: int | None = None,
        order_id: str | None = None,
        wait_settled: bool = True,
        idle_timeout: float = 12.0,
        settle_timeout: float = 12.0,
        allow_hardware_click: bool = False,
    ) -> TradeReceipt:
        self._ensure_ready()
        return self._submit(
            "buy.item",
            {
                "auction_id": auction_id,
                "expected_item_id": expected_item_id,
                "max_buyout": max_buyout,
                "bid_amount": bid_amount,
            },
            order_id, wait_settled, idle_timeout, settle_timeout, allow_hardware_click,
        )

    def post_commodity(
        self,
        bag: int | None,
        slot: int | None,
        expected_item_id: int,
        qty: int,
        unit_price: int,
        *,
        duration: Literal[1, 2, 3] = 2,
        min_unit_price: int = 1,
        order_id: str | None = None,
        wait_settled: bool = True,
        idle_timeout: float = 12.0,
        settle_timeout: float = 12.0,
        allow_hardware_click: bool = False,
    ) -> TradeReceipt:
        """Post from a specific slot or let the addon select one by item ID with two None values."""
        self._ensure_ready()
        if (bag is None) != (slot is None):
            raise ValueError("bag and slot must be supplied together")
        return self._submit(
            "post.commodity",
            {
                "bag": bag,
                "slot": slot,
                "expected_item_id": expected_item_id,
                "qty": qty,
                "unit_price": unit_price,
                "duration": duration,
                "min_unit_price": min_unit_price,
            },
            order_id, wait_settled, idle_timeout, settle_timeout, allow_hardware_click,
        )

    def post_item(
        self,
        bag: int | None,
        slot: int | None,
        expected_item_id: int,
        qty: int,
        buyout: int,
        *,
        bid: int | None = None,
        duration: Literal[1, 2, 3] = 2,
        min_buyout: int = 1,
        order_id: str | None = None,
        wait_settled: bool = True,
        idle_timeout: float = 12.0,
        settle_timeout: float = 12.0,
        allow_hardware_click: bool = False,
    ) -> TradeReceipt:
        """Post from a specific slot or let the addon select one by item ID with two None values."""
        self._ensure_ready()
        if (bag is None) != (slot is None):
            raise ValueError("bag and slot must be supplied together")
        return self._submit(
            "post.item",
            {
                "bag": bag,
                "slot": slot,
                "expected_item_id": expected_item_id,
                "qty": qty,
                "buyout": buyout,
                "bid": bid,
                "duration": duration,
                "min_buyout": min_buyout,
            },
            order_id, wait_settled, idle_timeout, settle_timeout, allow_hardware_click,
        )

    def cancel(
        self,
        auction_id: int,
        *,
        expected_item_id: int | None = None,
        order_id: str | None = None,
        wait_settled: bool = True,
        idle_timeout: float = 12.0,
        settle_timeout: float = 12.0,
        allow_hardware_click: bool = False,
    ) -> TradeReceipt:
        self._ensure_ready()
        return self._submit(
            "cancel", {"auction_id": auction_id, "expected_item_id": expected_item_id},
            order_id, wait_settled, idle_timeout, settle_timeout, allow_hardware_click,
        )

    def on_trade_settled(
        self, callback: Callable[[TradeSettledEvent], None]
    ) -> Callable[[EventMessage], None]:
        def wrapped(event: EventMessage) -> None:
            callback(TradeSettledEvent.from_wire(event.data, seq=event.seq, lost=event.lost))

        return self._on_event("auction.trade_settled", "trade.settled", wrapped)

    def _submit(
        self,
        op: str,
        params: dict[str, Any],
        order_id: str | None,
        wait_settled: bool,
        idle_timeout: float,
        settle_timeout: float,
        allow_hardware_click: bool,
    ) -> TradeReceipt:
        order_id = uuid4().hex if order_id is None else order_id
        params = {key: value for key, value in params.items() if value is not None}
        params["order_id"] = order_id

        if idle_timeout <= 0 or (wait_settled and settle_timeout <= 0):
            raise ValueError("auction trade timeouts must be positive")

        is_quote = op == "buy.commodity"
        quote_lease = interactive_session(self._client) if is_quote else nullcontext()
        with self._settlement_waiter(order_id, op, wait_settled) as waiter:
            with quote_lease:
                method = "buy.commodity.quote" if is_quote else op
                if is_quote:
                    result = self._commodity_quote(params, idle_timeout)
                else:
                    result = self._action(
                        method, params, idle_timeout=idle_timeout, allow_hardware_click=allow_hardware_click,
                    )

                data = result.data
                if result.ok and isinstance(data, dict) and data.get("submitted") is False:
                    token_key = "quote_token" if is_quote else "confirm_token"
                    if is_quote or (op.startswith("post.") and data.get("needs_confirm") is True):
                        token = data.get(token_key)
                        if data.get("order_id", order_id) != order_id or not isinstance(token, str) or not token:
                            raise DomainCallError(f"{self.namespace}.{method}", ResponseStatus.FAILED, "invalid confirmation")
                        method = f"{op}.confirm"
                        result = self._action(
                            method, {token_key: token, "order_id": order_id},
                            idle_timeout=idle_timeout, allow_hardware_click=allow_hardware_click,
                        )
            return self._receipt(method, op, order_id, result, waiter, settle_timeout)

    def _commodity_quote(self, params: dict[str, Any], idle_timeout: float) -> ActionResult:
        try:
            for batch in self._app.call_stream("buy.commodity.quote", params, idle_timeout=idle_timeout):
                if batch.is_final and batch.batch_seq == 0 and isinstance(batch.data, dict):
                    data = batch.data
                    if "quote_token" in data and "submitted" not in data:
                        data = {**data, "submitted": False}
                    return ActionResult(True, ResponseStatus.OK, data)
                break
        except CallError as exc:
            data = exc.data
            error = data.get("error") if isinstance(data, dict) else None
            error = error or str(exc).removeprefix(f"{exc.status.value}: ")
            status = exc.status
            if status is ResponseStatus.FAILED:
                code = error.split(":", 1)[0].lower()
                if code in ("bad_params", "busy", "unreadable", "rejected", "timeout_uncertain"):
                    status = ResponseStatus(code)
            return ActionResult(False, status, data, error)
        return ActionResult(False, ResponseStatus.FAILED, error="invalid quote response")

    def _receipt(
        self,
        method: str,
        op: str,
        order_id: str,
        result: ActionResult,
        waiter: Queue[TradeSettledEvent] | None,
        settle_timeout: float,
    ) -> TradeReceipt:
        data = result.data if isinstance(result.data, dict) else {}
        submitted = data.get("submitted") is True
        uncertain_reason = None
        if result.is_timeout_uncertain:
            uncertain_reason = result.error or "submission response timed out"
        elif result.ok and (not submitted or data.get("order_id") != order_id or data.get("op", op) != op):
            uncertain_reason = f"invalid submission receipt from {method}"
            data = {}
            submitted = False
        if uncertain_reason is not None and waiter is None:
            raise TradeUncertainError(order_id, op, uncertain_reason)

        receipt = TradeReceipt(
            **asdict(result), order_id=order_id, op=op, submitted=submitted,
            item_id=optional_int(data.get("item_id")),
            auction_id=optional_int(data.get("auction_id")),
            qty=optional_int(data.get("qty")),
            unit_price=optional_int(data.get("unit_price")),
            total_price=optional_int(data.get("total_price")),
        )
        if not submitted and uncertain_reason is None:
            return receipt

        settled = None
        if isinstance(data.get("settled"), dict):
            candidate = TradeSettledEvent.from_wire(data["settled"])
            if (candidate.order_id, candidate.op) == (order_id, op):
                settled = candidate
        if settled is None and waiter is not None:
            try:
                settled = waiter.get(timeout=settle_timeout)
            except Empty as exc:
                raise TradeUncertainError(order_id, op, uncertain_reason or "settlement was not observed") from exc

        if settled is None:
            return receipt
        if settled.reason and settled.reason.split(":", 1)[0] == "TIMEOUT_UNCERTAIN":
            raise TradeUncertainError(order_id, op, settled.reason)
        return replace(
            receipt, ok=settled.ok, status=ResponseStatus.OK if settled.ok else ResponseStatus.FAILED,
            error=settled.reason, submitted=True, settled=settled,
            item_id=settled.item_id if settled.item_id is not None else receipt.item_id,
            auction_id=settled.auction_id if settled.auction_id is not None else receipt.auction_id,
            qty=settled.qty if settled.qty is not None else receipt.qty,
            unit_price=settled.unit_price if settled.unit_price is not None else receipt.unit_price,
            total_price=settled.total_price if settled.total_price is not None else receipt.total_price,
        )

    @contextmanager
    def _settlement_waiter(
        self, order_id: str, op: str, wait: bool,
    ) -> Iterator[Queue[TradeSettledEvent] | None]:
        if not wait:
            yield None
            return
        if not self._adapter.include_events:
            raise ChannelDisabledError("events", "include_events", self.capability_id)
        key = (order_id, op)
        waiter: Queue[TradeSettledEvent] = Queue(maxsize=1)
        with self._lock:
            if not self._listening:
                self._on_event("auction.trade_settled", "trade.settled", self._dispatch_settlement)
                self._listening = True
            self._pending.setdefault(key, set()).add(waiter)
        try:
            yield waiter
        finally:
            with self._lock:
                pending = self._pending[key]
                pending.remove(waiter)
                if not pending:
                    del self._pending[key]

    def _dispatch_settlement(self, message: EventMessage) -> None:
        settled = TradeSettledEvent.from_wire(message.data, seq=message.seq, lost=message.lost)
        with self._lock:
            for waiter in self._pending.get((settled.order_id, settled.op), ()):
                try:
                    waiter.put_nowait(settled)
                except Full:
                    pass
