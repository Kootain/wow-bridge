"""Unit tests for Phase 1 domains: core, combat (incl. casting), world, inventory."""

from __future__ import annotations

import pytest
from wow_bridge.types import EventMessage, ResponseStatus

from helpers import FakeExtBridgeClient
from wow_domains import (
    CombatDomain,
    CoreDomain,
    DomainCallError,
    InventoryDomain,
    WorldDomain,
    interactive_session,
    parse_duration_text,
)


def test_core_registry_hub_and_app_controls() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core"])
    client.set_hub(
        loaded_domains=["combat", "world", "inventory", "auction"],
        active_caps=["combat.casting", "world.nav"],
        ui={"ah": True, "mail": False},
        apps={"my-hud": {"state": "RUNNING", "deps_ok": True}},
    )
    client.mock_call("domain.core", "app.start", {"app_id": "my-hud", "state": "RUNNING"})
    client.mock_query(
        "domain.core",
        "apps.list",
        {
            "apps": [
                {
                    "id": "my-hud",
                    "name": "My HUD",
                    "version": "1.0.0",
                    "description": "HUD",
                    "state": "RUNNING",
                    "deps": ["combat.casting", "world.nav"],
                    "missing_deps": [],
                    "custom_status": "active",
                }
            ]
        },
    )

    core = CoreDomain(client)
    hub = core.registry.hub
    assert hub is not None
    assert hub.character == "Tester"
    assert hub.ui.ah is True
    assert "combat" in hub.loaded_domains
    assert hub.apps["my-hud"].state == "RUNNING"

    apps = core.registry.list_apps()
    assert len(apps) == 1
    assert apps[0].custom_status == "active"

    with interactive_session(client):
        res = core.registry.start_app("my-hud")
    assert res.ok is True
    assert client.session_ops == ["acquire_interactive", "release_interactive"]
    assert not client.control_actions
    actions = [payload for channel, payload in client.recorded_ext_requests if channel == "domain.action"]
    assert len(actions) == 1
    assert actions[0]["method"] == "app.start" and actions[0]["params"] == {"app_id": "my-hud"}

    app_changes = []
    core.registry.on_app_changed(app_changes.append)
    client.emit_domain_event("core.app_changed", "registry", {"app_id": "my-hud"}, seq=5, lost=1)
    assert isinstance(app_changes[0], EventMessage)
    assert app_changes[0].ns == "domain.core" and app_changes[0].name == "app.changed"
    assert app_changes[0].seq == 5 and app_changes[0].lost == 1


def test_combat_casting_state_and_events() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.combat"])
    client.set_hub(loaded_domains=["combat"], active_caps=["combat.casting"])
    client.set_state(
        "domain.combat",
        "casting",
        {
            "casting": True,
            "channeling": False,
            "empowered": False,
            "spell_id": 133,
            "spell_name": "Fireball",
            "start_ms": 10000,
            "end_ms": 12250,
            "not_interruptible": False,
            "is_trade_skill": False,
            "target_casting": True,
            "target_channeling": False,
            "target_spell_id": 999,
            "target_spell_name": "Shadow Bolt",
            "target_not_interruptible": True,
        },
    )

    combat = CombatDomain(client)
    st = combat.casting.state
    assert st is not None
    assert combat.casting.is_casting is True
    assert st.spell_id == 133
    assert st.spell_name == "Fireball"
    assert st.duration_ms == 2250
    assert st.target_is_casting is True
    assert st.target_not_interruptible is True

    received = []
    combat.casting.on_cast(lambda ev: received.append(ev))
    client.emit_domain_event(
        "combat.cast",
        "casting",
        {"unit": "player", "kind": "succeeded", "spell_id": 133, "spell_name": "Fireball"},
        seq=7,
        lost=2,
    )
    assert len(received) == 1
    assert received[0].kind == "succeeded"
    assert received[0].spell_id == 133
    assert received[0].seq == 7 and received[0].lost == 2


