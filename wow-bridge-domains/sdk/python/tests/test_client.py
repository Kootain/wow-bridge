from __future__ import annotations

from typing import Any

import pytest
from wow_bridge import ExtResponse, ResponseStatus

from helpers import FakeExtBridgeClient
from wow_domains import (
    CombatDomain, CoreDomain, DomainCallError, NamespaceNotSubscribedError, WowDomainsClient, interactive_session,
)


class ClientBridge(FakeExtBridgeClient):
    def __init__(self, **kwargs: Any) -> None:
        super().__init__(**{
            name: kwargs[name]
            for name in ("include_state", "include_events", "include_streams", "include_glyph")
        })
        self.options = kwargs
        self.connected = False
        self._sock = None

    def connect(self) -> None:
        super().connect()
        self._sock = object()

    def close(self) -> None:
        super().close()
        self._sock = None


@pytest.fixture
def client(monkeypatch: pytest.MonkeyPatch) -> WowDomainsClient:
    monkeypatch.setattr("wow_domains.client.WowBridgeClient", ClientBridge)
    return WowDomainsClient(domains=["core", "combat"], role="overlay", push_min_interval_ms=50)


def test_high_level_snapshot_delta_removal_and_events(client: WowDomainsClient) -> None:
    bridge = client.bridge
    bridge.set_hub(loaded_domains=["core", "combat"], active_caps=["combat.casting"])
    bridge.set_state("domain.combat", "casting", {"casting": True, "spell_name": "Fireball"})
    events = []
    client.on_event("combat.cast", events.append)

    with client:
        assert client.combat.casting.state.spell_name == "Fireball"
        assert bridge.recorded_ext_requests[:2] == [
            ("domain.session", {"op": "register", "role": "overlay"}),
            ("domain.subscribe", {"domains": ["core", "combat"], "include_events": True, "push_min_interval_ms": 50}),
        ]
        assert bridge.options["include_status"] is True
        for kind in ("state", "events", "streams", "glyph", "aux_roi"):
            assert bridge.options[f"include_{kind}"] is False

        bridge.set_state("domain.combat", "casting", {"casting": True, "spell_name": "Frostbolt"})
        bridge.emit_domain_event("combat.cast", "casting", {"spell_id": 116}, seq=33, lost=2)
        assert client.combat.casting.state.spell_name == "Frostbolt"
        assert (events[0].seq, events[0].lost, events[0].data) == (33, 2, {"spell_id": 116})
        assert client.core.registry.hub.character == "Tester"

        bridge._emit_ext("domain.delta", {"epoch_id": 1, "rev": bridge._rev + 1, "removed": ["combat.casting"]})
        assert client.combat.casting.state is None
        bridge._emit_ext("domain.snapshot", {"epoch_id": 2, "rev": bridge._rev + 2})
        assert client.core.registry.hub is None
        bridge._emit_ext("domain.delta", {"epoch_id": 1, "rev": bridge._rev + 3,
                                          "combat": {"casting": {"casting": True}}})
        assert client.combat.casting.state is None


def test_raw_bridge_facades_share_adapter_and_subscription() -> None:
    bridge = FakeExtBridgeClient(namespaces=["domain.core", "domain.combat"])
    bridge.set_hub(loaded_domains=["combat"], active_caps=["combat.casting"])
    bridge.set_state("domain.combat", "casting", {"casting": True, "spell_name": "Fireball"})

    core = CoreDomain(bridge)
    combat = CombatDomain(bridge)
    assert core.registry.hub.character == "Tester"
    assert combat.casting.state.spell_name == "Fireball"
    assert CombatDomain(bridge).casting.state == combat.casting.state
    assert len(bridge._ext_event_cbs["domain.snapshot"]) == 1
    assert [req[1]["domains"] for req in bridge.recorded_ext_requests if req[0] == "domain.subscribe"] == [
        ["core"], ["core", "combat"],
    ]


