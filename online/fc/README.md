# Faerham Citadel client data

Full client (~3.5 GB) uses Git LFS and exceeds free GitHub LFS storage.

## Options

1. Set `UO_DIR` to a local Faerham / UO client folder that contains `tiledata.mul`.
2. From the GitLab mirror (if you have access):

```bash
git remote add gitlab https://gitlab.com/umputu48/uo-remake.git 2>/dev/null || true
git fetch gitlab render/herald-v2-streaming
git checkout gitlab/render/herald-v2-streaming -- "online/fc/Faerham Citadel"
git lfs pull gitlab --include="online/fc/Faerham Citadel/**"
```

Then: `./scripts/run-viewer.sh`
