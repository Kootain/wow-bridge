"""Unit tests for WOW_DOMAINS_REQUIREMENTS.md R1 (combat enhancements) & R2 (domain.character)."""

from __future__ import annotations

import pytest

from helpers import FakeExtBridgeClient
from wow_domains import (
    CharacterDomain,
    CombatDomain,
    WowDomainsClient,
)


def test_r1_combat_auras_casting_cooldowns_and_vitals() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.combat"])
    client.set_hub(
        loaded_domains=["combat"],
        active_caps=["combat.vitals", "combat.auras", "combat.casting", "combat.cooldowns"],
    )

    # R1.1: target_own_debuffs isolated from shared target_debuffs
    client.set_state("domain.combat", "auras", {
        "player_buffs": {
            "entries": [
                {"name": "奥术充能", "stacks": 4, "remaining_sec": 7.6, "remaining_text": "7.6s"},
                {"name": "飞弹速射", "remaining_sec": 12.0, "remaining_text": "12s"},
            ],
            "available": True,
            "complete": True,
        },
        "target_debuffs": {
            "entries": [
                {"name": "火焰易伤", "stacks": 5, "remaining_sec": 26.0, "remaining_text": "26s"},
                {"name": "点燃", "remaining_sec": 3.4, "remaining_text": "3.4s"},
            ],
            "available": True,
            "complete": True,
        },
        "target_own_debuffs": {
            "entries": [
                {"name": "点燃", "remaining_sec": 3.4, "remaining_text": "3.4s"},
            ],
            "available": True,
            "complete": True,
        },
    })

    # R1.2: casting progress fields + CastEvent.received_at_ns
    client.set_state("domain.combat", "casting", {
        "casting": True,
        "channeling": False,
        "empowered": False,
        "spell_id": 30451,
        "spell_name": "奥术冲击",
        "start_ms": 10000,
        "end_ms": 11500,
        "elapsed_ms": 280,
        "remaining_ms": 1220,
        "total_cast_ms": 1500,
    })

    # R1.3: spell + item cooldowns with tri-state helpers
    client.set_state("domain.combat", "cooldowns", {
        "gcd_remaining_sec": 0.4,
        "gcd_remaining_text": "0.4s",
        "spells": [
            {
                "kind": "spell",
                "tag": "10199",
                "spell_id": 10199,
                "item_id": None,
                "name": "火焰冲击",
                "remaining_sec": 0.2,
                "remaining_text": "0.2s",
            },
            {
                "kind": "item",
                "tag": "i:13937",
                "spell_id": None,
                "item_id": 13937,
                "name": "院长之杖",
                "remaining_sec": 90.0,
                "remaining_text": "1.5m",
            },
        ],
        "available": True,
        "complete": True,
    })

    # R1.4: vitals mana + P1 secondary power, shapeshift form, pet, target_name
    client.set_state("domain.combat", "vitals", {
        "combat": True,
        "target_exists": True,
        "target_hostile": True,
        "target_name": "训练假人",
        "power_type": 0,
        "shapeshift_form": 2,
        "secondary_power_type": 4,
        "secondary_power": 5,
        "secondary_power_max": 5,
        "pet_exists": True,
        "pet_dead": False,
        "player": {"hp": 12000, "hp_max": 12000, "power": 14850, "power_max": 15000},
        "target": {"hp": 900000, "hp_max": 1000000},
        "available": True,
        "complete": True,
    })

    combat = CombatDomain(client)

    # Verify R1.1
    assert combat.auras.has_target_debuff("火焰易伤") is True
    assert combat.auras.has_target_own_debuff("火焰易伤") is False
    assert combat.auras.has_target_own_debuff("点燃") is True
    own_ign = combat.auras.state.target_own_debuffs.find("点燃")
    assert own_ign is not None and own_ign.remaining_sec == pytest.approx(3.4)

    # Verify R1.2
    cst = combat.casting.state
    assert cst is not None
    assert cst.elapsed_ms == 280
    assert cst.remaining_ms == 1220
    assert cst.total_cast_ms == 1500
    assert cst.duration_ms == 1500

    cast_events = []
    combat.casting.on_cast(cast_events.append)
    client.emit_domain_event(
        "combat.cast",
        "casting",
        {
            "unit": "player",
            "kind": "channel_stop",
            "spell_id": 12051,
            "spell_name": "唤醒",
            "received_at_ns": 123_456_789,
        },
        seq=3,
    )
    assert len(cast_events) == 1
    assert cast_events[0].kind == "channel_stop"
    assert cast_events[0].received_at_ns == 123_456_789

    # Verify R1.3
    cd = combat.cooldowns.state
    assert cd.by_spell_id(10199) is not None
    assert cd.by_spell_id(13937) is None
    assert cd.spell_remaining_sec(10199) == pytest.approx(0.2)
    assert cd.spell_remaining_sec(12043) == pytest.approx(0.0)
    assert len(cd.items) == 1
    assert cd.items[0].item_id == 13937
    assert cd.items[0].id == 13937
    assert cd.is_item_on_cooldown(13937) is True
    assert cd.item_remaining_sec(13937) == pytest.approx(90.0)
    assert cd.is_item_on_cooldown(13444) is False
    assert cd.item_remaining_sec(13444) == pytest.approx(0.0)

    # Verify R1.4
    v = combat.vitals.state
    assert v.player.power_pct == pytest.approx(99.0)
    assert v.target_name == "训练假人"
    assert v.shapeshift_form == 2
    assert v.secondary_power_type == 4
    assert v.secondary_power == 5
    assert v.secondary_power_max == 5
    assert v.pet_exists is True and v.pet_dead is False


