"""Cross-platform `daemon.json` discovery file resolution & loading."""

from __future__ import annotations

import json
import os
import sys
from pathlib import Path

from wow_bridge.types import DiscoveryInfo, WowBridgeError

DISCOVERY_ENV_VAR = "WOW_BRIDGE_DISCOVERY_FILE"


def resolve_discovery_path(explicit: str | Path | None = None) -> Path:
    if explicit is not None:
        return Path(explicit)
    env_override = os.environ.get(DISCOVERY_ENV_VAR, "").strip()
    if env_override:
        return Path(env_override)

    if sys.platform == "win32":
        base = os.environ.get("LOCALAPPDATA") or str(Path.home() / "AppData" / "Local")
        return Path(base) / "wow-bridge" / "daemon.json"
    if sys.platform == "darwin":
        return Path.home() / "Library" / "Application Support" / "wow-bridge" / "daemon.json"
    xdg = os.environ.get("XDG_RUNTIME_DIR", "").strip()
    if xdg:
        return Path(xdg) / "wow-bridge" / "daemon.json"
    return Path.home() / ".cache" / "wow-bridge" / "daemon.json"


def load_discovery(path: str | Path | None = None) -> DiscoveryInfo:
    target = resolve_discovery_path(path)
    if not target.exists():
        raise WowBridgeError(f"wow-bridge daemon discovery file not found: {target}")
    try:
        raw = json.loads(target.read_text(encoding="utf-8"))
        return DiscoveryInfo(
            pid=int(raw["pid"]),
            version=str(raw.get("version", "0.0.0")),
            endpoint=str(raw["endpoint"]),
            token=str(raw["token"]),
            started_at_unix=int(raw.get("started_at_unix", 0)),
        )
    except Exception as exc:
        raise WowBridgeError(f"Malformed discovery file {target}: {exc}") from exc
