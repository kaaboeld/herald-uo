//! Block streaming. Worker threads build each 8x8 map block (draw list plus decoded art); the main
//! thread packs art into the atlas, turns draws into sprites and places opaque sprites in a persistent
//! GPU buffer range per block. Only new blocks are uploaded; the frame draws the visible ranges.
//! Translucent sprites go to a small separate list, re-sorted when the visible set changes.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use uo_assets::{Facet, Image, Install};

use crate::atlas::{AtlasRect, Upload};
use crate::ranges::RangeAlloc;
use uo_assets::tiledata::flags;

use crate::scene::{self, Draw, DrawKind};
use crate::fx::{self, ParticleArt};
use crate::sprites::{
    Art, FLAG_DECIDUOUS, FLAG_FOLIAGE, FLAG_GROUND, FLAG_HOUSE, FLAG_HOUSE_LO, FLAG_LAND, FLAG_ROOF,
    FLAG_ROOF_LO, FLAG_SHADOW_CASTER, FLAG_STRETCHED, FLAG_TRANSLUCENT, GpuSprite, Key, SpriteCache,
    is_house, is_roof, layer_run_count, sort_by_atlas_layer,
};

/// How far art can reach outside its block on screen: tall statics upward, high terrain either way.
const MARGIN_UP: f32 = 820.0; // bottom of screen (view.y+h) — keep land covering clear colour
const MARGIN_DOWN: f32 = 560.0;
const MARGIN_SIDE: f32 = 200.0;
/// Extra view fraction requested ahead of time on every side.
const PREFETCH: f32 = 0.5;
const MAX_IN_FLIGHT: usize = 96;

type BlockKey = (i32, i32);

struct Built {
    key: BlockKey,
    draws: Vec<Draw>,
    art: Vec<(Key, Option<Art>)>,
}

struct Block {
    /// Opaque sprites in the GPU sprite buffer: (offset, len) = land | walls | roofs.
    range: (u32, u32),
    /// How many sprites at the start of `range` are ground.
    land: u32,
    /// Wall/prop statics after land (before interior floors).
    walls: u32,
    /// Elevated interior floors (under a roof tile) — stencil receivers for indoor leans.
    floors: u32,
    /// Opaque roof / deck pieces (FLAG_ROOF).
    roofs: u32,
    /// Foliage after grass blades so meadow overlay cannot cover trees.
    foliage: u32,
    translucent: Vec<GpuSprite>,
    casters: Vec<GpuSprite>,
    /// Unused (kept so block layout stays stable across hot reloads).
    roof_marks: Vec<GpuSprite>,
    crowns: Vec<CrownEmitter>,
    /// Contiguous atlas-layer runs in the opaque GPU slice (land + statics).
    layer_runs: u32,
    last_used: u64,
    /// Highest landing Z per cell in this 8×8 (land, floors, roofs). Particle hit surface.
    floor: [i8; 64],
}

/// Deciduous canopy in world pixels. Visual emitters only.
#[derive(Clone, Copy, Debug)]
pub struct CrownEmitter {
    pub rect: [f32; 4],
    pub diag: i32,
    pub sub: f32,
}

/// View rectangle in world pixels.
#[derive(Clone, Copy, Debug)]
pub struct View {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Screen → world tile at relief height `z` (`screen_pos` inverse).
fn unproject_screen(sx: f32, sy: f32, z: f32) -> (f32, f32) {
    let a = (sx + 22.0) / 22.0; // x - y
    let s = (sy + 22.0 + z * 4.0) / 22.0; // x + y
    ((a + s) * 0.5, (s - a) * 0.5)
}

/// World-tile AABB visible in a camera rectangle (same space as rain/snow spawn).
/// Corners unprojected at z=0 and z=127 so high relief still maps into the tile AABB.
pub fn visible_world(view: View) -> (f32, f32, f32, f32) {
    let mut pts = Vec::with_capacity(8);
    for z in [0.0_f32, 127.0] {
        pts.push(unproject_screen(view.x, view.y, z));
        pts.push(unproject_screen(view.x + view.w, view.y, z));
        pts.push(unproject_screen(view.x, view.y + view.h, z));
        pts.push(unproject_screen(view.x + view.w, view.y + view.h, z));
    }
    let min_x = pts.iter().map(|p| p.0).fold(f32::MAX, f32::min);
    let max_x = pts.iter().map(|p| p.0).fold(f32::MIN, f32::max);
    let min_y = pts.iter().map(|p| p.1).fold(f32::MAX, f32::min);
    let max_y = pts.iter().map(|p| p.1).fold(f32::MIN, f32::max);
    (min_x, max_x, min_y, max_y)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub visible_blocks: usize,
    pub missing_blocks: usize,
    pub in_flight: usize,
    pub integrated_this_frame: usize,
    pub cached_blocks: usize,
    pub sprites_free: u32,
    pub atlas_layers: u32,
    pub atlas_resets: u32,
    /// Texture-sorted runs across visible baked blocks.
    pub layer_runs: u32,
}

/// GPU work produced by one `World::update`.
#[derive(Default)]
pub struct Changes {
    pub atlas: Vec<Upload>,
    /// Opaque sprites to write at an offset of the sprite buffer.
    pub sprites: Vec<(u32, Vec<GpuSprite>)>,
    /// Replacement translucent list, back to front, when it changed.
    pub translucent: Option<Vec<GpuSprite>>,
    /// Replacement shadow caster list when it changed.
    pub shadows: Option<Vec<GpuSprite>>,
    /// Roof sprites for stencil-marking receivers of late projection shadows.
    pub roof_marks: Option<Vec<GpuSprite>>,
    /// Ranges of the sprite buffer to draw, merged where adjacent: ground, walls, then roofs
    /// (roofs after projection shadows so interior leans are not stamped on the roof deck).
    pub land_ranges: Vec<(u32, u32)>,
    pub static_ranges: Vec<(u32, u32)>,
    /// Elevated interior floors (stencil=3 for indoor shadow clip).
    pub floor_ranges: Vec<(u32, u32)>,
    pub roof_ranges: Vec<(u32, u32)>,
    pub foliage_ranges: Vec<(u32, u32)>,
}

pub struct World {
    install: Arc<Install>,
    facet: Arc<Facet>,
    cache: SpriteCache,
    /// Art some worker already decoded or is decoding for the current atlas.
    claimed: Arc<Mutex<HashSet<Key>>>,
    requests: Option<Sender<BlockKey>>,
    results: Receiver<Built>,
    workers: Vec<std::thread::JoinHandle<()>>,
    in_flight: HashSet<BlockKey>,
    blocks: HashMap<BlockKey, Block>,
    alloc: RangeAlloc,
    visible: Vec<BlockKey>,
    frame: u64,
    particle_art: Option<ParticleArt>,
    pinned: Vec<(Image, Option<AtlasRect>)>,
    pub stats: Stats,
}

impl World {
    pub fn new(install: Arc<Install>, facet: Arc<Facet>, atlas_layers: u32, sprite_capacity: u32) -> Self {
        let (req_tx, req_rx) = channel::<BlockKey>();
        let (res_tx, res_rx) = channel::<Built>();
        let req_rx = Arc::new(Mutex::new(req_rx));
        let claimed = Arc::new(Mutex::new(HashSet::new()));
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().saturating_sub(1).clamp(1, 6));
        let workers = (0..threads)
            .map(|i| {
                let (install, facet) = (install.clone(), facet.clone());
                let (req_rx, res_tx, claimed) = (req_rx.clone(), res_tx.clone(), claimed.clone());
                std::thread::Builder::new()
                    .name(format!("herald-block-{i}"))
                    .spawn(move || worker(&install, &facet, &req_rx, &res_tx, &claimed))
                    .expect("spawn block worker")
            })
            .collect();
        Self {
            install,
            facet,
            cache: SpriteCache::new(atlas_layers),
            claimed,
            requests: Some(req_tx),
            results: res_rx,
            workers,
            in_flight: HashSet::new(),
            blocks: HashMap::new(),
            alloc: RangeAlloc::new(sprite_capacity),
            visible: Vec::new(),
            frame: 0,
            particle_art: None,
            pinned: Vec::new(),
            stats: Stats::default(),
        }
    }

