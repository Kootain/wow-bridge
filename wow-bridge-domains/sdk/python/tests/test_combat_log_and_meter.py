"""Unit tests for `combat.log` and `combat.meter` capabilities."""

from __future__ import annotations

import pytest

from helpers import FakeExtBridgeClient
from wow_domains import (
    CapabilityNotActiveError,
    CombatDomain,
    CombatLog,
    CombatMeter,
)
from wow_domains.combat import (
    CombatLogEntryEvent,
    MeterResetEvent,
    MeterUpdatedEvent,
)


def test_combat_log_state_and_ordered_entry_events() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.combat"])
    client.set_hub(
        loaded_domains=["combat"],
        active_caps=["combat.log"],
    )
    client.set_state("domain.combat", "log", {
        "enabled": True,
        "restricted": True,
        "filter_index": 1,
        "filter_name": "我的动作",
        "source_flags": 0x0511,
        "dest_flags": 0,
        "enabled_events_count": 18,
        "unit_icons": True,
        "timestamp": False,
        "full_text": False,
        "is_temp_filter": False,
        "dropped_in_addon": 0,
        "last_seq": 42,
        "available": True,
        "complete": True,
    })

    combat = CombatDomain(client)
    assert isinstance(combat.log, CombatLog)

    st = combat.log.state
    assert st.enabled is True
    assert st.restricted is True
    assert st.filter_index == 1
    assert st.filter_name == "我的动作"
    assert st.enabled_events_count == 18
    assert st.unit_icons is True
    assert st.last_seq == 42
    assert st.available is True
    assert st.complete is True
    assert combat.log.filter_name == "我的动作"
    assert combat.log.last_seq == 42

    received: list[CombatLogEntryEvent] = []
    combat.log.on_entry(received.append)

    client.emit_domain_event(
        "combat.log",
        "log",
        {
            "seq": 43,
            "lost": 2,
            "text": "你的 火焰冲击 命中 衰老的黑暗犬 47 火焰. (522 过量伤害)",
            "received_at_ns": 123_456_789,
        },
        seq=43,
        lost=2,
    )

    assert len(received) == 1
    assert received[0].seq == 43
    assert received[0].lost == 2
    assert "火焰冲击" in received[0].text
    assert received[0].received_at_ns == 123_456_789


