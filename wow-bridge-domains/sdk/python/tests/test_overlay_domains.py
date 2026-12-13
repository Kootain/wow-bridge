"""Offscreen coverage for the domain inspector's tabs, input modes and live Core view."""

import json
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


def test_raid_tab_renders_boss_group_events_and_wildcard_log(inspector):
    window, bridge = inspector
    assert "Raid" in window.TABS
    raid_idx = window.TABS.index("Raid")
    window._switch_tab(raid_idx)

    bridge.set_state("domain.core", "hub", {
        "schema_ver": 1,
        "character": "Kootain Sundowner",
        "realm": "Forever",
        "combat": True,
        "ui": {},
        "loaded_domains": ["core", "world", "combat", "social"],
        "apps": {},
        "active_caps": ["world.zone", "combat.boss", "combat.log", "combat.events", "social.group"],
    })
    bridge.set_state("domain.world", "zone", {
        "zone": "黑石山", "subzone": "黑石塔上层", "map_id": 229,
        "instance_name": "黑石塔", "instance_type": "raid", "difficulty_id": 9,
        "resting": False, "indoors": True, "in_instance": True,
    })
    bridge.set_state("domain.combat", "log", {
        "enabled": True, "filter_index": 3, "filter_name": "Raid",
        "enabled_events_count": 14, "unit_icons": False, "timestamp": False, "full_text": False,
        "unit_braces": True, "spell_braces": True, "item_braces": True,
        "dropped_in_addon": 0, "queue_depth": 35, "queue_peak": 60, "queue_lag_ms": 260,
        "e2e_lag_ms": 290, "e2e_lag_p95_ms": 340, "lines_per_sec": 120, "lost_total": 0,
        "congestion": "elevated", "last_seq": 42, "available": True, "complete": True,
    })
    bridge.set_state("domain.combat", "boss", {
        "available": True, "complete": True, "wow_ms": 100500,
        "bosses": [{
            "unit": "boss1", "index": 1, "exists": True, "dead": False,
            "name": "达基萨斯将军", "target_name": "Kootain Sundowner",
            "hp": 120000, "hp_max": 200000, "power": 5000, "power_max": 10000, "power_type": 0,
            "casting": {
                "kind": "cast", "spell_name": "烈焰冲击",
                "remaining_sec": 1.8, "remaining_text": "1.8s", "not_interruptible": True,
            },
            "buffs": {"available": True, "complete": True, "entries": [{"name": "激怒", "stacks": 2, "remaining_text": "8s"}]},
            "debuffs": {"available": True, "complete": True, "entries": [{"name": "破甲", "stacks": 5, "remaining_text": "24s"}]},
        }],
    })
    bridge.set_state("domain.social", "group", {
        "in_group": True, "in_raid": True, "size": 2,
        "is_leader": True, "is_assistant": False, "roster_rev": 3, "roster_synced": True,
        "updated_wow_ms": 100000,
        "raid_targets": {"raid1": 8, "nameplate3": 5},
        "marked_units": [
            {"icon": 5, "unit": "nameplate3", "name": "图萨丁暗影法师", "hostile": True, "dead": False, "hp": 8000, "hp_max": 10000},
        ],
        "members": [
            {
                "unit": "raid1", "name": "Kootain Sundowner", "short_name": "Kootain",
                "subgroup": 1, "class_file": "WARRIOR", "role": "TANK",
                "raid_role": "MAINTANK", "rank": 2, "online": True, "dead": False, "raid_target_icon": 8,
            },
            {
                "unit": "raid2", "name": "温文爾雅 内斯塔", "short_name": "温文爾雅",
                "subgroup": 1, "class_file": "PRIEST", "role": "HEALER",
                "raid_role": "NONE", "rank": 0, "online": True, "dead": False, "raid_target_icon": 0,
            },
        ],
    })

    bridge.emit_domain_event("combat.encounter", "events", {
        "phase": "start", "encounter_id": 670, "name": "达基萨斯将军", "group_size": 10, "wow_ms": 100000,
    })
    bridge.emit_domain_event("combat.boss_alert", "events", {
        "kind": "monster_yell", "sender": "达基萨斯将军", "text": "燃尽吧！", "wow_ms": 100500,
    })
    bridge.emit_domain_event("combat.countdown", "events", {
        "timer_type": 3, "duration_sec": 10, "total_sec": 10, "wow_ms": 90000,
    })
    bridge.emit_domain_event("combat.boss_engage", "events", {
        "active_units": ["boss1"], "wow_ms": 100100,
    })
    bridge.emit_domain_event("social.ready_check", "group", {
        "phase": "confirm", "unit": "raid1", "name": "Kootain Sundowner", "ready": True, "wow_ms": 95000,
    })
    bridge.emit_domain_event("combat.log", "log", {
        "seq": 42, "wow_ms": 101500, "text": "[温文?雅 内斯塔] 获得 [强效治疗波].", "lost": 0,
    }, seq=42)

    window._refresh_all()

    health_html = window._raid_health_lbl.text()
    assert "Kootain Sundowner" in health_html
    assert "黑石塔" in health_html
    assert "括号 USI" in health_html
    assert "排队" in health_html
    assert "120</b> 条/s" in health_html
    assert "队列=35(峰60)" in health_html
    assert "E2E=290ms(p95 340ms)" in health_html

    boss_html = window._raid_boss_lbl.text()
    assert "达基萨斯将军" in boss_html
    assert "Kootain Sundowner" in boss_html
    assert "120,000/200,000 (60.0%)" in boss_html
    assert "烈焰冲击" in boss_html
    assert "不可打断" in boss_html
    assert "破甲x5" in boss_html

    group_html = window._raid_group_lbl.text()
    assert "2人" in group_html
    assert "Kootain Sundowner" in group_html
    assert "温文爾雅 内斯塔" in group_html
    assert "☠" in group_html
    assert "图萨丁暗影法师(80%)" in group_html

    events_html = window._raid_events_lbl.text()
    assert "达基萨斯将军" in events_html
    assert "燃尽吧！" in events_html
    assert "10/10s" in events_html
    assert "boss1" in events_html

    clog_html = window._raid_clog_lbl.text()
    assert "+1.50s" in clog_html
    assert "温文?雅 内斯塔→温文爾雅 内斯塔" in clog_html