    pub fn max_atlas_layers(&self) -> u32 {
        self.cache.atlas.max_layers()
    }

    fn blocks_in(facet: &Facet, view: View) -> Vec<BlockKey> {
        let (l, r) = (view.x - MARGIN_SIDE, view.x + view.w + MARGIN_SIDE);
        let (t, b) = (view.y - MARGIN_DOWN, view.y + view.h + MARGIN_UP);
        // Unproject view corners at z=0 and z=127 — high relief shifts content up on screen
        // (`-z*4`), so a z=0-only inverse misses hill blocks that still draw in the viewport.
        let mut min_x = i32::MAX;
        let mut max_x = i32::MIN;
        let mut min_y = i32::MAX;
        let mut max_y = i32::MIN;
        for z in [0.0_f32, 127.0] {
            for (px, py) in [(l, t), (r, t), (l, b), (r, b)] {
                let (wx, wy) = unproject_screen(px, py, z);
                min_x = min_x.min(wx.floor() as i32);
                max_x = max_x.max(wx.ceil() as i32);
                min_y = min_y.min(wy.floor() as i32);
                max_y = max_y.max(wy.ceil() as i32);
            }
        }
        let (bw, bh) = (facet.blocks_x() as i32, facet.blocks_y() as i32);
        let mut out = Vec::new();
        let mut z_max_visible = i8::MIN;
        for bx in min_x.div_euclid(8).max(0)..=max_x.div_euclid(8).min(bw - 1) {
            for by in min_y.div_euclid(8).max(0)..=max_y.div_euclid(8).min(bh - 1) {
                let z_max = block_terrain_z_max(facet, bx, by);
                z_max_visible = z_max_visible.max(z_max);
                // z=0 diamond centre; high land/statics sit `z*4` px higher (smaller screen Y).
                let (cx, cy0) = (((bx - by) * 8) as f32 * 22.0, ((bx + by) * 8 + 8) as f32 * 22.0 - 22.0);
                let lift = z_max as f32 * 4.0;
                // Tall statics above the cell (MARGIN_UP already on view); keep ±176 tile span.
                let y_lo = cy0 - lift - 176.0;
                let y_hi = cy0 + 176.0;
                if cx + 176.0 >= l && cx - 176.0 <= r && y_hi >= t && y_lo <= b {
                    out.push((bx, by));
                }
            }
        }
        static mut Z_LOG: u32 = 0;
        unsafe {
            Z_LOG += 1;
            if Z_LOG % 120 == 1 {
                eprintln!(
                    "herald blocks_in n={} z_max_sample={} view=({:.0},{:.0},{:.0}x{:.0})",
                    out.len(),
                    z_max_visible,
                    view.x,
                    view.y,
                    view.w,
                    view.h
                );
            }
        }
        let (vx, vy) = (view.x + view.w / 2.0, view.y + view.h / 2.0);
        out.sort_by_key(|&(bx, by)| {
            let (cx, cy) = (((bx - by) * 8) as f32 * 22.0, ((bx + by) * 8 + 8) as f32 * 22.0);
            ((cx - vx).powi(2) + (cy - vy).powi(2)) as i64
        });
        out
    }

    fn request(&mut self, key: BlockKey) {
        if self.in_flight.len() < MAX_IN_FLIGHT
            && !self.blocks.contains_key(&key)
            && self.in_flight.insert(key)
            && let Some(tx) = &self.requests
        {
            let _ = tx.send(key);
        }
    }

    fn reset_atlas(&mut self) {
        let layers = self.cache.atlas.max_layers();
        self.cache = SpriteCache::new(layers);
        self.claimed.lock().unwrap().clear();
        self.blocks.clear();
        self.alloc.clear();
        self.particle_art = None;
        for p in &mut self.pinned {
            p.1 = None;
        }
        self.stats.atlas_resets += 1;
        self.restitch_pinned();
    }

    /// Keeps a small image in the atlas across resets (title UI). Packed before map art.
    pub fn pin_image(&mut self, image: Image) -> usize {
        let rect = self.cache.atlas.insert(image.clone(), None);
        self.pinned.push((image, rect));
        self.pinned.len() - 1
    }

