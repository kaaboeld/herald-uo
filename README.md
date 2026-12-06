# Herald — Faerham / Ultima Online client + GPU visual layer

**Playable client** = ClassicUO (login, shard, characters, gameplay).  
**Herald** = new GPU world renderer (and an offline map viewer for R&D).  
See [`CLIENT.md`](CLIENT.md) and [`engine/REQUIREMENTS.md`](engine/REQUIREMENTS.md).

## Full client (login / shard / play)

macOS (Rosetta on Apple Silicon):

```bash
./scripts/run-client.sh          # Faerham — play.uorealms.com:2593
./scripts/run-client.sh pov      # Paths of Virtue — :2560
```

On the login screen, **ShardPicker** (`mac/login-lang`) lets you choose the shard or edit IP/port. Account registration is on the shard website (UORealms); character create is in-client after login.

First launch may run `mac/assemble.py` to build the ClassicUO module for that shard.

## Offline GPU viewer (no network)

Rust map viewer for lighting / water / seasons work — **not** a login client:

```bash
./scripts/bootstrap.sh    # once: LFS + SDL3 + build
./scripts/run-viewer.sh   # Britain pier defaults
```

Needs Rust, SDL3 (`brew install sdl3`), and client data (`UO_DIR` or `online/fc/Faerham Citadel` via Git LFS / GitLab).

```bash
export UO_DIR="/path/to/Faerham Citadel"
cd engine && cargo build --release -p herald-engine
./target/release/viewer 1480 1765 0 --play --live 0 --season 2 --hour 13
```

## Layout

| Path | Purpose |
|------|---------|
| `mac/run`, `mac/*/ClassicUO` | Full client (login + game) |
| `mac/login-lang` | Shard picker on login |
| `mac/herald-render` | Herald world draw hooked into ClassicUO |
| `engine/herald-engine` | Offline SDL3/Metal viewer + future visual host |
| `engine/uo-assets` | MUL/UOP readers |
| `online/fc/Faerham Citadel` | Client art/maps (LFS / local) |
| `CLIENT.md` | Full-client architecture |

## GitHub note

Free GitHub LFS cannot host the ~3.5 GB client tree. Code is on `github-public`; set `UO_DIR` or pull Faerham data from the GitLab LFS mirror — see `online/fc/README.md` when present.

## Notes

- Protocol and gameplay stay ClassicUO-compatible (visual upgrade only).
- Ultima Online / Faerham art is third-party content; redistribute only if you have the rights.
