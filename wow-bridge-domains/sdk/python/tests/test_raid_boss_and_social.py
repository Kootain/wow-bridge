"""Unit tests for `combat.boss`, `social.group`, enhanced `combat.log`, and `combat.events`."""

from __future__ import annotations

import pytest

from helpers import FakeExtBridgeClient
from wow_domains import (
    CapabilityNotActiveError,
    CombatBoss,
    CombatDomain,
    SocialDomain,
    SocialGroup,
)
from wow_domains.combat import (
    BossAlertEvent,
    BossEngageEvent,
    CombatLogEntryEvent,
    CountdownEvent,
    EncounterEvent,
)
from wow_domains.social import (
    GroupChangedEvent,
    RaidTargetChangedEvent,
    ReadyCheckEvent,
)


def test_combat_boss_state_and_helpers() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.combat"])
    client.set_hub(loaded_domains=["combat"], active_caps=["combat.boss"])
    client.set_state(
        "domain.combat",
        "boss",
        {
            "available": True,
            "complete": True,
            "wow_ms": 452180,
            "bosses": [
                {
                    "unit": "boss1",
                    "index": 1,
                    "exists": True,
                    "dead": False,
                    "name": "拉格纳罗斯",
                    "target_name": "Kootain Sundowner",
                    "raid_target_icon": 8,
                    "hp": 700000,
                    "hp_max": 1000000,
                    "power": 80,
                    "power_max": 100,
                    "power_type": 3,
                    "alt_power": 40,
                    "alt_power_max": 100,
                    "casting": {
                        "kind": "cast",
                        "spell_name": "拉格纳罗斯之怒",
                        "remaining_sec": 1.6,
                        "remaining_text": "1.6s",
                        "not_interruptible": True,
                    },
                    "buffs": {
                        "available": True,
                        "complete": True,
                        "entries": [
                            {"name": "熔火护盾", "stacks": 3, "remaining_sec": 14.0, "remaining_text": "14s"}
                        ],
                    },
                    "debuffs": {
                        "available": True,
                        "complete": True,
                        "entries": [
                            {"name": "破甲攻击", "stacks": 5, "remaining_sec": 24.0, "remaining_text": "24s"}
                        ],
                    },
                }
            ],
        },
    )

    combat = CombatDomain(client)
    assert isinstance(combat.boss, CombatBoss)
    st = combat.boss.state
    assert st.available is True
    assert st.complete is True
    assert st.wow_ms == 452180
    b1 = combat.boss.boss(1)
    assert b1 is not None
    assert b1.name == "拉格纳罗斯"
    assert b1.target_name == "Kootain Sundowner"
    assert b1.raid_target_icon == 8
    assert b1.hp_pct == pytest.approx(70.0)
    assert b1.power_pct == pytest.approx(80.0)
    assert b1.casting is not None
    assert b1.casting.spell_name == "拉格纳罗斯之怒"
    assert b1.casting.not_interruptible is True
    assert b1.buffs.has("熔火护盾") is True
    assert b1.debuffs.find("破甲攻击").stacks == 5


def test_enhanced_combat_log_and_boss_events() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.combat"])
    client.set_hub(loaded_domains=["combat"], active_caps=["combat.log", "combat.events"])
    client.set_state(
        "domain.combat",
        "log",
        {
            "enabled": True,
            "restricted": True,
            "filter_name": "Raid",
            "unit_braces": True,
            "spell_braces": True,
            "item_braces": True,
            "timestamp": False,
            "full_text": False,
            "queue_depth": 40,
            "queue_peak": 120,
            "queue_lag_ms": 280,
            "e2e_lag_ms": 310,
            "e2e_lag_p95_ms": 360,
            "lines_per_sec": 180,
            "lost_total": 2,
            "congestion": "elevated",
            "last_seq": 100,
            "available": True,
            "complete": True,
        },
    )

    combat = CombatDomain(client)
    assert combat.log.state.unit_braces is True
    assert combat.log.state.spell_braces is True
    assert combat.log.state.item_braces is True
    assert combat.log.state.queue_depth == 40
    assert combat.log.state.queue_peak == 120
    assert combat.log.state.queue_lag_ms == 280
    assert combat.log.state.e2e_lag_ms == 310
    assert combat.log.state.e2e_lag_p95_ms == 360
    assert combat.log.state.lines_per_sec == 180
    assert combat.log.state.lost_total == 2
    assert combat.log.state.congestion == "elevated"

    log_entries: list[CombatLogEntryEvent] = []
    encounters: list[EncounterEvent] = []
    alerts: list[BossAlertEvent] = []
    countdowns: list[CountdownEvent] = []
    engages: list[BossEngageEvent] = []

    combat.log.on_entry(log_entries.append)
    combat.events.on_encounter(encounters.append)
    combat.events.on_boss_alert(alerts.append)
    combat.events.on_countdown(countdowns.append)
    combat.events.on_boss_engage(engages.append)

    client.emit_domain_event(
        "combat.log",
        "log",
        {"seq": 101, "wow_ms": 452310, "lost": 0, "text": "[拉格纳罗斯] [怒火] 影响 [你] 2.", "received_at_ns": 999},
        seq=101,
    )
    client.emit_domain_event(
        "combat.encounter",
        "encounter",
        {"phase": "start", "encounter_id": 672, "name": "拉格纳罗斯", "difficulty_id": 9, "group_size": 40, "wow_ms": 450100},
        seq=1,
    )
    client.emit_domain_event(
        "combat.boss_alert",
        "boss.alert",
        {"kind": "monster_yell", "sender": "拉格纳罗斯", "text": "太早了！", "wow_ms": 450120},
        seq=2,
    )
    client.emit_domain_event(
        "combat.countdown",
        "countdown",
        {"timer_type": 3, "duration_sec": 10, "total_sec": 10, "wow_ms": 440100},
        seq=3,
    )
    client.emit_domain_event(
        "combat.boss_engage",
        "boss.engage",
        {"active_units": ["boss1", "boss2"], "wow_ms": 450150},
        seq=4,
    )

    assert len(log_entries) == 1 and log_entries[0].wow_ms == 452310
    assert len(encounters) == 1 and encounters[0].group_size == 40 and encounters[0].wow_ms == 450100
    assert len(alerts) == 1 and alerts[0].kind == "monster_yell" and alerts[0].wow_ms == 450120
    assert len(countdowns) == 1 and countdowns[0].duration_sec == 10
    assert len(engages) == 1 and engages[0].active_units == ("boss1", "boss2")


