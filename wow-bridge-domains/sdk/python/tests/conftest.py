"""Ensure local `wow_domains`, `wow_bridge`, and `tests` packages are importable offline."""

from __future__ import annotations

import sys
from pathlib import Path

TESTS_DIR = Path(__file__).resolve().parent
DOMAINS_SRC = TESTS_DIR.parent / "src"
BRIDGE_SRC = TESTS_DIR.parents[3] / "wow-bridge" / "sdk" / "python" / "src"

for p in (TESTS_DIR, DOMAINS_SRC, BRIDGE_SRC):
    s = str(p)
    if p.exists() and s not in sys.path:
        sys.path.insert(0, s)
