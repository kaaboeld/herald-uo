#!/usr/bin/env bash
# Full playable client: ClassicUO + shard picker + Herald world render.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SHARD="${1:-faerham}"
APPLY_HERALD=1

case "$SHARD" in
  faerham|pov) ;;
  --no-herald)
    echo "usage: $0 [faerham|pov] [--no-herald]" >&2
    exit 2
    ;;
  *)
    echo "usage: $0 [faerham|pov] [--no-herald]" >&2
    echo "  faerham — play.uorealms.com:2593 (default)" >&2
    echo "  pov     — play.uorealms.com:2560" >&2
    exit 2
    ;;
esac

if [[ "${2:-}" == "--no-herald" ]]; then
  APPLY_HERALD=0
fi

# Assemble host + data links, then (re)apply HeraldRender hooks.
python3 "$ROOT/mac/assemble.py" "$SHARD"
if [[ "$APPLY_HERALD" -eq 1 ]]; then
  "$ROOT/mac/herald-render/apply.sh" "$SHARD"
fi

exec "$ROOT/mac/run" "$SHARD"
