# Herald v2 renderer (branch `render/herald-v2-streaming`)

## Hard constraint: visual layer only
- The new engine must not change gameplay or mechanics.
- Network protocol, game data and logic stay byte-for-byte compatible with the old ClassicUO client,
  so new and old clients can play on the same shard at the same time.
- No gameplay advantage over the old ClassicUO client: most players stay on the old client, so the
  new one is a visual upgrade only. It must not affect combat outcomes, action speed, visibility
  (what can be seen or revealed) or any other game mechanic.

## Rendering
- Rewrite from scratch: pure block streaming, no legacy ClassicUO render paths.
- Preserve seams between blocks and tile types (water/grass, shores, etc.).
- Shaders run on top of the original Faerham tiles; geometry is not replaced.
- Real shadows and lighting derived from geometry.
- Day/night cycle.

## Performance
- Target 60 FPS; rendering must be as smooth as possible.
- No discrete stepping like the old ClassicUO client: no hitches or jumps when the character
  moves a tile or when blocks stream in.

## Platforms (in this order)
1. macOS — first target; must compile and run before moving on.
2. Windows.
3. Android — including touch controls for mobile devices (pan, pinch zoom, tap/hold actions).
