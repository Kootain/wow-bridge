"""Launcher for the live always-on-top, smart click-through Domain Inspector Overlay."""

from __future__ import annotations

import sys
from pathlib import Path

_ROOT = Path(__file__).resolve().parents[1]
for _p in (_ROOT / "sdk" / "python" / "src", _ROOT.parent / "wow-bridge" / "sdk" / "python" / "src"):
    if _p.exists() and str(_p) not in sys.path:
        sys.path.insert(0, str(_p))

from wow_domains.tools.overlay import main

if __name__ == "__main__":
    raise SystemExit(main())