def test_overlay_recorder_saves_events_and_state_jsonl(monkeypatch, tmp_path):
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
    log_file = tmp_path / "overlay_test.jsonl"
    with WowDomainsClient(domains=["*"], role="overlay") as client:
        window = overlay.DomainOverlayWindow(client, log_path=log_file)
        window._refresh_timer.stop()
        window._hit_timer.stop()
        window._switch_tab(window.TABS.index("Raid"))
        bridge.set_state("domain.core", "hub", {
            "schema_ver": 1, "character": "Kootain Sundowner", "realm": "Forever",
            "combat": False, "ui": {},
            "loaded_domains": ["core", "combat", "social"],
            "apps": {}, "active_caps": ["combat.boss", "combat.log", "combat.events", "social.group"],
        })
        bridge.set_state("domain.social", "group", {
            "in_group": True, "in_raid": False, "size": 1, "roster_rev": 1, "roster_synced": True,
            "members": [{"unit": "player", "name": "温文爾雅 内斯塔", "short_name": "温文爾雅", "subgroup": 1}],
        })
        window._refresh_all()
        assert "overlay_test.jsonl" in window._raid_health_lbl.text()

        bridge.emit_domain_event("combat.countdown", "events", {
            "timer_type": 3, "duration_sec": 5, "total_sec": 5, "wow_ms": 12345,
        })
        bridge.emit_domain_event("combat.log", "log", {
            "seq": 9, "wow_ms": 12400, "text": "[温文?雅 内斯塔] 获得 [强效治疗波].", "lost": 0,
        }, seq=9)
        window.close()
        app.processEvents()

    records = [json.loads(line) for line in log_file.read_text(encoding="utf-8").splitlines()]
    types = [r["type"] for r in records]
    assert types[0] == "session_start"
    assert types[-1] == "session_end"
    assert any(r.get("type") == "state" and r.get("key") == "core.hub" and r["data"]["character"] == "Kootain Sundowner" for r in records)
    assert any(r.get("type") == "state" and r.get("key") == "social.group" for r in records)
    assert any(r.get("type") == "event" and r.get("event") == "combat.countdown" and r["data"]["duration_sec"] == 5 for r in records)
    clog_recs = [r for r in records if r.get("type") == "event" and r.get("event") == "combat.log"]
    assert len(clog_recs) == 1
    assert clog_recs[0]["restored"] == [{"pattern": "温文?雅 内斯塔", "name": "温文爾雅 内斯塔"}]
