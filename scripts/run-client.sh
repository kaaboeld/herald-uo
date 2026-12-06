#!/usr/bin/env bash
# Full playable client: ClassicUO + shard picker (Faerham / Paths of Virtue).
# Not the offline herald-engine map viewer — see scripts/run-viewer.sh.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SHARD="${1:-faerham}"

case "$SHARD" in
  faerham|pov) ;;
  *)
    echo "usage: $0 [faerham|pov]" >&2
    echo "  faerham — play.uorealms.com:2593 (default)" >&2
    echo "  pov     — play.uorealms.com:2560" >&2
    exit 2
    ;;
esac

exec "$ROOT/mac/run" "$SHARD"
