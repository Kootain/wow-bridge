"""Exercise the trade tab, asynchronous SDK settlement, and the uplink mode lifecycle."""

from dataclasses import replace
from threading import Event
from time import monotonic

import pytest

pytest.importorskip("PySide6")

from PySide6.QtTest import QTest
from PySide6.QtWidgets import QApplication
from helpers import FakeExtBridgeClient
from wow_bridge.types import CallError, CallResponse, CodecKind, DaemonStatus, ResponseStatus, StreamBatch

from wow_domains.client import WowDomainsClient
from wow_domains.tools import overlay


NS = "domain.auction"


class _Foreground:
    def __init__(self):
        self.in_game = False
        self.restore_attempts = 0

    def observe(self, _foreground_ok):
        pass

    def is_foreground(self):
        return self.in_game

    def restore(self, _overlay_hwnd):
        self.restore_attempts += 1
        return False


@pytest.fixture
def trade_overlay(monkeypatch):
    monkeypatch.setenv("QT_QPA_PLATFORM", "offscreen")
    app = QApplication.instance() or QApplication([])
    client = FakeExtBridgeClient(
        include_state=False, include_events=False, include_streams=False, include_glyph=False,
    )
    client.connected = False
    client.set_hub(
        loaded_domains=["auction"], active_caps=["auction.read", "auction.trade"], ui={"ah": True},
    )
    client.set_state(NS, "status", {"open": True, "implemented": True})
    client.report = DaemonStatus(lock_state="locked", foreground_ok=True, uplink_mode="readonly")
    client.status = lambda: client.report
    focus = _Foreground()
    monkeypatch.setattr(overlay, "WowForeground", lambda: focus)
    monkeypatch.setattr("wow_domains.client.WowBridgeClient", lambda **_kwargs: client)
    with WowDomainsClient(domains=["*"]) as domains:
        window = overlay.DomainOverlayWindow(domains)
        window._refresh_timer.stop()
        window._hit_timer.stop()
        window._switch_tab(window.TABS.index("Auction"))
        tabs = window._auction_actions_tabs
        tabs.setCurrentWidget(window._auction_trade_form)
        window.show()
        app.processEvents()
        try:
            yield window, client, focus
        finally:
            window.close()


def _response(payload):
    return CallResponse(ResponseStatus.OK, CodecKind.MINIPACK, b"", payload)


def _finish(window):
    deadline = monotonic() + 2
    while (window._auction_future is not None or window._auction_request is not None) and monotonic() < deadline:
        QTest.qWait(10)
        window._refresh_all()
    assert window._auction_request is None and window._auction_future is None


@pytest.mark.parametrize(
    "operation, rpc, params, token_field",
    [
        pytest.param("buy_commodity", "buy.commodity", {
            "item_id": 21, "qty": 2, "max_unit_price": 350, "max_total_price": 700,
        }, "quote_token", id="buy-commodity"),
        pytest.param("buy_item", "buy.item", {
            "auction_id": 42, "expected_item_id": 21, "max_buyout": 550, "bid_amount": None,
        }, None, id="buy-item"),
        pytest.param("buy_item", "buy.item", {
            "auction_id": 42, "expected_item_id": 21, "max_buyout": 550, "bid_amount": 500,
        }, None, id="bid-item"),
        pytest.param("post_commodity", "post.commodity", {
            "bag": 0, "slot": 3, "expected_item_id": 21, "qty": 4, "unit_price": 600,
            "duration": 3, "min_unit_price": 300,
        }, "confirm_token", id="post-commodity"),
        pytest.param("post_item", "post.item", {
            "bag": 1, "slot": 2, "expected_item_id": 21, "qty": 1, "buyout": 800, "bid": 300,
            "duration": 1, "min_buyout": 500,
        }, "confirm_token", id="post-item"),
        pytest.param("post_commodity", "post.commodity", {
            "bag": None, "slot": None, "expected_item_id": 21, "qty": 4, "unit_price": 600,
            "duration": 3, "min_unit_price": 300,
        }, "confirm_token", id="post-commodity-by-id"),
        pytest.param("post_item", "post.item", {
            "bag": None, "slot": None, "expected_item_id": 21, "qty": 1, "buyout": 800, "bid": 300,
            "duration": 1, "min_buyout": 500,
        }, "confirm_token", id="post-item-by-id"),
        pytest.param("cancel", "cancel", {
            "auction_id": 42, "expected_item_id": 21,
        }, None, id="cancel"),
    ],
)
def test_trade_dispatch_waits_for_matching_settlement(trade_overlay, operation, rpc, params, token_field):
    window, client, focus = trade_overlay
    form = window._auction_trade_form
    submitted = Event()
    requests = []
    token = "trade-confirmation-token"

    def finish_request(method, rpc_params):
        channel, payload = client.recorded_ext_requests[-1]
        assert channel == "domain.action" and payload["auto_interactive"]
        requests.append((method, dict(rpc_params)))
        order_id = rpc_params["order_id"]
        submitted.set()
        return _response({"submitted": True, "order_id": order_id, "op": rpc})

    def prepare(method, rpc_params, **_kwargs):
        assert "acquire_interactive" in client.session_ops
        requests.append((method, dict(rpc_params)))
        data = {
            "quote_token": token, "order_id": rpc_params["order_id"], "unit_price": 300, "total_price": 600,
        } if rpc == "buy.commodity" else {"order_id": rpc_params["order_id"], "write_token": "write-permit"}
        yield StreamBatch(0, True, CodecKind.MINIPACK, b"", data)

    def post(rpc_params, _kwargs):
        channel, payload = client.recorded_ext_requests[-1]
        assert channel == "domain.action" and payload["auto_interactive"]
        requests.append((rpc, dict(rpc_params)))
        return _response({
            "needs_confirm": True, "confirm_token": token, "submitted": False, "order_id": rpc_params["order_id"],
        })

    client.app(NS).call_stream = prepare
    if rpc != "buy.commodity" and token_field:
        client._call_handlers[(NS, rpc)] = post
    final_method = f"{rpc}.confirm" if token_field else rpc
    client._call_handlers[(NS, final_method)] = lambda rpc_params, _kwargs: finish_request(final_method, rpc_params)

    form._method.setCurrentIndex(form._method.findData(operation))
    if operation in form._locations:
        form._locations[operation].setChecked(params.get("bag") is not None)
    for name, value in params.items():
        if name == "duration":
            duration = form._durations[operation]
            duration.setCurrentIndex(duration.findData(value))
        elif value is not None:
            form._fields[operation][name].setText(str(value))
    form._submit_button.click()
    assert focus.restore_attempts == 1
    assert not submitted.is_set()
    assert not form._submit_button.isEnabled()
    focus.in_game = True
    window._refresh_all()
    assert not submitted.is_set()
    assert not client.control_actions

    client.report = replace(client.report)
    window._refresh_all()
    assert submitted.wait(1)

    order_id = requests[-1][1]["order_id"]
    assert isinstance(order_id, str) and order_id
    try:
        initial_method = "buy.commodity.quote" if rpc == "buy.commodity" else rpc
        initial_params = {**{k: v for k, v in params.items() if v is not None}, "order_id": order_id}
        if rpc == "buy.commodity":
            initial_params["prepare_hardware"] = True
            expected = [(initial_method, initial_params)]
        else:
            expected = [
                ("trade.prepare", {**initial_params, "op": rpc}),
                (initial_method, {**initial_params, "write_token": "write-permit"}),
            ]
        if token_field:
            expected.append((final_method, {token_field: token, "order_id": order_id}))
        assert requests == expected

        form.submitted.emit("cancel", {"auction_id": 789})
        window._auction_form.submitted.emit("scan_commodity", {"item_id": 21})
        client.emit_domain_event(
            "auction.trade_settled", "trade",
            {"order_id": f"other-{order_id}", "op": rpc, "ok": False},
        )
        window._refresh_all()
        assert requests == expected
        assert window._auction_future is not None and not window._auction_future.done()
        assert not form._submit_button.isEnabled()
        assert not client.control_actions
    finally:
        client.emit_domain_event(
            "auction.trade_settled", "trade",
            {"order_id": order_id, "op": rpc, "ok": True, "auction_id": 42},
        )
    _finish(window)
    assert order_id in window._auction_message.text()
    assert form._submit_button.isEnabled()
    assert not client.control_actions