def test_reconnect_replays_role_binding_and_subscription_but_not_old_lease(client: WowDomainsClient) -> None:
    bridge = client.bridge
    bridge.set_state("domain.combat", "casting", {"casting": True, "spell_name": "Before reconnect"})
    with client:
        client.session("bind_app", app_id="phase1.demo", auto_stop_on_disconnect=True)
        with interactive_session(client):
            assert client.combat.casting.state.spell_name == "Before reconnect"
            bridge.close()
            bridge._states.clear()
            bridge._rev = 0
            bridge._interactive_refs = 0
            bridge.connect()
            assert client.combat.casting.state is None
            bridge.set_state("domain.combat", "casting", {"casting": True, "spell_name": "After reconnect"})
            for callback in bridge._reconnect_cbs:
                callback()
            assert client.combat.casting.state.spell_name == "After reconnect"

        assert bridge.recorded_ext_requests[-3:] == [
            ("domain.session", {"op": "register", "role": "overlay"}),
            ("domain.session", {"op": "bind_app", "app_id": "phase1.demo", "auto_stop_on_disconnect": True}),
            ("domain.subscribe", {"domains": ["core", "combat"], "include_events": True, "push_min_interval_ms": 50}),
        ]
        assert bridge.session_ops.count("acquire_interactive") == 1
        assert "release_interactive" not in bridge.session_ops


def test_get_retains_cache_metadata_and_error_code(client: WowDomainsClient, monkeypatch: pytest.MonkeyPatch) -> None:
    def reply(channel: str, payload: dict[str, Any], *, timeout: float) -> ExtResponse:
        assert channel == "domain.get"
        assert payload["cache_policy"] == "cache_only"
        assert payload["params"] == {"item_ids": [123], "include_bank": True}
        if payload.get("max_age_ms") == 1:
            return ExtResponse(ok=False, error_code="CACHE_MISS", error="expired")
        return ExtResponse(ok=True, data={
            "data": {"123": 7}, "from_cache": True, "age_ms": 10, "rtt_ms": 0.0, "extra": "ignored",
        })

    with client:
        monkeypatch.setattr(client.bridge, "ext_request", reply)
        params = {"item_ids": [123], "include_bank": True}
        hit = client.get("inventory", "items", "bags.item_count", params, cache_policy="cache_only")
        assert (hit.data, hit.from_cache, hit.age_ms, hit.rtt_ms) == ({"123": 7}, True, 10, 0.0)
        with pytest.raises(DomainCallError) as error:
            client.get("inventory", "items", "bags.item_count", params, cache_policy="cache_only", max_age_ms=1)
        assert error.value.status is ResponseStatus.UNREADABLE
        assert error.value.error_code == "CACHE_MISS"


def test_scoped_core_state_is_independent_of_registry_events(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr("wow_domains.client.WowBridgeClient", ClientBridge)
    client = WowDomainsClient(domains=["core.hub", "core.external_clients"])
    client.bridge.set_hub(loaded_domains=["core"], active_caps=[])
    client.bridge.set_state("domain.core", "external_clients", [{"client_name": "another client"}])
    with client:
        assert client.core.registry.hub.character == "Tester"
        assert client.core.registry.external_clients == [{"client_name": "another client"}]
        with pytest.raises(NamespaceNotSubscribedError):
            client.core.registry.on_app_changed(lambda event: None)


def test_write_connection_error_is_uncertain_and_is_not_retried(
    client: WowDomainsClient, monkeypatch: pytest.MonkeyPatch,
) -> None:
    attempts = []

    def broken_write(channel: str, payload: dict[str, Any], *, timeout: float) -> ExtResponse:
        attempts.append((channel, payload["method"]))
        raise OSError("socket send failed")

    with client:
        monkeypatch.setattr(client.bridge, "ext_request", broken_write)
        result = client.core.registry.stop_app("phase1.demo")
        assert not result.ok and result.is_timeout_uncertain
        assert attempts == [("domain.action", "app.stop")]
