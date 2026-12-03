"""Exercise the auction form through the Overlay and the real read facade."""

from dataclasses import replace
from threading import Event
from time import monotonic

import pytest

pytest.importorskip("PySide6")

from PySide6.QtTest import QTest
from PySide6.QtWidgets import QApplication, QLineEdit, QSpinBox
from helpers import FakeExtBridgeClient
from wow_bridge.types import CallError, CodecKind, DaemonStatus, ResponseStatus, StreamBatch

from wow_domains.client import WowDomainsClient
from wow_domains.tools import overlay


class _Foreground:
    current = False
    restore_attempts = 0

    def observe(self, foreground_ok):
        pass

    def is_foreground(self):
        return self.current

    def restore(self, overlay_hwnd):
        self.restore_attempts += 1
        return False


@pytest.fixture
def auction_overlay(monkeypatch):
    monkeypatch.setenv("QT_QPA_PLATFORM", "offscreen")
    qt_app = QApplication.instance() or QApplication([])
    client = FakeExtBridgeClient(
        include_state=False, include_events=False, include_streams=False, include_glyph=False,
    )
    client.connected = False
    client.set_hub(loaded_domains=["auction"], active_caps=["auction.read"])
    client.set_state("domain.auction", "status", {"open": True, "implemented": True})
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
        window.show()
        qt_app.processEvents()
        try:
            yield window, client, focus
        finally:
            window.close()


def _fill_commodity(window):
    form = window._auction_form
    field = form._pages["scan_commodity"].findChild(QLineEdit)
    QTest.keyClicks(field, "2447")
    form._submit_button.click()


def _wait_for_completion(window):
    deadline = monotonic() + 2
    while window._auction_future is not None and monotonic() < deadline:
        QTest.qWait(10)
        window._refresh_all()
    assert window._auction_future is None


def test_query_waits_for_fresh_game_focus_then_renders_result(auction_overlay):
    window, client, focus = auction_overlay
    started, respond = Event(), Event()
    sellers = ["SellerOne With A Long Character Name"] * 5

    def stream(method, params, **kwargs):
        assert method == "scan.commodity"
        assert params == {"item_id": 2447, "max_tiers": 50, "include_details": True}
        started.set()
        assert respond.wait(1)
        yield StreamBatch(0, False, CodecKind.MINIPACK, b"", {"levels": [[120, 6, 201, 5, sellers, 20]]})
        yield StreamBatch(1, True, CodecKind.MINIPACK, b"", [2447, 100, 6, [[120, 6]], 1, True])

    client.app("domain.auction").call_stream = stream
    try:
        _fill_commodity(window)
        assert focus.restore_attempts == 1 and not started.is_set()
        focus.current = True
        window._refresh_all()  # Cached foreground telemetry can precede the focus handoff.
        assert window._auction_future is None
        assert not client.control_actions
        client.report = replace(client.report)
        window._refresh_all()
        assert started.wait(1)
        assert not window._auction_form._submit_button.isEnabled()
    finally:
        respond.set()
    _wait_for_completion(window)
    assert window._auction_model.rowCount() == 1
    assert window._auction_model.index(0, 0).data() == "0g 01s 20c"
    assert window._auction_model.index(0, 2).data() == "20 秒"
    assert window._auction_model.index(0, 4).data() == "、".join(sellers)
    table = window._auction_table
    assert table.columnViewportPosition(3) + table.columnWidth(3) <= table.viewport().width()
    assert table.columnWidth(4) <= 140
    assert "2447" in window._auction_message.text()
    assert window._auction_form._submit_button.isEnabled()
    assert client.session_ops == ["acquire_interactive", "release_interactive"]
    assert not client.control_actions


def test_failed_query_reports_error_and_preserves_already_interactive_mode(auction_overlay):
    window, client, focus = auction_overlay
    client.report = replace(client.report, uplink_mode="interactive")
    focus.current = True

    def broken_stream(*args, **kwargs):
        raise CallError(ResponseStatus.UNREADABLE, "UNREADABLE:ah_closed")

    client.app("domain.auction").call_stream = broken_stream
    _fill_commodity(window)
    _wait_for_completion(window)
    assert "ah_closed" in window._auction_message.text()
    assert client.report.uplink_mode == "interactive"
    assert not client.control_actions
    assert window._auction_form._submit_button.isEnabled()


def test_dump_reports_native_progress_and_localizes_response_timeout(auction_overlay):
    window, client, focus = auction_overlay
    for stage, processed, total, label in (
        (1, 0, 0, "排队等待发送"),
        (2, 0, 0, "等待游戏返回"),
        (3, 1200, 462285, "处理挂单 · 原始挂单 1,200/462,285 条"),
        (4, 462285, 462285, "发送结果 · 原始挂单 462,285/462,285 条"),
    ):
        client.set_state("domain.auction", "status", {
            "open": True, "busy": True, "implemented": True, "busy_op": 1,
            "dump_phase": stage, "dump_processed": processed, "dump_total": total,
        })
        window._refresh_all()
        assert label in window._ah_lbl.text()

    def broken_dump(method, _params, **_kwargs):
        assert method == "dump.market"
        raise CallError(ResponseStatus.FAILED, "TIMEOUT:replicate_response")

    focus.current = True
    client.app("domain.auction").call_stream = broken_dump
    form = window._auction_form
    form._method.setCurrentIndex(form._method.findData("dump_market"))
    form._submit_button.click()
    _wait_for_completion(window)
    assert window._auction_message.text() == "全量快照失败 · 等待游戏返回全量复制数据超时。"


def test_full_browse_option_requests_all_pages(auction_overlay):
    window, client, focus = auction_overlay
    client.report = replace(client.report, uplink_mode="interactive")
    focus.current = True
    form = window._auction_form
    form._method.setCurrentIndex(form._method.findData("scan_browse"))
    pages = form._pages["scan_browse"].findChild(QSpinBox)
    pages.setValue(0)
    assert pages.text() == "全部"

    def stream(method, params, **kwargs):
        assert method == "scan.browse" and params == {"search_text": "", "max_pages": 0}
        yield StreamBatch(0, True, CodecKind.MINIPACK, b"", {"total_rows": 0, "complete": True})

    client.app("domain.auction").call_stream = stream
    form._submit_button.click()
    _wait_for_completion(window)
    assert "共 0 条" in window._auction_message.text()


def test_latest_watch_book_displays_readonly_details(auction_overlay):
    window, client, _ = auction_overlay
    client.set_state("domain.auction", "status", {
        "open": True, "implemented": True, "watching": True, "watch_cycle_len": 2,
        "watch_cursor": 1, "watch_round": 1,
    })
    client.emit_stream(
        "domain.auction", "book.depth",
        [2447, 0, 100, 1, 6, True, [[120, 6]], [[120, 6, 201, 1, ["Seller"], 20]]],
    )
    window._refresh_all()
    assert window._auction_show_book.isVisible()
    window._auction_show_book.click()
    assert window._auction_model.index(0, 2).data() == "20 秒"
    assert window._auction_model.index(0, 4).data() == "Seller"
    assert "第 1 轮" in window._auction_message.text()
    assert not client.control_actions
