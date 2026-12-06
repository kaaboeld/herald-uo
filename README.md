# Herald — Faerham / Ultima Online remake viewer

Turnkey Rust GPU viewer (`herald-engine`) plus the Faerham Citadel client data tree used for art, maps, and animations.

## Requirements

- **Git** + **[Git LFS](https://git-lfs.com)** (client data is stored in LFS)
- **Rust** (stable, edition 2024 — use a current rustup toolchain)
- **SDL3** development libraries
  - macOS: `brew install sdl3`
  - Ubuntu/Debian: `sudo apt install libsdl3-dev` (or build SDL3 from source if the distro package is missing)
  - Windows: install [SDL3](https://github.com/libsdl-org/SDL/releases) and set `SDL3_DIR` / PATH as needed

## Clone

```bash
git clone https://github.com/kaaboeld/herald-uo.git uo
cd uo
```

### Client data (required)

GitHub free LFS cannot host the ~3.5 GB Faerham client. Provide data via:

```bash
export UO_DIR="/path/to/Faerham Citadel"   # folder with tiledata.mul
# or follow online/fc/README.md to pull from the GitLab LFS mirror
```

## Build & run

From the repo root:

```bash
./scripts/run-viewer.sh
```

Or manually:

```bash
cd engine
cargo build --release -p herald-engine
./target/release/viewer 1480 1765 0 --play --live 0 --season 2 --hour 13
```

Useful flags: `--play` (skip title), `--season 0..3`, `--hour 0..23`, `--shot out.png`, `--zoom 1.5`.

Britain pier / coast defaults used in development: `1480 1765` map `0`. Classic Britain bench: `1444 1564`.

## Layout

| Path | Purpose |
|------|---------|
| `engine/herald-engine` | SDL3 + Metal/GPU world viewer |
| `engine/uo-assets` | MUL/UOP readers |
| `online/fc/Faerham Citadel` | Client data (Git LFS) |
| `scripts/` | Bootstrap / run helpers |
| `.github/workflows/` | CI + tagged releases |

## Releases

Pushing a tag `v*` runs GitHub Actions: builds `viewer` and attaches it to the GitHub Release. Clone + `git lfs pull` still provides the full client data; the release binary is a convenience artifact.

```bash
git tag v0.1.0
git push origin v0.1.0
```

## Notes

- Visual / render layer only — see `engine/REQUIREMENTS.md`.
- Ultima Online art formats and Faerham client files are third-party content; redistribute only if you have the rights to do so.

## CI note

Release/CI workflow files live in the full tree (`render/herald-v2-streaming`). To push `.github/workflows` to GitHub, the `gh` token needs the `workflow` scope:

```bash
gh auth refresh -h github.com -s repo,workflow
```
