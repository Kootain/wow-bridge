"""Offscreen coverage for the domain inspector's tabs, input modes and live Core view."""

from types import SimpleNamespace

import pytest

pytest.importorskip("PySide6")

from PySide6.QtCore import QPoint
from PySide6.QtWidgets import QApplication
from helpers import FakeExtBridgeClient
from wow_bridge.types import ChannelMetrics, DaemonStatus

from wow_domains.client import WowDomainsClient
from wow_domains.tools import overlay


@pytest.fixture
def inspector(monkeypatch):
    monkeypatch.setenv("QT_QPA_PLATFORM", "offscreen")
    app = QApplication.instance() or QApplication([])
    bridge = FakeExtBridgeClient(
        include_state=False, include_events=False, include_streams=False, include_glyph=False,
    )
    bridge.connected = False
    monkeypatch.setattr("wow_domains.client.WowBridgeClient", lambda **_kwargs: bridge)
    monkeypatch.setattr(overlay, "WowForeground", lambda: SimpleNamespace(
        observe=lambda _ok: None, is_foreground=lambda: False, restore=lambda _hwnd: None,
    ))
    with WowDomainsClient(domains=["*"], role="overlay") as client:
        window = overlay.DomainOverlayWindow(client)
        window._refresh_timer.stop()
        window._hit_timer.stop()
        window.show()
        app.processEvents()
        try:
            yield window, bridge
        finally:
            window.close()


def test_five_tabs_and_three_click_modes(inspector, monkeypatch):
    window, bridge = inspector
    assert not bridge._sub_cfg["include_streams"]
    assert not bridge._stream_cbs
    flags = []
    cursor = QPoint()
    monkeypatch.setattr(overlay, "_IS_WIN", True)
    monkeypatch.setattr(overlay, "QCursor", SimpleNamespace(pos=lambda: cursor))
    monkeypatch.setattr(overlay, "_apply_win32_overlay_flags", lambda _, through, focus: flags.append((through, focus)))
    for mode in (overlay.ClickMode.SMART, overlay.ClickMode.FULL, overlay.ClickMode.INTERACTIVE):
        assert window._click_mode is mode
        for index, tab in enumerate(window.TABS):
            window._switch_tab(index)
            page = window._stack.currentWidget()
            cursor = page.mapToGlobal(page.rect().center())
            window._sync_window_flags()
            assert flags[-1][0] == (mode is overlay.ClickMode.FULL or (
                mode is overlay.ClickMode.SMART and tab != "Auction"
            ))
            assert window._stack.currentIndex() == index
            assert window._tab_buttons[index].property("active")
            window._refresh_all()
        window._cycle_click_mode()
    assert window._click_mode is overlay.ClickMode.SMART
    assert bridge._sub_cfg["namespaces"] == ["domain.auction"]
    assert bridge._sub_cfg["include_streams"] and not bridge._sub_cfg["include_events"]
    assert len(bridge._stream_cbs[("domain.auction", "book.depth")]) == 1


def test_core_updates_from_domain_deltas_without_hub(inspector):
    window, bridge = inspector
    window._switch_tab(0)
    bridge.status = lambda: DaemonStatus(lock_state="locked", metrics=ChannelMetrics(glyph_available=True))
    bridge.set_state("domain.core", "external_clients", [{
        "client_id": 23, "client_name": "worker <watch>", "role": "script",
        "bound_apps": ["demo.phase1"], "subscribed_domains": ["core", "inventory"],
    }])
    bridge.set_state("domain.core", "write_lock", {
        "holder_client_id": 23, "holder_name": "worker <watch>", "queue_len": 2, "interactive_refs": 3,
    })
    bridge.emit_domain_event("core.app_changed", "registry", {
        "app_id": "demo.phase1", "from": "STOPPED", "to": "RUNNING",
    })
    window._refresh_all()
    assert "Glyph ON" in window._lbl_link.text()
    assert "等待 domain.core" in window._core_status.text()
    assert "#23 worker &lt;watch&gt;</b> · script" in window._core_clients.text()
    assert "demo.phase1" in window._core_clients.text()
    assert "core, inventory" in window._core_clients.text()
    assert "等待队列 2 · Interactive 引用 3" in window._core_write_lock.text()
    assert "demo.phase1 STOPPED→RUNNING" in window._core_events.text()

    bridge.set_state("domain.core", "external_clients", [])
    bridge.set_state("domain.core", "write_lock", {
        "holder_client_id": None, "holder_name": None, "queue_len": 0, "interactive_refs": 0,
    })
    window._refresh_all()
    assert window._core_clients.text() == "暂无外部客户端"
    assert "持锁客户端 空闲" in window._core_write_lock.text()


def test_high_level_event_feeds_keep_decoded_values_and_sequence(inspector):
    window, bridge = inspector
    bridge.emit_domain_event("combat.cast", "casting", {
        "unit": "player", "kind": "start", "spell_id": 4, "spell_name": "<Fire>",
    })
    bridge.emit_domain_event("inventory.loot_item", "loot", {"item_id": 5, "count": 2}, seq=7, lost=1)
    assert "[player] <b>start</b> &lt;Fire&gt;(4)" in window._cast_log[0].text
    assert "item=5 x2 (seq=7, lost=1)" in window._inv_log[0].text