def test_combat_vitals_auras_and_cooldowns() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.combat"])
    client.set_hub(
        loaded_domains=["combat"],
        active_caps=["combat.vitals", "combat.auras", "combat.cooldowns"],
    )
    client.set_state("domain.combat", "vitals", {
        "combat": True,
        "target_exists": True,
        "target_hostile": True,
        "player": {"hp": 250000, "hp_max": 500000, "power": 80, "power_max": 100},
        "target": {"hp": 100000, "hp_max": 200000, "power": 0, "power_max": 0},
        "available": True,
        "complete": True,
    })
    client.set_state("domain.combat", "auras", {
        "player_buffs": {
            "entries": [
                {"name": "奥术智慧", "stacks": 1, "remaining_sec": 2700.0, "remaining_text": "45m"},
                {"name": "燃烧", "remaining_sec": 8.5, "remaining_text": "8.5s"},
            ],
            "available": True,
            "complete": True,
        },
        "player_debuffs": {
            "entries": [{"name": "烈焰震击", "stacks": 2, "remaining_sec": 12.0, "remaining_text": "12s"}],
            "available": True,
            "complete": False,
        },
    })
    client.set_state("domain.combat", "cooldowns", {
        "gcd_remaining_sec": 1.1,
        "gcd_remaining_text": "1.1s",
        "spells": [
            {"tag": "190319", "spell_id": 190319, "name": "燃烧", "remaining_sec": 90.0, "charges": 1},
        ],
        "available": True,
        "complete": True,
    })

    combat = CombatDomain(client)

    v = combat.vitals.state
    assert v.available is True
    assert v.complete is True
    assert v.player.hp == 250000
    assert v.player.hp_max == 500000  # merged from meta
    assert v.player.hp_pct == pytest.approx(50.0)
    assert v.target is not None and v.target.hp == 100000

    # Tri-state aura semantics
    assert combat.auras.has_player_buff("奥术智慧") is True
    assert combat.auras.has_player_buff("寒冰护体") is False  # complete=True -> definitely absent
    assert combat.auras.has_player_debuff("烈焰震击") is True
    assert combat.auras.has_player_debuff("虚弱灵魂") is None  # complete=False -> unknown!

    pb = combat.auras.state.player_buffs.find("燃烧")
    assert pb is not None and pb.remaining_sec == pytest.approx(8.5)

    cd = combat.cooldowns.state
    assert cd.on_gcd is True
    assert cd.gcd_remaining_sec == pytest.approx(1.1)
    combust = cd.by_spell_id(190319)
    assert combust is not None and combust.name == "燃烧" and combust.remaining_sec == pytest.approx(90.0) and combust.charges == 1
    assert cd.by_name("燃烧") == combust
    assert cd.is_on_cooldown(190319) is True
    assert cd.is_on_cooldown("火焰冲击") is False


def test_world_zone_and_nav() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.world"])
    client.set_hub(loaded_domains=["world"], active_caps=["world.zone", "world.nav"])
    client.set_state(
        "domain.world",
        "zone",
        {"map_id": 2339, "zone": "Dornogal", "instance_type": "none", "resting": True},
    )
    client.set_state(
        "domain.world",
        "nav",
        {"pos_x": 45.25, "pos_y": 61.8, "facing": 3.142, "speed": 7.0, "moving": True, "mounted": False},
    )

    world = WorldDomain(client)
    z = world.zone.state
    assert z is not None and z.zone == "Dornogal" and z.resting is True and z.in_instance is False

    n = world.nav.state
    assert n is not None
    assert n.pos_x == pytest.approx(45.25)
    assert n.pos_y == pytest.approx(61.80)
    assert n.facing == pytest.approx(3.142)
    assert n.speed == pytest.approx(7.0)
    assert n.moving is True


def test_inventory_summary_items_loot_and_actions() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.inventory"])
    client.set_hub(
        loaded_domains=["inventory"],
        active_caps=["inventory.summary", "inventory.items", "inventory.loot", "inventory.actions"],
    )
    client.set_state("domain.inventory", "summary", {"copper": 123456, "free_slots": 14, "total_slots": 120})
    client.mock_query("domain.inventory", "bags.item_count", {"counts": {"210796": 42}})
    client.mock_query(
        "domain.inventory",
        "bank.snapshot",
        {"error": "bank closed"},
        status=ResponseStatus.UNREADABLE,
    )
    client.mock_call("domain.inventory", "item.use", None, status=ResponseStatus.TIMEOUT_UNCERTAIN)

    inv = InventoryDomain(client)
    s = inv.summary.state
    assert s is not None and s.gold == pytest.approx(12.3456) and s.free_slots == 14

    counts = inv.items.item_counts([210796])
    assert counts == {210796: 42}

    with pytest.raises(DomainCallError) as exc_info:
        inv.items.bank_snapshot("character")
    assert exc_info.value.status == ResponseStatus.UNREADABLE
    assert exc_info.value.data == {"error": "bank closed"}

    loot_items = []
    inv.loot.on_item(lambda ev: loot_items.append(ev))
    client.emit_domain_event("inventory.loot_item", "loot", {"item_id": 210796, "count": 3, "is_self": True})
    assert len(loot_items) == 1 and loot_items[0].item_id == 210796 and loot_items[0].count == 3

    res = inv.actions.use_item(bag=0, slot=1, expected_item_id=210796)
    assert res.ok is False and res.is_timeout_uncertain is True
    actions = [payload for channel, payload in client.recorded_ext_requests if channel == "domain.action"]
    assert len(actions) == 1
    assert actions[0]["method"] == "item.use" and actions[0]["allow_hardware_click"] is True