def test_inactive_trade_tab_keeps_readonly_without_sending(trade_overlay):
    window, client, focus = trade_overlay
    client.set_hub(loaded_domains=["auction"], active_caps=["auction.read"], ui={"ah": True})
    focus.in_game = True
    window._auction_trade_form.submitted.emit("cancel", {"auction_id": 42})

    assert window._auction_request is None and window._auction_future is None
    assert "auction.trade" in window._auction_message.text()
    assert not client.recorded_calls
    assert not client.control_actions


def test_trade_requires_open_auction_house(trade_overlay):
    window, client, focus = trade_overlay
    client.set_hub(loaded_domains=["auction"], active_caps=["auction.trade"], ui={"ah": False})
    focus.in_game = True
    window._auction_trade_form.submitted.emit("cancel", {"auction_id": 42})

    assert window._auction_request is None and window._auction_future is None
    assert "打开拍卖行" in window._auction_message.text()
    assert not client.recorded_calls
    assert not client.control_actions


def test_uncertain_settlement_shows_order_without_retry(trade_overlay):
    window, client, focus = trade_overlay
    client.set_hub(loaded_domains=["auction"], active_caps=["auction.trade"], ui={"ah": True})
    focus.in_game = True

    def cancel(rpc_params, _kwargs):
        order_id = rpc_params["order_id"]
        client.emit_domain_event("auction.trade_settled", "trade", {
            "order_id": order_id, "op": "cancel", "ok": False, "reason": "TIMEOUT_UNCERTAIN:auction_error_2",
        })
        return _response({"submitted": True, "order_id": order_id, "op": "cancel"})

    client._call_handlers[(NS, "cancel")] = cancel
    def legacy_prepare(*_args, **_kwargs):
        raise CallError(ResponseStatus.NO_HANDLER, "unknown stream call")

    client.app(NS).call_stream = legacy_prepare
    window._auction_trade_form.submitted.emit("cancel", {"auction_id": 42})
    _finish(window)

    [(namespace, method, params, _kwargs)] = client.recorded_calls
    assert (namespace, method, params["auction_id"]) == (NS, "cancel", 42)
    message = window._auction_message.text()
    assert params["order_id"] in message
    assert "TIMEOUT_UNCERTAIN" in message or "未确认" in message or "不确定" in message
    assert not client.control_actions

    client.set_hub(loaded_domains=["auction"], active_caps=["auction.read", "auction.trade"], ui={"ah": True})
    client.mock_query(NS, "watch.status", {"watching": False})
    window._auction_actions_tabs.setCurrentWidget(window._auction_form)
    window._auction_form.submitted.emit("watch_status", {})
    _finish(window)
    assert window._auction_message.text() == "盯盘未开启"
    window._auction_actions_tabs.setCurrentWidget(window._auction_trade_form)
    assert window._auction_message.text() == message