    pub fn pinned_rect(&self, i: usize) -> Option<AtlasRect> {
        self.pinned.get(i).and_then(|p| p.1)
    }

    fn restitch_pinned(&mut self) {
        for (img, rect) in &mut self.pinned {
            if rect.is_none() {
                *rect = self.cache.atlas.insert(img.clone(), None);
            }
        }
    }

    pub fn particle_art(&mut self) -> Option<ParticleArt> {
        if self.particle_art.is_none() {
            let leaf = self.cache.atlas.insert(fx::particle_image(0), None)?;
            let flake = self.cache.atlas.insert(fx::particle_image(1), None)?;
            let drop = self.cache.atlas.insert(fx::particle_image(2), None)?;
            let splash = self.cache.atlas.insert(fx::particle_image(3), None)?;
            let puddle = self.cache.atlas.insert(fx::particle_image(5), None)?;
            self.particle_art = Some(ParticleArt { leaf, flake, drop, splash, puddle });
        }
        self.particle_art
    }

    pub fn deciduous_crowns(&self) -> Vec<CrownEmitter> {
        self.visible.iter().filter_map(|k| self.blocks.get(k)).flat_map(|b| b.crowns.iter().copied()).collect()
    }

    /// Terrain cell Z only (how land is drawn). Spawn unproject uses this so flakes stay on tiles.
    pub fn terrain_z(&self, x: i32, y: i32) -> f32 {
        self.facet.z(x, y) as f32
    }

    /// Solid surface under a tile: terrain, floors, roofs, and house walls.
    /// House tiles used to be skipped, so rain fell through buildings to the ground underneath.
    pub fn mobile_at(
        &mut self,
        body: u16,
        hue: u16,
        group: u8,
        dir: u8,
        frame: u8,
        wx: f32,
        wy: f32,
        layer: u8,
    ) -> Option<crate::sprites::GpuSprite> {
        let foot = self.walk_z_f(wx, wy);
        let pz = self.mobile_priority_at(foot);
        self.cache.mobile_world(
            &self.install,
            &self.facet,
            body,
            hue,
            group,
            dir,
            frame,
            wx,
            wy,
            foot,
            pz,
            layer,
        )
    }

    pub fn mobile_stack(
        &mut self,
        parts: &[(u16, u16)],
        group: u8,
        dir: u8,
        frame: u8,
        wx: f32,
        wy: f32,
    ) -> Option<crate::sprites::GpuSprite> {
        let foot = self.walk_z_f(wx, wy);
        let pz = self.mobile_priority_at(foot);
        self.cache.mobile_stack(
            &self.install,
            &self.facet,
            parts,
            group,
            dir,
            frame,
            wx,
            wy,
            foot,
            pz,
        )
    }

    pub fn preload_mobile(&mut self, body: u16, group: u8, dir: u8, frame: u8) {
        self.cache.preload_mobile(&self.install, body, group, dir, frame);
    }

    pub fn preload_mobile_stack(&mut self, parts: &[(u16, u16)], group: u8, dir: u8, frame: u8) {
        self.cache.preload_mobile_stack(&self.install, parts, group, dir, frame);
    }

    /// Walkable height at fractional coords (terrain Z is bilinear across tile corners).
    /// Character foot in the same UV space as procedural grass (`screen_px / 22`).
    pub fn foot_world_uv(&self, wx: f32, wy: f32) -> [f32; 2] {
        let foot = self.walk_z_f(wx, wy);
        let (sx, sy) = scene::land_surface_anchor(&self.install, &self.facet, wx, wy, foot);
        [sx / 22.0, sy / 22.0]
    }

    pub fn walk_z_f(&self, wx: f32, wy: f32) -> f32 {
        use uo_assets::tiledata::flags;
        let ix = wx.floor() as i32;
        let iy = wy.floor() as i32;
        let mut z = scene::land_z_bilinear(&self.facet, wx, wy);
        let land_i = self.facet.z(ix, iy);
        for s in self.facet.statics_on(ix, iy) {
            let Some(data) = self.install.tiledata.statics.get(s.graphic as usize) else {
                continue;
            };
            if data.is(flags::IMPASSABLE) || data.is(flags::BACKGROUND) {
                continue;
            }
            if crate::sprites::is_roof(data) || data.is(flags::WALL) || data.is(flags::WINDOW) || data.is(flags::DOOR) {
                continue;
            }
            if data.is(flags::SURFACE) || data.height <= 4 {
                if s.z >= land_i - 3 {
                    z = z.max(s.z as f32);
                }
            }
        }
        let bx = ix.div_euclid(8);
        let by = iy.div_euclid(8);
        if let Some(b) = self.blocks.get(&(bx, by)) {
            let i = (iy.rem_euclid(8) * 8 + ix.rem_euclid(8)) as usize;
            let f = b.floor[i];
            if f >= land_i - 2 && f <= land_i + 12 {
                z = z.max(f.min(land_i + 8) as f32);
            }
        }
        z
    }

    /// Walkable height: terrain and floors, not wall/roof caps from `ground_z`.
    pub fn walk_z(&self, x: i32, y: i32) -> i8 {
        self.walk_z_f(x as f32 + 0.5, y as f32 + 0.5).round() as i8
    }

    /// Draw priority on the same scale as map statics at this tile (below roofs/walls above).
    /// Tie-break: mobiles draw after statics; tall foliage still wins via higher PriorityZ depth.
    pub fn mobile_priority(&self, x: i32, y: i32) -> i32 {
        self.mobile_priority_at(self.walk_z_f(x as f32 + 0.5, y as f32 + 0.5))
    }

    fn mobile_priority_at(&self, foot_z: f32) -> i32 {
        // Just above foot Z so co-tile floors lose and walls (higher PriorityZ) still win.
        foot_z.round() as i32 + 1
    }

