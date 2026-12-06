#!/usr/bin/env bash
# Build HeraldRender + patcher, publicize/hook ClassicUO in mac/<shard>, enable herald.ini.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")" && pwd)"
MAC="$(cd "$ROOT/.." && pwd)"
DOTNET="${MAC}/../.tools/dotnet/dotnet"
SHARD="${1:-faerham}"
DEST="${MAC}/${SHARD}"

if [[ ! -x "$DOTNET" ]]; then
  echo "error: missing $DOTNET" >&2
  exit 1
fi

# Ensure ClassicUO host tree exists (login + assets).
if [[ ! -x "$DEST/ClassicUO" || ! -f "$DEST/ClassicUO.exe" ]]; then
  python3 "$MAC/assemble.py" "$SHARD"
fi

EXE="$DEST/ClassicUO.exe"
REN="$DEST/ClassicUO.Renderer.dll"
BAK_EXE="$DEST/ClassicUO.exe.bak-pre-herald"
BAK_REN="$DEST/ClassicUO.Renderer.dll.bak-pre-herald"

# Keep a pristine pre-herald copy once.
if [[ ! -f "$BAK_EXE" && -f "$EXE" ]]; then
  cp "$EXE" "$BAK_EXE"
fi
if [[ ! -f "$BAK_REN" && -f "$REN" ]]; then
  cp "$REN" "$BAK_REN"
fi

echo "== build LoginLanguage =="
"$DOTNET" build -c Release "$MAC/login-lang/LoginLanguage.csproj" -v q
cp "$MAC/login-lang/bin/Release/net472/LoginLanguage.dll" "$DEST/LoginLanguage.dll"

echo "== build patcher =="
"$DOTNET" build -c Release "$ROOT/patcher/patcher.csproj" -v q
patcher() {
  "$DOTNET" exec "$ROOT/patcher/bin/Release/net8.0/patcher.dll" "$@"
}

# Start from pristine assemblies, then widen access so HeraldRender can compile against them.
if [[ -f "$BAK_EXE" ]]; then
  cp "$BAK_EXE" "$EXE"
fi
if [[ -f "$BAK_REN" ]]; then
  cp "$BAK_REN" "$REN"
fi

echo "== publicize =="
patcher publicize "$EXE" "$REN"

# HeraldRender.csproj references mac/faerham/*.dll — when applying to another shard,
# still compile against the just-publicized faerham copies (same ClassicUO API).
if [[ "$SHARD" != "faerham" ]]; then
  cp "$EXE" "$MAC/faerham/ClassicUO.exe"
  cp "$REN" "$MAC/faerham/ClassicUO.Renderer.dll"
fi
# When shard is faerham, DEST is already faerham — refs see publicized files.

echo "== build HeraldRender =="
"$DOTNET" build -c Release "$ROOT/HeraldRender.csproj" -v q
cp "$ROOT/bin/Release/net472/HeraldRender.dll" "$DEST/HeraldRender.dll"

echo "== hook =="
patcher hook "$EXE" "$DEST/HeraldRender.dll"

echo "== version =="
patcher version "$EXE" "$ROOT/build-number.txt"

mkdir -p "$DEST/Data"
INI="$DEST/Data/herald.ini"
if [[ ! -f "$INI" ]]; then
  cat > "$INI" <<'EOF'
# Herald world render (live). Shift+Cmd+R toggle, Shift+Cmd+L relief.
enabled=1
lighting=1
sun_relief=0.55
lamp_relief=0.9
bumpiness=2.6
inflate=0.9
height_from_brightness=1.0
water_waves=1.0
ground_blend=0.75
ground_relief=3.0
smoke=1
smoke_density=1.0
smoke_wind=1.0
fire=1
fire_density=1.0
effects_depth=1
profile_sync=0
composite=1
near_baking=1
EOF
else
  if rg -q '^enabled=' "$INI"; then
    sed -i.bak -E 's/^enabled=.*/enabled=1/' "$INI" && rm -f "$INI.bak"
  else
    printf '\nenabled=1\n' >> "$INI"
  fi
fi

echo "applied HeraldRender → $DEST"
echo "  Shift+Cmd+R  toggle new/old world render"
echo "  Shift+Cmd+L  toggle relief lighting"
echo "  Data/herald.ini  live settings"