def test_social_group_state_query_events_and_wildcard_matching() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.social"])
    client.set_hub(loaded_domains=["social"], active_caps=["social.group"])
    group_payload = {
        "in_group": True,
        "in_raid": True,
        "size": 2,
        "is_leader": False,
        "is_assistant": True,
        "roster_rev": 14,
        "roster_synced": True,
        "updated_wow_ms": 440120,
        "raid_targets": {"raid1": 6, "nameplate3": 8, "focus": 5},
        "marked_units": [
            {
                "icon": 8,
                "unit": "nameplate3",
                "name": "瑞文戴尔男爵",
                "hostile": True,
                "dead": False,
                "hp": 120000,
                "hp_max": 200000,
            },
            {
                "icon": 6,
                "unit": "raid1",
                "name": "Kootain Sundowner",
                "hostile": False,
                "dead": False,
                "hp": None,
                "hp_max": None,
            },
        ],
        "members": [
            {
                "unit": "raid1",
                "name": "Kootain Sundowner",
                "short_name": "Kootain Sundowner",
                "subgroup": 1,
                "class_file": "WARRIOR",
                "role": "TANK",
                "raid_role": "MAINTANK",
                "rank": 2,
                "online": True,
                "dead": False,
                "raid_target_icon": 6,
                "guid": "Player-1-AAAA",
            },
            {
                "unit": "raid2",
                "name": "温文爾雅 内斯塔",
                "short_name": "温文爾雅 内斯塔",
                "subgroup": 2,
                "class_file": "SHAMAN",
                "role": "HEALER",
                "raid_role": "NONE",
                "rank": 1,
                "online": True,
                "dead": False,
                "raid_target_icon": 0,
                "guid": "Player-1-BBBB",
            },
        ],
    }
    client.set_state("domain.social", "group", group_payload)
    client.mock_query("domain.social", "group.members", group_payload)

    social = SocialDomain(client)
    assert isinstance(social.group, SocialGroup)

    st = social.group.state
    assert st.in_raid is True
    assert st.roster_synced is True
    assert len(st.members) == 2
    assert st.by_unit("raid1").name == "Kootain Sundowner"
    assert st.by_name("Kootain Sundowner").raid_target_icon == 6
    assert st.raid_targets == {"raid1": 6, "nameplate3": 8, "focus": 5}
    assert st.unit_for_icon(8) == "nameplate3"
    assert st.icon_for_unit("focus") == 5
    assert st.icon_for_unit("raid2") == 0
    skull = st.marked_by_icon(8)
    assert skull is not None
    assert skull.name == "瑞文戴尔男爵"
    assert skull.hostile is True
    assert skull.hp_pct == pytest.approx(60.0)

    # Fuzzy wildcard matching for rare/Traditional CJK placeholder `?` from wb-glyph
    matches = st.match_wildcard_name("温文?雅 内斯塔")
    assert len(matches) == 1
    assert matches[0].name == "温文爾雅 内斯塔"

    queried = social.group.members()
    assert queried.size == 2

    changed: list[GroupChangedEvent] = []
    targets: list[RaidTargetChangedEvent] = []
    ready_checks: list[ReadyCheckEvent] = []
    social.group.on_changed(changed.append)
    social.group.on_raid_target_changed(targets.append)
    social.group.on_ready_check(ready_checks.append)

    client.emit_domain_event(
        "social.group_changed",
        "group.changed",
        {"in_group": True, "in_raid": True, "size": 25, "roster_rev": 15, "reason": "group_roster_update", "wow_ms": 445000},
        seq=1,
    )
    client.emit_domain_event(
        "social.raid_target_changed",
        "raid_target.changed",
        {"targets": {"raid1": 8}, "wow_ms": 445500},
        seq=2,
    )
    client.emit_domain_event(
        "social.ready_check",
        "ready_check",
        {"phase": "confirm", "unit": "raid2", "name": "温文爾雅 内斯塔", "ready": True, "wow_ms": 446000},
        seq=3,
    )

    assert len(changed) == 1 and changed[0].size == 25
    assert len(targets) == 1 and targets[0].targets == {"raid1": 8}
    assert len(ready_checks) == 1 and ready_checks[0].ready is True


def test_boss_and_social_enforce_active_capability() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.combat", "domain.social"])
    client.set_hub(loaded_domains=["combat", "social"], active_caps=["combat.vitals"])
    with pytest.raises(CapabilityNotActiveError):
        _ = CombatDomain(client).boss.state
    with pytest.raises(CapabilityNotActiveError):
        _ = SocialDomain(client).group.state