    /// Walls, impassables, and blocking map objects.
    pub fn mobile_blocked(&self, x: i32, y: i32) -> bool {
        let Some(cell) = self.facet.cell(x, y) else {
            return true;
        };
        let land = match self.install.tiledata.land.get(cell.graphic as usize) {
            Some(t) => t,
            None => return true,
        };
        if land.is(uo_assets::tiledata::flags::IMPASSABLE) {
            return true;
        }
        let wz = self.walk_z(x, y);
        use uo_assets::tiledata::flags;
        for s in self.facet.statics_on(x, y) {
            let Some(data) = self.install.tiledata.statics.get(s.graphic as usize) else {
                continue;
            };
            if data.is(flags::IMPASSABLE) {
                return true;
            }
            if data.is(flags::WALL) || data.is(flags::WINDOW) || data.is(flags::DOOR) {
                let top = s.z as i32 + data.height as i32;
                if top >= wz as i32 + 5 && s.z <= wz + 3 {
                    return true;
                }
            }
        }
        false
    }

    pub fn drain_atlas_pending(&mut self) -> Vec<crate::atlas::Upload> {
        std::mem::take(&mut self.cache.atlas.pending)
    }

    pub fn ground_z(&self, x: i32, y: i32) -> f32 {
        let land = self.facet.z(x, y);
        let bx = x.div_euclid(8);
        let by = y.div_euclid(8);
        let floor = self.blocks.get(&(bx, by)).map(|b| {
            let i = (y.rem_euclid(8) * 8 + x.rem_euclid(8)) as usize;
            b.floor[i]
        });
        floor.unwrap_or(land).max(land) as f32
    }

    /// Frees least recently used blocks outside `keep` until `len` sprites fit.
    fn alloc_evicting(&mut self, len: u32, keep: &HashSet<BlockKey>) -> Option<u32> {
        if let Some(off) = self.alloc.alloc(len) {
            return Some(off);
        }
        let mut lru: Vec<_> =
            self.blocks.iter().filter(|(k, _)| !keep.contains(k)).map(|(k, b)| (b.last_used, *k)).collect();
        lru.sort_unstable();
        for (_, k) in lru {
            let b = self.blocks.remove(&k).unwrap();
            self.alloc.release(b.range.0, b.range.1);
            if let Some(off) = self.alloc.alloc(len) {
                return Some(off);
            }
        }
        None
    }

