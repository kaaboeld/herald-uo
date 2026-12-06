#!/usr/bin/env bash
# One-shot setup: LFS pull + optional SDL3 hint + release build.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

git lfs install
git lfs pull

if [[ "$(uname -s)" == "Darwin" ]] && ! brew --prefix sdl3 >/dev/null 2>&1; then
  echo "Installing SDL3 via Homebrew..."
  brew install sdl3
fi

cd engine
cargo build --release -p herald-engine
echo "OK — run: ./scripts/run-viewer.sh"