def test_r2_character_profile_spellbook_and_actionbars() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.character"])
    client.set_hub(
        loaded_domains=["character"],
        active_caps=["character.profile", "character.spellbook", "character.actionbars"],
    )

    client.mock_query("domain.character", "profile.snapshot", {
        "name": "ArcaneMage",
        "realm": "Forever",
        "class_file": "MAGE",
        "class_name": "法师",
        "spec_id": 1,
        "spec_name": "奥术",
        "race_file": "Gnome",
        "level": 60,
        "spell_haste_pct": 12.5,
        "base_gcd_sec": 1.333,
        "talents": [
            {"tab_idx": 1, "talent_idx": 13, "name": "气定神闲", "spell_id": 12043, "rank": 1, "max_rank": 1},
            {"tab_idx": 2, "talent_idx": 5, "name": "强化灼烧", "rank": 3, "max_rank": 3},
        ],
        "equipment": [
            {"slot_id": 13, "item_id": 19339, "name": "思维加速宝石", "is_usable": True, "use_spell_id": 23723},
            {"slot_id": 16, "item_id": 13937, "name": "院长之杖", "is_usable": True, "use_spell_id": 18382},
            {"slot_id": 1, "item_id": 16914, "name": "灵风头冠", "is_usable": False},
        ],
    })

    client.mock_query("domain.character", "spellbook.snapshot", {
        "revision": 2,
        "spells": [
            {
                "spell_id": 10197,
                "name": "火焰冲击",
                "subtext": "等级 6",
                "rank": 6,
                "is_passive": False,
                "is_highest_rank": False,
                "cast_time_ms": 0,
                "min_range": 0,
                "max_range": 20,
                "power_cost": 280,
            },
            {
                "spell_id": 10199,
                "name": "火焰冲击",
                "subtext": "等级 7",
                "rank": 7,
                "is_passive": False,
                "is_highest_rank": True,
                "cast_time_ms": 0,
                "min_range": 0,
                "max_range": 20,
                "power_cost": 340,
            },
            {
                "spell_id": 30451,
                "name": "奥术冲击",
                "subtext": "",
                "rank": 1,
                "is_passive": False,
                "is_highest_rank": True,
                "cast_time_ms": 1500,
                "min_range": 0,
                "max_range": 30,
                "power_cost": 195,
            },
        ],
    })

    client.mock_query("domain.character", "spell.resolve_names", {
        "names": {
            "400573": "奥术充能",
            "400589": "飞弹速射",
            "400625": "炽热连击",
            "22959": "火焰易伤",
        },
        "missing": [],
    })

    client.mock_query("domain.character", "actionbars.snapshot", {
        "revision": 4,
        "slots": [
            {
                "slot": 1,
                "kind": "spell",
                "id": 30451,
                "name": "奥术冲击",
                "resolved_spell_id": 30451,
                "has_stopcasting": False,
                "bindings": [
                    {"raw": "1", "key": "1", "modifiers": [], "dispatchable": True},
                ],
                "page_or_bar": "ACTIONBUTTON",
            },
            {
                "slot": 2,
                "kind": "macro",
                "id": 121,
                "name": "断条飞弹",
                "resolved_spell_id": 5143,
                "macro_body": "/stopcasting\n/cast 奥术飞弹",
                "has_stopcasting": True,
                "bindings": [
                    {"raw": "SHIFT-2", "key": "2", "modifiers": ["shift"], "dispatchable": True},
                    {"raw": "F10", "key": "f10", "modifiers": [], "dispatchable": False, "reject_reason": "reserved_kill_switch"},
                ],
                "page_or_bar": "ACTIONBUTTON",
            },
            {
                "slot": 13,
                "kind": "item",
                "id": 13937,
                "name": "院长之杖",
                "resolved_item_id": 13937,
                "has_stopcasting": False,
                "bindings": [
                    {"raw": "BUTTON4", "key": "button4", "modifiers": [], "dispatchable": False, "reject_reason": "mouse_binding_unsupported"},
                ],
                "page_or_bar": "MULTIACTIONBAR1BUTTON",
            },
        ],
    })

    char = CharacterDomain(client)

    # R2.1 Profile
    prof = char.profile.snapshot()
    assert prof.name == "ArcaneMage"
    assert prof.class_file == "MAGE"
    assert prof.spell_haste_pct == pytest.approx(12.5)
    assert prof.talent_rank(12043) == 1
    assert prof.talent_rank("强化灼烧") == 3
    assert len(prof.usable_equipment) == 2
    assert prof.equipped_by_slot(16) is not None and prof.equipped_by_slot(16).item_id == 13937

    # R2.2 Spellbook & batch resolve_names
    sb = char.spellbook.snapshot()
    assert sb.revision == 2
    assert sb.by_name("火焰冲击", highest_only=True).spell_id == 10199
    assert sb.by_spell_id(30451).cast_time_ms == 1500
    assert sb.by_spell_id(30451).power_cost == 195

    resolved = char.spellbook.resolve_names([400573, 400589, 400625, 22959])
    assert resolved == {
        400573: "奥术充能",
        400589: "飞弹速射",
        400625: "炽热连击",
        22959: "火焰易伤",
    }

    # R2.3 ActionBars
    ab = char.actionbars.snapshot()
    assert ab.revision == 4
    missiles = ab.find_spell(5143, prefer_stopcasting=True)
    assert missiles is not None
    assert missiles.has_stopcasting is True
    assert len(missiles.dispatchable_bindings) == 1
    assert missiles.dispatchable_bindings[0].label() == "Shift+2"

    warnings = ab.non_dispatchable_warnings()
    assert len(warnings) == 2
    reasons = {b.reject_reason for _, b in warnings}
    assert reasons == {"reserved_kill_switch", "mouse_binding_unsupported"}

    # Event callbacks
    events_seen = []
    char.profile.on_changed(lambda e: events_seen.append(("profile", e.data)))
    char.spellbook.on_changed(lambda e: events_seen.append(("spellbook", e.data)))
    char.actionbars.on_changed(lambda e: events_seen.append(("actionbars", e.data)))

    client.emit_domain_event("character.profile_changed", "profile", {"reason": "PLAYER_EQUIPMENT_CHANGED"})
    client.emit_domain_event("character.spellbook_changed", "spellbook", {"reason": "SPELLS_CHANGED"})
    client.emit_domain_event("character.actionbars_changed", "actionbars", {"reason": "UPDATE_BINDINGS"})
    assert [tag for tag, _ in events_seen] == ["profile", "spellbook", "actionbars"]


def test_wow_domains_client_exposes_character_domain() -> None:
    dom = WowDomainsClient(domains=["core", "combat", "character"])
    assert hasattr(dom, "character")
    assert dom.character.DOMAIN == "character"