    /// Integrates finished blocks for up to `budget`, requests missing and prefetch blocks, and
    /// returns the GPU changes. `wait` blocks until every visible block is built (offscreen shots).
    pub fn update(&mut self, view: View, budget: Duration, wait: bool) -> Changes {
        let start = Instant::now();
        self.frame += 1;
        self.restitch_pinned();
        let _ = self.particle_art();
        let mut changes = Changes::default();
        let visible = Self::blocks_in(&self.facet, view);
        let mut visible_changed = visible != self.visible;
        self.visible = visible;
        let keep: HashSet<BlockKey> = self.visible.iter().copied().collect();

        for i in 0..self.visible.len() {
            let key = self.visible[i];
            match self.blocks.get_mut(&key) {
                Some(b) => b.last_used = self.frame,
                None => self.request(key),
            }
        }
        // One extra 8×8 ring around the visible set so walking never falls back to an empty hole.
        let (bw, bh) = (self.facet.blocks_x() as i32, self.facet.blocks_y() as i32);
        for i in 0..self.visible.len() {
            let (bx, by) = self.visible[i];
            for dx in -1..=1 {
                for dy in -1..=1 {
                    let (x, y) = (bx + dx, by + dy);
                    if x >= 0 && y >= 0 && x < bw && y < bh {
                        self.request((x, y));
                    }
                }
            }
        }
        let ahead = View {
            x: view.x - view.w * PREFETCH,
            y: view.y - view.h * PREFETCH,
            w: view.w * (1.0 + 2.0 * PREFETCH),
            h: view.h * (1.0 + 2.0 * PREFETCH),
        };
        for key in Self::blocks_in(&self.facet, ahead) {
            self.request(key);
        }

        let mut integrated = 0;
        loop {
            let missing: Vec<BlockKey> = if wait {
                self.visible.iter().filter(|k| !self.blocks.contains_key(k)).copied().collect()
            } else {
                Vec::new()
            };
            for &k in &missing {
                self.request(k);
            }
            let built = if !missing.is_empty() {
                match self.results.recv_timeout(Duration::from_secs(10)) {
                    Ok(b) => b,
                    Err(_) => break,
                }
            } else if start.elapsed() < budget || integrated == 0 {
                match self.results.try_recv() {
                    Ok(b) => b,
                    Err(_) => break,
                }
            } else {
                break;
            };
            self.in_flight.remove(&built.key);
            for (key, img) in built.art {
                self.cache.insert(key, img);
            }
            if self.blocks.contains_key(&built.key) {
                continue;
            }
            let sprites = self.cache.build(&self.install, &built.draws);
            let crowns: Vec<CrownEmitter> = sprites
                .iter()
                .filter(|s| s.flags_hue & FLAG_DECIDUOUS != 0)
                .map(|s| CrownEmitter { rect: s.rect, diag: s.diag, sub: s.sub })
                .collect();
            if self.cache.atlas.full {
                self.reset_atlas();
                changes = Changes::default();
                visible_changed = true;
                for i in 0..self.visible.len() {
                    let key = self.visible[i];
                    self.in_flight.remove(&key);
                    self.request(key);
                }
                // Stop stuffing map art this frame so the viewer can re-preload mobiles (heads/hair).
                break;
            }
            let (translucent, opaque): (Vec<_>, Vec<_>) =
                sprites.into_iter().partition(|s| s.flags_hue & FLAG_TRANSLUCENT != 0);
            let (mut opaque, mut statics): (Vec<_>, Vec<_>) =
                opaque.into_iter().partition(|s| s.flags_hue & FLAG_GROUND != 0);
            let roof_bits = FLAG_ROOF | FLAG_ROOF_LO;
            let (mut roofs, mut walls): (Vec<_>, Vec<_>) = statics
                .into_iter()
                .partition(|s| s.flags_hue & roof_bits != 0);
            let (mut foliage, mut walls): (Vec<_>, Vec<_>) = walls
                .into_iter()
                .partition(|s| s.flags_hue & FLAG_FOLIAGE != 0);
            // All elevated FLAG_GROUND decks (1st + 2nd+ story), not only cells that also
            // carry a ROOF piece — upper floors often sit under another floor, not a roof bit.
            let mut roof_tiles: HashSet<(u32, u32)> =
                roofs.iter().map(|s| (s.tile_x, s.tile_y)).collect();
            for s in translucent.iter().filter(|s| s.flags_hue & roof_bits != 0) {
                roof_tiles.insert((s.tile_x, s.tile_y));
            }
            let (mut floors, terrain): (Vec<_>, Vec<_>) = opaque.into_iter().partition(|s| {
                if s.flags_hue & (FLAG_LAND | FLAG_STRETCHED) != 0 {
                    return false;
                }
                let (tx, ty) = (s.tile_x as i32, s.tile_y as i32);
                let z = SpriteCache::static_tile_z(s);
                // Decks over water (piers, bridges) count as floors however shallow the bottom is.
                z > self.facet.z(tx, ty) + 8
                    || scene::sea_level_at(&self.install, &self.facet, tx, ty)
                        .is_some_and(|sea| z as i32 >= sea + DECK_OVER_SEA_Z)
            });
            opaque = terrain;
            // Bridge/pier planks are FLAG_RELIEF (height>0) so they landed in `walls`. Move them
            // to floors so stencil=3 rejects outdoor shadows — otherwise deck diamonds paint the boards.
            let house_bits_early = FLAG_HOUSE | FLAG_HOUSE_LO;
            let (deck_boards, walls_rest): (Vec<_>, Vec<_>) = walls.into_iter().partition(|s| {
                if s.flags_hue & house_bits_early != 0 {
                    return false;
                }
                let z = SpriteCache::static_tile_z(s) as i32;
                let Some(sea) =
                    scene::sea_level_at(&self.install, &self.facet, s.tile_x as i32, s.tile_y as i32)
                else {
                    return false;
                };
                if z < sea + DECK_OVER_SEA_Z {
                    return false;
                }
                // Tall shafts near the waterline are piles, not planks — keep in walls so
                // the waterline clip can hide the submerged cube (floors skip that pass).
                if s.rect[3] >= 40.0 && z <= sea + 8 {
                    return false;
                }
                true
            });
            walls = walls_rest;
            floors.extend(deck_boards);
            // Highest walkable interior Z per cell (for indoor lean foot + indoor test).
            let mut floor_z: HashMap<(u32, u32), i8> = HashMap::new();
            for s in floors.iter() {
                let z = SpriteCache::static_tile_z(s);
                let key = (s.tile_x, s.tile_y);
                match floor_z.get(&key) {
                    Some(&prev) if prev >= z => {}
                    _ => {
                        floor_z.insert(key, z);
                    }
                }
            }
            let floor_tiles: HashSet<(u32, u32)> = floor_z.keys().copied().collect();
            sort_by_atlas_layer(&mut opaque);
            sort_by_atlas_layer(&mut walls);
            sort_by_atlas_layer(&mut floors);
            sort_by_atlas_layer(&mut roofs);
            sort_by_atlas_layer(&mut foliage);
            let land = opaque.len() as u32;
            // Shadow proxies: the sun never sees the sprites. Each building or deck cell is a
            // solid prism (iso diamond × height); trees are a trunk capsule + a crown sphere.
            // Contact shade around the footprint seats the wall on the ground without a gap.
            let house_bits = FLAG_HOUSE | FLAG_HOUSE_LO;
            let mut house_n = 0u32;
            let mut tree_n = 0u32;
            let mut casters = Vec::new();
            let mut solid: HashMap<(u32, u32), (i32, i32)> = HashMap::new();
            let mut raise = |cell: (u32, u32), bottom: i32, top: i32| {
                let e = solid.entry(cell).or_insert((bottom, top));
                *e = (e.0.min(bottom), e.1.max(top));
            };
            for s in roofs.iter().chain(translucent.iter().filter(|s| s.flags_hue & roof_bits != 0)) {
                let z = SpriteCache::static_tile_z(s) as i32;
                raise((s.tile_x, s.tile_y), z, z + ROOF_TILE_Z);
            }
            for s in floors.iter() {
                let z = SpriteCache::static_tile_z(s) as i32;
                let (tx, ty) = (s.tile_x as i32, s.tile_y as i32);
                let over_sea = scene::sea_level_at(&self.install, &self.facet, tx, ty)
                    .is_some_and(|sea| z >= sea + DECK_OVER_SEA_Z);
                if z > self.facet.z(tx, ty) as i32 + 8 || over_sea {
                    raise((s.tile_x, s.tile_y), z - 1, z);
                }
            }
            for d in &built.draws {
                let DrawKind::Static { graphic, .. } = d.kind else { continue };
                let Some(data) = self.install.tiledata.statics.get(graphic as usize) else { continue };
                if is_roof(data) || !data.is(flags::SURFACE) {
                    continue;
                }
                let (x, y, z) = d.tile;
                let Some(sea) = scene::sea_level_at(&self.install, &self.facet, x, y) else { continue };
                let z = z as i32;
                // Thin deck planks above the water.
                if data.height <= 3 && z - sea >= DECK_OVER_SEA_Z {
                    raise((x as u32, y as u32), z - 1, z);
                }
                // Bridge pillars: tall stone stacks from the seabed up.
                if data.height >= 5 && z <= sea + 6 {
                    raise((x as u32, y as u32), z, z + data.height as i32);
                }
            }
            let shadow_src = walls.iter().chain(foliage.iter()).chain(translucent.iter());
            for s in shadow_src.filter(|s| s.flags_hue & FLAG_SHADOW_CASTER != 0) {
                if s.flags_hue & roof_bits != 0 {
                    continue;
                }
                if s.rect[3] < 40.0 {
                    continue;
                }
                let (tx, ty) = (s.tile_x as i32, s.tile_y as i32);
                let z = SpriteCache::static_tile_z(s) as i32;
                // Pier/bridge piles: raise a tall solid so the column soft-pad pass sees them.
                // Do NOT emit tree orbs here — land stencil rejects water and looked empty.
                if let Some(sea) = scene::sea_level_at(&self.install, &self.facet, tx, ty) {
                    if z <= sea + 8 {
                        raise(
                            (s.tile_x, s.tile_y),
                            sea.min(z),
                            sea.min(z) + BRIDGE_COLUMN_Z + 2,
                        );
                        continue;
                    }
                }
                if s.flags_hue & house_bits != 0 {
                    raise(
                        (s.tile_x, s.tile_y),
                        z,
                        z + ((s.rect[3] - 44.0) / 4.0).max(0.0) as i32,
                    );
                } else if s.flags_hue & FLAG_TRANSLUCENT == 0 {
                    // Tree / post: round proxies. One for the trunk, one for the crown.
                    let ground = standing_ground_z(
                        &self.install,
                        &self.facet,
                        s.tile_x as i32,
                        s.tile_y as i32,
                    ) as i32;
                    let (sx, sy) = scene::screen_pos(s.tile_x as i32, s.tile_y as i32, ground);
                    let h = s.rect[3].min(SHADOW_MAX_HEIGHT_Z as f32 * 4.0);
                    let w = s.rect[2];
                    let trunk_top = (h * 0.35).max(28.0);
                    let crown_bot = (h * 0.20).max(16.0);
                    let mut trunk: GpuSprite = bytemuck::Zeroable::zeroed();
                    trunk.rect = [sx as f32 + 22.0, sy as f32 + 22.0, 0.0, (w * 0.16).clamp(7.0, 14.0)];
                    trunk.lift = [3.0, trunk_top, 1.0, (w * 0.12).clamp(5.0, 11.0)];
                    trunk.uv = [CONTACT_TREE_PX, 0.0, 0.0, 0.0];
                    trunk.diag = s.tile_x as i32 + s.tile_y as i32;
                    trunk.tile_x = s.tile_x;
                    trunk.tile_y = s.tile_y;
                    casters.push(trunk);
                    let mut crown: GpuSprite = bytemuck::Zeroable::zeroed();
                    crown.rect = [
                        sx as f32 + 22.0,
                        sy as f32 + 22.0,
                        crown_bot,
                        (w * 0.38).clamp(16.0, 36.0),
                    ];
                    crown.lift = [3.0, h * 0.92, 1.0, (w * 0.28).clamp(12.0, 28.0)];
                    crown.uv = [0.0, 0.0, 0.0, 0.0];
                    crown.diag = trunk.diag;
                    crown.tile_x = s.tile_x;
                    crown.tile_y = s.tile_y;
                    casters.push(crown);
                    tree_n += 1;
                }
            }
            for (&(tx, ty), &(bottom, top)) in &solid {
                let (x, y) = (tx as i32, ty as i32);
                let over_water = scene::sea_level_at(&self.install, &self.facet, x, y);
                // Land next to the sea is a bridge/pier approach: its yard pad would look like
                // the span's shadow crawling onto the shore — skip it.
                if over_water.is_none() {
                    // Bridge/pier approaches sit several tiles inland — their yard pads read as
                    // the span's shadow on the shore. Skip anything within 3 of the sea.
                    let mut shore = false;
                    for dy in -3..=3 {
                        for dx in -3..=3 {
                            if dx == 0 && dy == 0 { continue; }
                            if scene::sea_level_at(&self.install, &self.facet, x + dx, y + dy).is_some() {
                                shore = true;
                                break;
                            }
                        }
                        if shore { break; }
                    }
                    if shore {
                        continue;
                    }
                }
                // Keep the raw solid span — `bottom.max(sea)` below would crush pier posts
                // (seabed→deck) into a 2z stub and they would never count as columns.
                let (solid_bottom, solid_top) = (bottom, top);
                let (ground, bottom, min_height, edge_contact) = match over_water {
                    // Decks: footprint only on water, no throw/contact onto land.
                    // min_height 1 so shallow piers still shade the water under them.
                    Some(sea) => (sea, bottom.max(sea), 1, 0.0),
                    None => {
                        let yard = yard_ground_z(&self.install, &self.facet, x, y);
                        (yard, yard, SHADOW_MIN_HEIGHT_Z, CONTACT_WALL_PX)
                    }
                };
                let height = (top - ground).min(SHADOW_MAX_HEIGHT_Z);
                if height < min_height {
                    continue;
                }
                let sea = over_water;
                let over_water = sea.is_some();
                // Only the wet cell touching land — a wide radius wiped whole piers of shadows.
                // Shore bleed is handled by the water stencil mark + soft small diamonds.
                let near_land = over_water
                    && [(-1, 0), (1, 0), (0, -1), (0, 1)].into_iter().any(|(dx, dy)| {
                        scene::sea_level_at(&self.install, &self.facet, x + dx, y + dy).is_none()
                    });
                // Pillars: raw solid from seabed up (not the sea-clamped bottom).
                let column = over_water
                    && solid_bottom <= sea.unwrap() + 4
                    && (solid_top - solid_bottom) >= BRIDGE_COLUMN_Z;
                if near_land && !column {
                    continue;
                }
                // Over-water solids that are not pillars: no deck stamp (those painted square
                // pads on the boards and locked once-bit). Pillars get a soft early water pad.
                if over_water && !column {
                    continue;
                }
                // Contact only on the silhouette: an interior cell's soft pad reads as a square
                // on the yard and "slides" off the wall.
                let edge = [(-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (-1, 1), (1, -1), (1, 1)]
                    .into_iter()
                    .any(|(dx, dy)| !solid.contains_key(&((tx as i32 + dx) as u32, (ty as i32 + dy) as u32)));
                let contact = if edge && !over_water { edge_contact } else { 0.0 };
                let (sx, sy) = scene::screen_pos(x, y, ground);
                if column {
                    // One large soft blob biased onto open water — tiny per-tile pads read as
                    // segmented diamonds under the span (tile step ≈31px, old R≈15).
                    let mut wsum_x = 0.0f32;
                    let mut wsum_y = 0.0f32;
                    let mut wn = 0u32;
                    for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (-1, 1), (1, -1), (1, 1)] {
                        let (cx, cy) = (x + dx, y + dy);
                        if scene::sea_level_at(&self.install, &self.facet, cx, cy).is_none() {
                            continue;
                        }
                        if solid.contains_key(&(cx as u32, cy as u32)) {
                            continue;
                        }
                        let (psx, psy) = scene::screen_pos(cx, cy, ground);
                        wsum_x += psx as f32 + 22.0;
                        wsum_y += psy as f32 + 22.0;
                        wn += 1;
                    }
                    let (fx, fy) = if wn > 0 {
                        // Mild pull onto open water so the pad isn't buried under the post.
                        (
                            (sx as f32 + 22.0) * 0.55 + (wsum_x / wn as f32) * 0.45,
                            (sy as f32 + 22.0) * 0.55 + (wsum_y / wn as f32) * 0.45,
                        )
                    } else {
                        (sx as f32 + 22.0, sy as f32 + 22.0)
                    };
                    let mut foot: GpuSprite = bytemuck::Zeroable::zeroed();
                    foot.rect = [fx, fy, 0.0, 0.0];
                    // lift.w = soft radius (px); vs/fs read it for column feet.
                    foot.lift = [2.0, 0.0, 1.0, BRIDGE_COLUMN_R];
                    foot.uv = [-1.0, 1.0, 0.0, 0.0];
                    foot.diag = x + y;
                    foot.tile_x = tx;
                    foot.tile_y = ty;
                    casters.push(foot);
                    house_n += 1;
                    continue;
                }
                let mut sh: GpuSprite = bytemuck::Zeroable::zeroed();
                // rect.z / lift.y = height span in px; uv.x = contact; uv.y = 1 → deck over water.
                sh.rect = [
                    sx as f32 + 22.0,
                    sy as f32 + 22.0,
                    if over_water { 0.0 } else { (bottom - ground).min(height) as f32 * 4.0 },
                    0.0,
                ];
                sh.lift = [
                    2.0,
                    if over_water { 0.0 } else { height as f32 * 4.0 },
                    1.0,
                    0.0,
                ];
                sh.uv = [contact, if over_water { 1.0 } else { 0.0 }, 0.0, 0.0];
                sh.diag = x + y;
                sh.tile_x = tx;
                sh.tile_y = ty;
                casters.push(sh);
                house_n += 1;
            }
            if house_n + tree_n > 0 {
                eprintln!(
                    "herald shadow_proxies block={:?} cells={} trees={}",
                    built.key, house_n, tree_n
                );
            }
            sort_by_atlas_layer(&mut casters);
            let walls_n = walls.len() as u32;
            let floors_n = floors.len() as u32;
            let roofs_n = roofs.len() as u32;
            let foliage_n = foliage.len() as u32;
            let layer_runs = layer_run_count(&opaque)
                + layer_run_count(&walls)
                + layer_run_count(&floors)
                + layer_run_count(&roofs)
                + layer_run_count(&foliage);
            // Buffer order: land | walls | floors | roofs | foliage
            opaque.extend(walls);
            opaque.extend(floors);
            opaque.extend(roofs);
            opaque.extend(foliage);
            let len = opaque.len() as u32;
            let Some(off) = self.alloc_evicting(len, &keep) else { continue };
            if len > 0 {
                changes.sprites.push((off, opaque));
            }
            if keep.contains(&built.key) {
                visible_changed = true;
            }
            let floor = bake_floor(&self.install, &self.facet, built.key, &built.draws);
            self.blocks.insert(
                built.key,
                Block {
                    range: (off, len),
                    land,
                    walls: walls_n,
                    floors: floors_n,
                    roofs: roofs_n,
                    foliage: foliage_n,
                    translucent,
                    casters,
                    roof_marks: Vec::new(),
                    crowns,
                    layer_runs,
                    last_used: self.frame,
                    floor,
                },
            );
            integrated += 1;
        }
        changes.atlas = std::mem::take(&mut self.cache.atlas.pending);

        let visible: Vec<&Block> = self.visible.iter().filter_map(|k| self.blocks.get(k)).collect();
        changes.land_ranges = merge(visible.iter().map(|b| (b.range.0, b.land)).collect());
        changes.static_ranges = merge(
            visible
                .iter()
                .map(|b| (b.range.0 + b.land, b.walls))
                .collect(),
        );
        changes.floor_ranges = merge(
            visible
                .iter()
                .map(|b| (b.range.0 + b.land + b.walls, b.floors))
                .collect(),
        );
        changes.roof_ranges = merge(
            visible
                .iter()
                .map(|b| (b.range.0 + b.land + b.walls + b.floors, b.roofs))
                .collect(),
        );
        changes.foliage_ranges = merge(
            visible
                .iter()
                .map(|b| (b.range.0 + b.land + b.walls + b.floors + b.roofs, b.foliage))
                .collect(),
        );
        if visible_changed {
            let mut t: Vec<GpuSprite> = self
                .visible
                .iter()
                .filter_map(|k| self.blocks.get(k))
                .flat_map(|b| b.translucent.iter().copied())
                .collect();
            let depth = |s: &GpuSprite| s.diag as f64 + s.sub as f64;
            t.sort_by(|a, b| depth(a).total_cmp(&depth(b)));
            changes.translucent = Some(t);
            let casters: Vec<GpuSprite> = self
                .visible
                .iter()
                .filter_map(|k| self.blocks.get(k))
                .flat_map(|b| b.casters.iter().copied())
                .collect();
            eprintln!("herald proj_shadows visible casters={}", casters.len());
            changes.shadows = Some(casters);
            changes.roof_marks = Some(Vec::new());
        }

        self.stats.visible_blocks = self.visible.len();
        self.stats.missing_blocks = self.visible.iter().filter(|k| !self.blocks.contains_key(k)).count();
        self.stats.in_flight = self.in_flight.len();
        self.stats.integrated_this_frame = integrated;
        self.stats.cached_blocks = self.blocks.len();
        self.stats.sprites_free = self.alloc.free_total();
        self.stats.atlas_layers = self.cache.atlas.layers_used();
        self.stats.layer_runs = visible.iter().map(|b| b.layer_runs).sum();
        changes
    }
}

