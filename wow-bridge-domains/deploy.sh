#!/usr/bin/env bash
# One-click macOS/Linux deploy for wow-bridge-domains:
# stop old daemon -> cargo build --release -> install WowBridge + WowBridgeDomains_* addons -> start daemon.
#
# Examples:
#   ./deploy.sh
#   ./deploy.sh --flavor _forever_ --include-demo
#   ./deploy.sh --skip-build
#   ./deploy.sh -- --focus-on-command
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PYTHON="$(command -v python3 || command -v python || true)"
if [[ -z "$PYTHON" ]]; then
  echo "ERROR: python3 not found on PATH." >&2
  exit 1
fi

exec "$PYTHON" "$SCRIPT_DIR/scripts/deploy.py" "$@"