def test_decoded_domain_deltas_preserve_facade_semantics() -> None:
    """Check typed semantic results from the already decoded daemon deltas."""
    client = FakeExtBridgeClient(
        namespaces=["domain.core", "domain.combat", "domain.world", "domain.inventory"]
    )
    core = CoreDomain(client)
    combat = CombatDomain(client)
    world = WorldDomain(client)
    inv = InventoryDomain(client)

    client.set_state("domain.core", "hub", {
        "schema_ver": 1,
        "character": "Kootain",
        "realm": "Illidan",
        "combat": True,
        "ui": {"ah": True, "bank": True},
        "loaded_domains": ["auction", "combat", "inventory", "world"],
        "active_caps": ["combat.casting", "combat.vitals", "world.nav", "world.zone", "inventory.summary"],
        "apps": {
            "demo.phase1": {"state": "RUNNING", "deps_ok": True},
            "demo.missing": {"state": "MISSING_DEPS", "deps_ok": False},
        },
    })

    hub = core.registry.hub
    assert hub is not None
    assert hub.character == "Kootain" and hub.realm == "Illidan"
    assert hub.combat is True and hub.ui.ah is True and hub.ui.bank is True and hub.ui.mail is False
    assert hub.loaded_domains == ("auction", "combat", "inventory", "world")
    assert "combat.casting" in hub.active_caps
    assert hub.apps["demo.phase1"].state == "RUNNING"
    assert hub.apps["demo.missing"].state == "MISSING_DEPS" and hub.apps["demo.missing"].deps_ok is False
    assert len(client._ext_event_cbs["domain.delta"]) == 1
    assert not client._stream_cbs

    client.set_state("domain.combat", "vitals", {
        "combat": True,
        "target_exists": True,
        "target_hostile": True,
        "player": {"hp": 250, "hp_max": 500, "power": 50, "power_max": 100},
        "target": {"hp_max": 900},
        "available": True,
        "complete": True,
    })
    v = combat.vitals.state
    assert v.combat is True and v.target_exists is True and v.target_hostile is True and v.player.hp == 250

    client.set_state("domain.combat", "casting", {
        "casting": True,
        "not_interruptible": True,
        "spell_id": 133,
        "spell_name": "火球术",
        "start_ms": 1000,
        "end_ms": 2500,
        "target_channeling": True,
        "target_spell_id": 99,
        "target_spell_name": "引导",
    })
    cast = combat.casting.state
    assert cast is not None and cast.casting is True and cast.not_interruptible is True
    assert cast.spell_name == "火球术" and cast.duration_ms == 1500
    assert cast.target_channeling is True and cast.target_spell_id == 99

    client.set_state("domain.world", "zone", {
        "map_id": 1454, "zone": "奥格瑞玛", "subzone": "力量谷", "instance_name": "卡利姆多",
        "instance_type": "party", "difficulty_id": 2, "resting": True, "indoors": True,
    })
    client.set_state("domain.world", "nav", {
        "pos_x": 54.5, "pos_y": 63.2, "facing": 3.14, "speed": 7.0,
        "moving": True, "mounted": True, "skyriding": True,
    })
    z = world.zone.state
    n = world.nav.state
    assert z is not None and z.instance_type == "party" and z.resting is True and z.indoors is True
    assert n is not None and n.pos_x == pytest.approx(54.5) and n.moving is True and n.mounted is True and n.skyriding is True

    client.set_state("domain.inventory", "summary", {
        "copper": 123456, "free_slots": 14, "total_slots": 20, "reagent_free": 4,
        "reagent_total": 32, "bank_open": True, "warband_bank_open": True,
    })
    s = inv.summary.state
    assert s is not None and s.copper == 123456 and s.reagent_total == 32 and s.bank_open is True and s.warband_bank_open is True and s.guild_bank_open is False


def test_parse_duration_text() -> None:
    assert parse_duration_text("12s") == pytest.approx(12.0)
    assert parse_duration_text("2.5m") == pytest.approx(150.0)
    assert parse_duration_text("1h") == pytest.approx(3600.0)
    assert parse_duration_text("") is None