/// Max terrain Z in an 8×8 block (corners + centre) — drives screen-Y lift for block cull.
fn block_terrain_z_max(facet: &Facet, bx: i32, by: i32) -> i8 {
    let samples = [
        (0, 0),
        (7, 0),
        (0, 7),
        (7, 7),
        (4, 4),
        (2, 2),
        (5, 5),
        (2, 5),
        (5, 2),
    ];
    samples
        .iter()
        .map(|&(dx, dy)| facet.z(bx * 8 + dx, by * 8 + dy))
        .max()
        .unwrap_or(0)
}

/// Standing ground under a house tile: terrain + walkable SURFACE floors (not wall/roof caps).
fn standing_ground_z(install: &Install, facet: &Facet, x: i32, y: i32) -> i8 {
    let mut z = facet.z(x, y);
    let land = z;
    for s in facet.statics_on(x, y) {
        let Some(data) = install.tiledata.statics.get(s.graphic as usize) else {
            continue;
        };
        if is_house(data) && (data.is(flags::WALL) || data.is(flags::WINDOW) || data.is(flags::DOOR)) {
            continue;
        }
        if is_roof(data) {
            continue;
        }
        if data.is(flags::SURFACE) || data.height <= 4 {
            if s.z >= land - 3 {
                z = z.max(s.z);
            }
        }
    }
    z
}

