"""macOS auction focus checks when the game, inspector, or a third app is active."""

import os
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

from wow_domains.tools import auction_focus


@pytest.mark.parametrize(
    ("front", "game_count", "is_game", "should_activate"),
    [
        ("game", 1, True, False),
        ("overlay", 1, False, True),
        ("other", 1, False, False),
        ("overlay", 0, False, False),
        ("overlay", 2, False, False),
        (None, 1, False, False),
    ],
)
def test_mac_auction_focus(monkeypatch, front, game_count, is_game, should_activate):
    game = Mock()
    game.bundleIdentifier.return_value = "com.blizzard.worldofwarcraft"
    game.processIdentifier.return_value = os.getpid() + 1
    game.activateWithOptions_.return_value = True
    overlay = SimpleNamespace(bundleIdentifier=lambda: None, processIdentifier=os.getpid)
    other = SimpleNamespace(bundleIdentifier=lambda: "example.other", processIdentifier=lambda: 0)
    apps = {"game": game, "overlay": overlay, "other": other, None: None}
    workspace = Mock()
    workspace.sharedWorkspace.return_value.frontmostApplication.return_value = apps[front]
    running = Mock()
    running.runningApplicationsWithBundleIdentifier_.return_value = [game] * game_count
    monkeypatch.setattr(auction_focus, "_IS_MAC", True)
    monkeypatch.setattr(auction_focus, "NSWorkspace", workspace, raising=False)
    monkeypatch.setattr(auction_focus, "NSRunningApplication", running, raising=False)

    focus = auction_focus.WowForeground()
    assert focus.is_foreground() is is_game
    assert focus.restore(1) is should_activate
    running.runningApplicationsWithBundleIdentifier_.assert_called_once_with("com.blizzard.worldofwarcraft")
    assert game.activateWithOptions_.call_count == int(should_activate)
