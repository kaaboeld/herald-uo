#!/usr/bin/env python3
"""Assemble the shipped ClassicUO macOS host into mac/<shard>."""

import hashlib
import json
import os
import shutil
import stat
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent
WORK = ROOT.parent
HOST_NAME = "ClassicUO.bin.osx"

SHARDS = {
    "faerham": {
        "client": WORK / "online" / "fc" / "Faerham Citadel",
        "ip": "play.uorealms.com",
        "port": 2593,
        "version": "7.0.101.2",
        "name": "Faerham Citadel",
    },
    "pov": {
        "client": WORK / "online" / "pov" / "Paths of Virtue",
        "ip": "play.uorealms.com",
        "port": 2560,
        "version": "7.0.10.3",
        "name": "Paths of Virtue",
    },
}

# Native libraries the x86_64 host can load. discord_partner_sdk.dylib in this
# tree is arm64-only and is left out.
NATIVE = (
    "libSDL2-2.0.0.dylib",
    "libFNA3D.0.dylib",
    "libFAudio.0.dylib",
    "libtheorafile.dylib",
    "libMoltenVK.dylib",
    "libvulkan.1.dylib",
)


def link(src: Path, dest: Path) -> None:
    if dest.is_symlink() or dest.exists():
        dest.unlink()
    dest.symlink_to(os.path.relpath(src, dest.parent))