/// Ground a building stands on, for its outdoor shadow: the terrain, or paving laid on it.
/// Unlike `standing_ground_z` it ignores upper floors — those are the building.
fn yard_ground_z(install: &Install, facet: &Facet, x: i32, y: i32) -> i32 {
    let land = facet.z(x, y) as i32;
    let mut z = land;
    for s in facet.statics_on(x, y) {
        let Some(data) = install.tiledata.statics.get(s.graphic as usize) else { continue };
        if is_roof(data) || !data.is(flags::SURFACE) {
            continue;
        }
        if (land - 3..=land + YARD_PAVING_Z).contains(&(s.z as i32)) {
            z = z.max(s.z as i32);
        }
    }
    z
}

/// Paving and thresholds this far above the terrain still count as the yard.
const YARD_PAVING_Z: i32 = 6;
/// A roof tile reaches about this far above its own z.
const ROOF_TILE_Z: i32 = 2;
/// Lower than this a building cell throws no shadow worth drawing.
const SHADOW_MIN_HEIGHT_Z: i32 = 5;
/// Towers are capped so their shadow does not cross half the screen.
const SHADOW_MAX_HEIGHT_Z: i32 = 56;
/// Soft contact shade around a wall / deck / trunk, in world pixels (~0.7–1 tile).
const CONTACT_WALL_PX: f32 = 18.0;
const CONTACT_DECK_PX: f32 = 14.0;
const CONTACT_TREE_PX: f32 = 20.0;
/// Bridge pillar: solid taller than this (z above sea) gets a foot pad on the water.
const BRIDGE_COLUMN_Z: i32 = 10;
/// Soft radial radius on water under a pile (must exceed ~tile step so pads merge).
const BRIDGE_COLUMN_R: f32 = 48.0;

