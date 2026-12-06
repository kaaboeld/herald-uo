# Herald as a full client (architecture)

## Constraint (do not break)

From `engine/REQUIREMENTS.md`:

- Herald is a **visual layer only**.
- Login, shards, characters, combat, gumps, and the wire protocol stay **byte-compatible with ClassicUO**.
- No parallel “Rust UO protocol” that could desync from the shard or give a gameplay edge.

So “full client” ≠ rewrite Ultima Online networking inside `herald-engine`.

## What you run today

| Piece | Role |
|-------|------|
| **`mac/run [faerham\|pov]`** | Full playable ClassicUO (login, shard IP/port, characters, world). |
| **`mac/login-lang` / ShardPicker** | Shard list + IP/port on the login screen (`Data/shards.json`). |
| **`mac/herald-render`** | Optional: swap ClassicUO world draw for Herald chunk/lighting/water. |
| **`engine` / `scripts/run-viewer.sh`** | Offline GPU map viewer (no login). R&D for the visual layer. |

Account **registration** for Faerham / PoV is on the shard website (UORealms), not a custom packet in this repo. Character create is ClassicUO after login.

## Target product shape

```text
┌─────────────────────────────────────────┐
│  ClassicUO (Mono)                       │
│  • login / password                     │
│  • shard picker (IP:port, client ver)   │
│  • char select / create                 │
│  • NetClient + packet handlers          │
│  • input, gumps, gameplay               │
│           │                             │
│           ▼                             │
│  Herald visual layer (goal)             │
│  • world / lighting / water / seasons   │
│  • same art (MUL/UOP) as ClassicUO      │
└─────────────────────────────────────────┘
```

## Roadmap

1. **Ship ClassicUO as the client entry** — `scripts/run-client.sh`, docs, shard JSON. ✅
2. **Apply `mac/herald-render`** on launch so in-game world uses Herald visuals; login stays ClassicUO. ✅  
   - `./scripts/run-client.sh` → assemble + `mac/herald-render/apply.sh` + launch  
   - `./scripts/run-client.sh faerham --no-herald` → ClassicUO without re-patch  
   - In game: **Shift+Cmd+R** new/old render, **Shift+Cmd+L** relief; `Data/herald.ini`
3. **Longer term (optional):** SDL title in Rust that only collects shard + credentials, then hands off to ClassicUO / a thin host — still no second protocol stack.

## Anti-path

Reimplementing login encryption, seed, server list, and in-game packets in `herald-engine` duplicates ClassicUO and fights the visual-only rule. Use decompiled `NetClient` / `LoginScene` only as a compatibility checklist.
