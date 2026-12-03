"""Tests for SDK runtime dependency verification (namespaces, channels, loaded domains, active caps)."""

from __future__ import annotations

import pytest

from helpers import FakeExtBridgeClient
from wow_domains import (
    CapabilityNotActiveError,
    ChannelDisabledError,
    CombatDomain,
    CombatVitals,
    CoreDomain,
    CoreHubUnavailableError,
    DomainNotLoadedError,
    InventoryDomain,
    NamespaceNotSubscribedError,
    WorldDomain,
    WorldNav,
    required_namespaces,
)


def test_missing_namespace_raises_on_init() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.world"])
    with pytest.raises(NamespaceNotSubscribedError) as exc_info:
        CombatDomain(client)
    assert exc_info.value.namespace == "domain.combat"
    assert "domain.combat" in str(exc_info.value)


def test_missing_namespace_raises_on_execution_if_init_check_skipped() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core"])
    nav = WorldNav(client, check_on_init=False)
    with pytest.raises(NamespaceNotSubscribedError):
        _ = nav.state


def test_wildcard_namespaces_allows_all_domains() -> None:
    client = FakeExtBridgeClient(namespaces=None)
    combat = CombatDomain(client)
    assert combat.casting.state is None


def test_disabled_glyph_channel_raises_for_vitals() -> None:
    client = FakeExtBridgeClient(
        namespaces=["domain.core", "domain.combat"],
        include_glyph=False,
    )
    combat = CombatDomain(client)
    # Casting only needs state+events, so it works even with include_glyph=False
    assert combat.casting.state is None
    # Vitals requires glyph, so accessing it fails immediately
    with pytest.raises(ChannelDisabledError) as exc_info:
        _ = combat.vitals
    assert exc_info.value.flag_name == "include_glyph"


def test_domain_not_loaded_in_game_raises() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.combat"])
    client.set_hub(loaded_domains=["world", "inventory"], active_caps=["world.nav"])
    combat = CombatDomain(client)
    with pytest.raises(DomainNotLoadedError) as exc_info:
        _ = combat.casting.state
    assert exc_info.value.domain == "combat"
    assert "WowBridgeDomains_Combat" in str(exc_info.value)


def test_capability_not_active_in_game_raises() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.combat"])
    client.set_hub(loaded_domains=["combat"], active_caps=["combat.vitals"])
    combat = CombatDomain(client)
    # Active capability succeeds
    assert combat.vitals.state.available is False
    # Inactive capability raises loudly
    with pytest.raises(CapabilityNotActiveError) as exc_info:
        _ = combat.casting.state
    assert exc_info.value.capability_id == "combat.casting"


def test_assert_ready_requires_hub_when_requested() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.world"])
    nav = WorldNav(client)
    with pytest.raises(CoreHubUnavailableError):
        nav.assert_ready(require_hub=True)


def test_empty_domain_active_caps_raises() -> None:
    client = FakeExtBridgeClient(namespaces=["domain.core", "domain.combat"])
    client.set_state(
        "domain.core",
        "hub",
        {
            "schema_ver": 1,
            "loaded_domains": ["combat"],
            "active_caps": [],
        },
    )
    combat = CombatDomain(client)
    with pytest.raises(CapabilityNotActiveError):
        _ = combat.casting.state


def test_required_namespaces_helper() -> None:
    ns_list = required_namespaces(CoreDomain, CombatDomain, CombatVitals, WorldDomain, InventoryDomain)
    assert ns_list == ["domain.core", "domain.combat", "domain.world", "domain.inventory"]