/// How far above the water (z) a flat static must sit to be a deck that shades it.
const DECK_OVER_SEA_Z: i32 = 1;

/// Per-cell solid height: terrain, SURFACE floors, roofs, and house walls/windows/doors.
/// Walls use z+height (the top) so rain hits the building instead of leaking underneath.
fn bake_floor(install: &Install, facet: &Facet, key: BlockKey, draws: &[Draw]) -> [i8; 64] {
    let (bx, by) = key;
    let mut floor = [0i8; 64];
    for i in 0..64 {
        let x = bx * 8 + (i % 8) as i32;
        let y = by * 8 + (i / 8) as i32;
        floor[i] = facet.z(x, y);
    }
    for d in draws {
        let (x, y, z) = d.tile;
        if x.div_euclid(8) != bx || y.div_euclid(8) != by {
            continue;
        }
        let i = (y.rem_euclid(8) * 8 + x.rem_euclid(8)) as usize;
        let lift = match d.kind {
            DrawKind::Land { .. } | DrawKind::Stretched { .. } => z,
            DrawKind::Static { graphic, .. } => {
                let Some(data) = install.tiledata.statics.get(graphic as usize) else { continue };
                // Roofs + surfaces only. Wall tops sat above the roof deck, so rain died mid-air.
                if data.is(flags::WALL) || data.is(flags::WINDOW) || data.is(flags::DOOR) {
                    continue;
                }
                // Roof/surface tile z is the deck the drop should meet (not z+height — that floated above).
                if is_roof(data) || data.is(flags::SURFACE) {
                    z
                } else {
                    continue;
                }
            }
        };
        if lift > floor[i] {
            floor[i] = lift;
        }
    }
    floor
}

/// Sorts non-empty (offset, len) ranges and joins adjacent ones.
fn merge(mut ranges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    ranges.retain(|r| r.1 > 0);
    ranges.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for r in ranges {
        match out.last_mut() {
            Some(last) if last.0 + last.1 == r.0 => last.1 += r.1,
            _ => out.push(r),
        }
    }
    out
}

impl Drop for World {
    fn drop(&mut self) {
        self.requests = None;
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

fn worker(
    install: &Install,
    facet: &Facet,
    requests: &Mutex<Receiver<BlockKey>>,
    results: &Sender<Built>,
    claimed: &Mutex<HashSet<Key>>,
) {
    loop {
        let Ok(key) = requests.lock().unwrap().recv() else { return };
        let draws = scene::build_block(install, facet, key.0, key.1);
        let mut art = Vec::new();
        for d in &draws {
            let k = Key::of(d);
            if claimed.lock().unwrap().insert(k) {
                art.push((k, k.load(install)));
            }
        }
        if results.send(Built { key, draws, art }).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod life_tile {
    use super::*;
    use std::sync::Arc;
    #[test]
    fn britain_bbench_blocked() {
        let install = Arc::new(uo_assets::Install::open_default().unwrap());
        let facet = Arc::new(install.facet(5, false).unwrap()); // Britain
        let world = World::new(install, facet, 8, 400_000);
        let (x, y) = (1444, 1564);
        for s in world.facet.statics_on(x, y) {
            let n = &world.install.tiledata.statics[s.graphic as usize].name;
            eprintln!("static {:04x} z={} {}", s.graphic, s.z, n);
        }
        eprintln!("blocked={} walk_z={}", world.mobile_blocked(x, y), world.walk_z(x, y));
    }
}
