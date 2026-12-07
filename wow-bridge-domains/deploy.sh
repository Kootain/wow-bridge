#!/usr/bin/env bash
# 涓€閿儴缃诧紙macOS锛夛細缂栬瘧 -> 瑁?_forever_ 鎻掍欢 -> 鏇存柊 Python SDK -> 寮€鍚嚜鍔ㄥ垏鍓嶅彴鍚姩 daemon銆?# 棣栨杩愯浼氭彁绀鸿緭鍏?WoW 鐩綍骞朵繚瀛樺埌 .deploy.local.json锛堝凡 gitignore锛夈€?set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PYTHON="$(command -v python3 || command -v python || true)"
if [[ -z "$PYTHON" ]]; then
  echo "ERROR: python3 not found on PATH." >&2
  exit 1
fi

exec "$PYTHON" "$SCRIPT_DIR/scripts/deploy.py" "$@"