def assemble(key: str) -> Path:
    spec = SHARDS[key]
    client = spec["client"]
    host_src = client / HOST_NAME
    if not host_src.is_file():
        raise SystemExit(f"missing host: {host_src}")
    if not (client / "tiledata.mul").is_file():
        raise SystemExit(f"missing tiledata.mul: {client}")

    dest = ROOT / key
    osx = dest / "osx"
    osx.mkdir(parents=True, exist_ok=True)
    (dest / "Logs").mkdir(exist_ok=True)
    (dest / "Data" / "Client").mkdir(parents=True, exist_ok=True)

    host = dest / "ClassicUO"
    shutil.copy2(host_src, host)
    host.chmod(host.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    for name in client.iterdir():
        if not name.is_file():
            continue
        if name.suffix.lower() not in {".dll", ".config", ".exe"} and name.name not in {
            "monoconfig",
            "monomachineconfig",
        }:
            continue
        if name.name == HOST_NAME:
            continue
        # Mono reports the assembly location after resolving symlinks, which
        # would make the client read and write settings inside the data tree.
        if name.name == "ClassicUO.exe":
            target = dest / name.name
            # Keep the copy that carries the login language bar.
            if (dest / "LoginLanguage.dll").is_file() and target.is_file() and not target.is_symlink():
                continue
            if target.is_symlink() or target.exists():
                target.unlink()
            shutil.copy2(name, target)
            continue
        link(name, dest / name.name)

    for name in NATIVE:
        src = client / "osx" / name
        if src.is_file():
            link(src, osx / name)

    helper_src = client / "osx" / "libMonoPosixHelper.dylib"
    helper = osx / "libMonoPosixHelper.dylib"
    if helper.exists() or helper.is_symlink():
        helper.unlink()
    thin = subprocess.run(
        ["lipo", str(helper_src), "-thin", "x86_64", "-output", str(helper)],
        capture_output=True,
        text=True,
    )
    if thin.returncode != 0:
        raise SystemExit(thin.stderr.strip() or "lipo failed")
    fixed = subprocess.run(
        ["install_name_tool", "-id", "@rpath/libMonoPosixHelper.dylib", str(helper)],
        capture_output=True,
        text=True,
    )
    if fixed.returncode != 0:
        raise SystemExit(fixed.stderr.strip() or "install_name_tool failed")

    profile = ROOT / "lib" / "mono" / "4.5"
    profile.mkdir(parents=True, exist_ok=True)
    # The Mono 6 host resolves mscorlib from <prefix>/lib/mono/4.5.
    # prefix is the parent of the directory that contains the host.
    for name in client.glob("*.dll"):
        link(name, profile / name.name)

    settings = {
        "username": "",
        "password": "",
        "ip": spec["ip"],
        "port": spec["port"],
        "ultimaonlinedirectory": str(client),
        "profilespath": "",
        "clientversion": spec["version"],
        "lang": "ENU",
        "lastservernum": 1,
        "last_server_name": spec["name"],
        "fps": 60,
        "window_position": {"X": 80, "Y": 60},
        "window_size": {"X": 1280, "Y": 720},
        "is_win_maximized": False,
        "saveaccount": False,
        "autologin": False,
        "reconnect": False,
        "reconnect_time": 1,
        "login_music": False,
        "login_music_volume": 70,
        "shard_type": 0,
        "fixed_time_step": True,
        "run_mouse_in_separate_thread": True,
        "force_driver": 0,
        "use_verdata": False,
        "maps_layouts": None,
        "encryption": 0,
        "plugins": [],
    }
    (dest / "settings.json").write_text(json.dumps(settings, indent=2) + "\n", encoding="utf-8")

    # Multi-shard presets for the login-screen picker (one app → many shards).
    shards_doc = {
        "shards": [
            {
                "id": name,
                "name": SHARDS[name]["name"],
                "ip": SHARDS[name]["ip"],
                "port": SHARDS[name]["port"],
                "ultimaonlinedirectory": str(SHARDS[name]["client"]),
                "clientversion": SHARDS[name]["version"],
            }
            for name in SHARDS
        ]
    }
    (dest / "Data" / "shards.json").write_text(
        json.dumps(shards_doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    lang_dll = ROOT / "login-lang" / "bin" / "Release" / "net472" / "LoginLanguage.dll"
    if not lang_dll.is_file():
        lang_dll = ROOT / "login-lang" / "bin" / "Release" / "netstandard2.0" / "LoginLanguage.dll"
    if not lang_dll.is_file():
        lang_dll = ROOT / "faerham" / "LoginLanguage.dll"
    if lang_dll.is_file():
        shutil.copy2(lang_dll, dest / "LoginLanguage.dll")

    # Herald world render (optional — full apply via mac/herald-render/apply.sh).
    herald = ROOT / "herald-render" / "bin" / "Release" / "net472" / "HeraldRender.dll"
    if not herald.is_file():
        herald = ROOT / "faerham" / "HeraldRender.dll"
    if herald.is_file():
        shutil.copy2(herald, dest / "HeraldRender.dll")
    herald_ini = ROOT / "faerham" / "Data" / "herald.ini"
    if herald_ini.is_file():
        (dest / "Data").mkdir(exist_ok=True)
        shutil.copy2(herald_ini, dest / "Data" / "herald.ini")

    boost = ROOT / "faerham" / "RenderBoost.dll"
    if boost.is_file():
        shutil.copy2(boost, dest / "RenderBoost.dll")
    netstd = ROOT / "faerham" / "netstandard.dll"
    if netstd.is_file():
        shutil.copy2(netstd, dest / "netstandard.dll")
    shader = ROOT / "faerham" / "Data" / "Client" / "IsometricWorld.fxc"
    if shader.is_file():
        (dest / "Data" / "Client").mkdir(parents=True, exist_ok=True)
        shutil.copy2(shader, dest / "Data" / "Client" / "IsometricWorld.fxc")
    renderer_src = ROOT / "faerham" / "ClassicUO.Renderer.dll"
    if renderer_src.is_file() and not renderer_src.is_symlink():
        # Prefer the texture-bucket / discard-shader patched renderer when present.
        target = dest / "ClassicUO.Renderer.dll"
        if target.is_symlink() or (target.exists() and target.resolve() != renderer_src.resolve()):
            if target.is_symlink() or target.exists():
                target.unlink()
            shutil.copy2(renderer_src, target)

    digest = hashlib.sha256(host.read_bytes()).hexdigest()[:12]
    print(f"{key}: {dest} host {digest} data {client}")
    return dest


def main() -> None:
    keys = sys.argv[1:] or list(SHARDS)
    for key in keys:
        if key not in SHARDS:
            raise SystemExit(f"unknown shard {key}; use {' '.join(SHARDS)}")
        assemble(key)


if __name__ == "__main__":
    main()