def test_combat_meter_realtime_session_id_and_post_combat_queries() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.combat"])
    client.set_hub(
        loaded_domains=["combat"],
        active_caps=["combat.meter"],
    )
    client.set_state("domain.combat", "meter", {
        "available": True,
        "in_combat": True,
        "cvar_enabled": True,
        "current_session_id": 7,
        "last_completed_session_id": 6,
        "session_count": 7,
        "current_session_name": "衰老的黑暗犬",
    })

    client.mock_query("domain.combat", "meter.sessions", {
        "available": True,
        "failure_reason": "",
        "in_combat": False,
        "current_session_id": 7,
        "last_completed_session_id": 7,
        "sessions": [
            {"session_id": 6, "name": "黑铁矮人", "duration_sec": 12.4},
            {"session_id": 7, "name": "衰老的黑暗犬", "duration_sec": 8.2},
        ],
    })

    client.mock_query("domain.combat", "meter.session", {
        "session_id": 7,
        "session_type": "current",
        "meter_type": "damage_done",
        "meter_type_id": 0,
        "total_amount": 3850.0,
        "max_amount": 3850.0,
        "duration_sec": 8.2,
        "sources": [
            {
                "source_guid": "Player-1234-0001",
                "source_creature_id": None,
                "name": "火法测试",
                "class_file": "MAGE",
                "total_amount": 3850.0,
                "amount_per_second": 469.5,
                "is_local_player": True,
                "death_recap_id": 0,
                "death_time_sec": 0.0,
                "classification": "normal",
                "display_type": 1,
                "faction_group": "Horde",
                "spells": [
                    {
                        "spell_id": 10199,
                        "spell_name": "火焰冲击",
                        "total_amount": 1500.0,
                        "amount_per_second": 182.9,
                        "overkill_amount": 522.0,
                        "creature_name": "",
                        "is_avoidable": False,
                        "is_deadly": False,
                        "details": {
                            "unit_name": "衰老的黑暗犬",
                            "unit_class_file": "",
                            "classification": "normal",
                            "is_pet": False,
                            "is_mob": True,
                            "amount": 1500.0,
                        },
                    },
                ],
            },
        ],
    })

    client.mock_query("domain.combat", "meter.source", {
        "session_id": 7,
        "session_type": "current",
        "meter_type": "damage_done",
        "meter_type_id": 0,
        "source_guid": "Player-1234-0001",
        "source_creature_id": None,
        "total_amount": 3850.0,
        "max_amount": 2350.0,
        "spells": [
            {
                "spell_id": 11366,
                "spell_name": "炎爆术",
                "total_amount": 2350.0,
                "amount_per_second": 286.6,
                "overkill_amount": 0.0,
            },
        ],
    })

    client.mock_query("domain.combat", "meter.summary", {
        "session_id": 7,
        "session_type": "current",
        "duration_sec": 8.2,
        "metrics": {
            "damage_done": {
                "session_id": 7,
                "meter_type": "damage_done",
                "total_amount": 3850.0,
                "sources": [
                    {"name": "火法测试", "is_local_player": True, "total_amount": 3850.0},
                ],
            },
            "interrupts": {
                "session_id": 7,
                "meter_type": "interrupts",
                "total_amount": 1.0,
                "sources": [],
            },
        },
    })

    combat = CombatDomain(client)
    assert isinstance(combat.meter, CombatMeter)

    # Real-time session_id readable in combat from FAST state mirror
    assert combat.meter.current_session_id == 7
    assert combat.meter.last_completed_session_id == 6
    assert combat.meter.state.in_combat is True
    assert combat.meter.state.current_session_name == "衰老的黑暗犬"

    # Session list query
    sessions = combat.meter.sessions()
    assert sessions.available is True
    assert len(sessions.sessions) == 2
    assert sessions.sessions[1].session_id == 7
    assert sessions.sessions[1].duration_sec == 8.2

    # Post-combat session query
    sess = combat.meter.session(session_id=7, meter_type="damage_done", include_spells=True)
    assert sess.total_amount == 3850.0
    assert sess.local_player is not None
    assert sess.local_player.name == "火法测试"
    assert len(sess.local_player.spells) == 1
    assert sess.local_player.spells[0].spell_id == 10199
    assert sess.local_player.spells[0].details is not None
    assert sess.local_player.spells[0].details.unit_name == "衰老的黑暗犬"

    # Post-combat per-source spell breakdown query
    src = combat.meter.source(session_id=7, local_player=True)
    assert src.source_guid == "Player-1234-0001"
    assert len(src.spells) == 1
    assert src.spells[0].spell_name == "炎爆术"

    # Post-combat multi-metric summary query
    summary = combat.meter.summary(session_id=7, types=["damage_done", "interrupts"])
    assert summary.duration_sec == 8.2
    assert summary.metrics["damage_done"].total_amount == 3850.0
    assert summary.metrics["interrupts"].total_amount == 1.0

    # Events
    updated_events: list[MeterUpdatedEvent] = []
    reset_events: list[MeterResetEvent] = []
    combat.meter.on_updated(updated_events.append)
    combat.meter.on_reset(reset_events.append)

    client.emit_domain_event(
        "combat.meter_updated",
        "meter",
        {
            "current_session_id": 7,
            "last_completed_session_id": 7,
            "session_count": 7,
            "in_combat": False,
            "reason": "combat_end",
        },
        seq=5,
    )
    client.emit_domain_event(
        "combat.meter_reset",
        "meter",
        {"reset": True},
        seq=6,
    )

    assert len(updated_events) == 1
    assert updated_events[0].last_completed_session_id == 7
    assert updated_events[0].reason == "combat_end"
    assert len(reset_events) == 1
    assert reset_events[0].reset is True


def test_combat_log_and_meter_enforce_active_capability() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.combat"])
    client.set_hub(loaded_domains=["combat"], active_caps=["combat.vitals"])
    combat = CombatDomain(client)

    with pytest.raises(CapabilityNotActiveError):
        _ = combat.log.state
    with pytest.raises(CapabilityNotActiveError):
        _ = combat.meter.current_session_id
