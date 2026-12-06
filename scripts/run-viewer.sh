#!/usr/bin/env bash
# Build and launch Herald viewer with the bundled Faerham client.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if [[ ! -f "online/fc/Faerham Citadel/tiledata.mul" ]]; then
  echo "error: client data missing. Run: git lfs pull" >&2
  exit 1
fi

export UO_DIR="${UO_DIR:-$ROOT/online/fc/Faerham Citadel}"

cd engine
cargo build --release -p herald-engine

ARGS=("$@")
if ((${#ARGS[@]} == 0)); then
  ARGS=(1480 1765 0 --play --live 0 --season 2 --hour 13)
elif ((${#ARGS[@]} == 1)) || ((${#ARGS[@]} == 2)); then
  echo "usage: $0 [x y map] [viewer flags...]" >&2
  exit 1
elif ((${#ARGS[@]} == 3)); then
  ARGS+=(--play --live 0 --season 2 --hour 13)
fi

exec ./target/release/viewer "${ARGS[@]}"
