//! Converts scene draws into GPU sprite instances, loading art into the atlas on first use.

use std::collections::HashMap;

use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use uo_assets::tiledata::{StaticTile, flags};
use uo_assets::{Image, Install};

use crate::atlas::{Atlas, AtlasRect};
use crate::relief;
use crate::scene::{Draw, DrawKind};
use crate::tile_blend::{Cover, Sector};

pub const FLAG_STRETCHED: u32 = 0x1_0000;
pub const FLAG_PARTIAL_HUE: u32 = 0x2_0000;
pub const FLAG_TRANSLUCENT: u32 = 0x4_0000;
/// Weather/leaf particles: keep the translucent pass but use low coverage alpha.
pub const FLAG_PARTICLE: u32 = 0x2000_0000;
/// Copy in bit 15 so particle alpha/streaks still fire if the high interpolator half is dropped.
pub const FLAG_PARTICLE_LO: u32 = 0x8000;
/// Statics that cast a building or tree shadow onto the ground.
pub const FLAG_SHADOW_CASTER: u32 = 0x8_0000;
/// Statics shaded through their relief map.
pub const FLAG_RELIEF: u32 = 0x20_0000;
/// Tile has a packed relief map derived from `derived/tiles/mask` (land, tex, and flat statics).
pub const FLAG_MASK: u32 = 0x800_0000;
/// Walls, roofs, windows, doors: take seasonal tints and weather wet/snow.
pub const FLAG_HOUSE: u32 = 0x1000_0000;
/// Copy in bit 13 so house wet/season still fires if the high interpolator half is dropped.
pub const FLAG_HOUSE_LO: u32 = 0x2000;
/// Roof / stair pieces: snow composites onto the upper region of the tile art.
pub const FLAG_ROOF: u32 = 0x4000_0000;
/// Copy in bit 12 so roof snow still fires if bit 14 of each interpolator half is dropped.
pub const FLAG_ROOF_LO: u32 = 0x1000;
/// Any tree canopy (deciduous or conifer). Winter/snow tint in the shader.
pub const FLAG_FOLIAGE: u32 = 0x40_0000;
/// Deciduous canopy only: autumn colour and leaf-fall. Conifers are not tagged.
pub const FLAG_DECIDUOUS: u32 = 0x80_0000;
/// Flat land art (not a static floor), for winter ground snow.
pub const FLAG_LAND: u32 = 0x100_0000;
/// Title/menu sprites: skip hour tint.
pub const FLAG_UI: u32 = 0x200_0000;
/// Debug overlay: shader outputs opaque red, ignores atlas.
pub const FLAG_DEBUG: u32 = 0x400_0000;
/// Ground and flat statics lying on it (floors, roads), drawn before shadows so shadows fall on them.
pub const FLAG_GROUND: u32 = 0x10_0000;
/// Land grass: procedural blades in the fragment shader (world-space, seamless).
/// Lives in the low 16 so it survives the VS→FS interpolator split.
pub const FLAG_GRASS: u32 = 0x400;
/// Preferred foreign neighbour is grass — FS mixes toward procedural carpet (same space as FLAG_GRASS).
pub const FLAG_FOREIGN_GRASS: u32 = 0x800;
/// Frontal cliff face: skip procedural grass (keep land atlas). Hard CPU bit — no span/normal soft tests.
/// Bit 9 — land-only.
pub const FLAG_CLIFF: u32 = 0x200;
/// Rock land: soft Voronoi seams + lit seasonal grading (low-16).
/// Bit 14 — outside hue 0xFFF and clear of ROOF_LO / HOUSE_LO / PARTICLE_LO.
pub const FLAG_ROCK: u32 = 0x4000;
/// Water / wet land: procedural ripples + shore fade.
/// High bit — must stay outside hue 0xFFF (0x80 in low bits ate doors/statics with that hue bit).
pub const FLAG_WATER: u32 = 0x8000_0000;
/// Land-only copy of FLAG_WATER in bit 7. Land sprites carry hue 0, so this is safe there;
/// Metal/FS paths that drop the high bit otherwise fall through to atlas texmap tiles
/// (huge mismatched water squares). Never set on statics.
pub const FLAG_WATER_LO: u32 = 0x80;

/// Land names that use the procedural grass path (carpet, blades, sway, Voronoi seams).
/// Includes forest-floor land under tree canopies — not the foliage statics themselves.
pub fn is_grass_name(name: &str) -> bool {
    name_has(
        name,
        &[
            "grass", "grasses", "wheat", "reed", "weed", "fern", "bamboo", "hay", "moss", "clover",
            "sedge", "rush", "cattail", "corn", "pampas",
            // Forest-layer ground under yellow/deciduous trees (same treatment as grass).
            "forest", "woodland", "woods", "jungle",
        ],
    )
}

/// Land names treated as road / path for grass→road Voronoi crossfade.
pub fn is_road_name(name: &str) -> bool {
    name_has(
        name,
        &[
            "road", "street", "cobble", "cobblestone", "paving", "pavement", "paver", "flagstone",
            "path", "brick", "plank", "boardwalk", "gravel", "dirt road", "stone road",
        ],
    )
}

/// Rock / stone ground for grass→rock Voronoi crossfade (not cobblestone roads).
pub fn is_rock_name(name: &str) -> bool {
    if is_road_name(name) {
        return false;
    }
    name_has(
        name,
        &[
            "rock", "rocks", "stone", "stones", "boulder", "cliff", "crag", "slate",
            "granite", "marble", "bedrock", "ledge", "rubble",
        ],
    )
}

/// Water / shore surface names for grass→water Voronoi crossfade (also see WET flag).
pub fn is_water_name(name: &str) -> bool {
    name_has(
        name,
        &["water", "wave", "waves", "sea", "ocean", "lake", "river", "pond", "stream", "tide"],
    )
}

/// Faerham / many shards leave open water as nameless land with texmap 76 and no WET bit.
const WATER_TEX_ID: u16 = 76;

/// True water surface (name, WET, or the shared open-water texmap).
pub fn is_water_land(land: &uo_assets::tiledata::LandTile) -> bool {
    land.is(uo_assets::tiledata::flags::WET) || is_water_name(&land.name) || land.tex_id == WATER_TEX_ID
}

/// Wooden / dirt / sand floors that should stretch + soft-merge like roads (courtyard edges).
pub fn is_floor_name(name: &str) -> bool {
    if is_road_name(name) || is_rock_name(name) || is_grass_name(name) || is_water_name(name) {
        return false; // nameless tex-76 water is not a name match; Sector::Water handles it
    }
    name_has(
        name,
        &[
            "floor", "board", "boards", "wood", "wooden", "dirt", "sand", "mud", "soil",
            "earth", "clay", "dust", "hay",
        ],
    )
}

/// Foreign land types grass may soft-crossfade into (road, rock, water) — not dirt/sand squares.
pub fn is_grass_seam_name(name: &str) -> bool {
    is_road_name(name) || is_rock_name(name) || is_water_name(name)
    // Note: nameless tex-76 water is Sector::Water via is_water_land, not this name helper.
}

/// Second foreign zone of a land seam: where three zones meet (grass strip between dirt and
/// sand), one foreign slot forces a cell to paint the wrong texture toward its other neighbour.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct Blend2 {
    pub uv: [f32; 4],
    pub layer: u32,
    /// Same bit layout as `seam_mask`, including the zone draw bits (see `zone_draw_bits`).
    pub mask: u32,
    pub _pad: [u32; 2],
}

impl Blend2 {
    pub const NONE: Self = Self { uv: [0.0; 4], layer: 0, mask: 0, _pad: [0; 2] };
}

/// Mirrors `Sprite` in sprite.wgsl (std430, 144 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct GpuSprite {
    pub rect: [f32; 4],
    pub uv: [f32; 4],
    pub lift: [f32; 4],
    pub normals: [u32; 4],
    pub diag: i32,
    pub sub: f32,
    pub layer: u32,
    pub flags_hue: u32,
    /// Foreign neighbour texmap atlas rect for texture↔texture seam crossfade (zero = none).
    pub blend_uv: [f32; 4],
    pub blend_layer: u32,
    /// Bit i ⇒ neighbour i belongs to the blend target zone (see `Neighbors::mask_toward`).
    pub seam_mask: u32,
    pub tile_x: u32,
    pub tile_y: u32,
    pub blend2: Blend2,
}

const _: () = assert!(std::mem::size_of::<GpuSprite>() == 144);

/// Statics that cast a building or tree shadow.
pub fn is_caster(data: &StaticTile) -> bool {
    let flat = data.is(flags::SURFACE) || data.is(flags::BACKGROUND) || data.is(flags::ROOF);
    data.is(flags::WALL) || data.is(flags::FOLIAGE) || (data.height > 0 && !flat)
}

/// Flat statics lying on the ground (floors, roads): drawn with the ground, no relief.
pub fn is_flat(data: &StaticTile) -> bool {
    data.height == 0 && (data.is(flags::SURFACE) || data.is(flags::BACKGROUND)) && !is_caster(data)
}

/// Roof or stair: tiledata Roof/Stair flags, or a walkable sloped surface (Surface+Bridge).
/// Custom-house and multi pieces use the same flags, so player-built castles match automatically.
pub fn is_roof(data: &StaticTile) -> bool {
    if data.is(flags::FOLIAGE) || data.is(flags::WALL) {
        return false;
    }
    if data.is(flags::ROOF) || data.is(flags::STAIR_BACK) || data.is(flags::STAIR_RIGHT) {
        return true;
    }
    // Tiledata often omits the Roof bit on stone/slate pieces; the name is on ItemData, not a map list.
    if name_has(&data.name, &["roof", "shingle", "thatch", "eave", "slate", "gable"]) {
        return true;
    }
    data.height > 0 && data.is(flags::SURFACE) && data.is(flags::BRIDGE)
}

/// Building fabric from tiledata, not names: walls, windows, doors, roofs, stairs, sloped walks.
/// Map statics, house multis, and custom-house components all share this ItemData.
pub fn is_house(data: &StaticTile) -> bool {
    if data.is(flags::FOLIAGE) {
        return false;
    }
    is_roof(data) || data.is(flags::WALL) || data.is(flags::WINDOW) || data.is(flags::DOOR)
}

fn name_has(name: &str, words: &[&str]) -> bool {
    let n = name.to_ascii_lowercase();
    words.iter().any(|w| n.contains(w))
}

/// Pine / cedar / yew / cypress needles: evergreen, no autumn drop.
pub fn is_conifer(data: &StaticTile) -> bool {
    name_has(&data.name, &["pine", "cedar", "fir", "spruce", "cypress", "evergreen", "juniper", "yew", "needles"])
}

fn is_tree_canopy(data: &StaticTile) -> bool {
    if name_has(&data.name, &["sail", "mast", "ship", "cloud", "nodraw"]) {
        return false;
    }
    data.is(flags::FOLIAGE)
        || name_has(
            &data.name,
            &["leaf", "leaves", "needles", "tree", "blossom", "sapling", "oak", "willow", "maple", "bush", "hedge", "canopy"],
        )
}

/// Broadleaf crowns (oak, willow, maple, generic "leaves"/"tree"). Not conifers, not sails.
pub fn is_deciduous(data: &StaticTile) -> bool {
    is_tree_canopy(data) && !is_conifer(data)
}

/// Decoded art plus the relief map packed beside it in the relief atlas.
pub struct Art {
    pub image: Image,
    pub relief: Option<Vec<u8>>,
    /// True when `relief` came from an existing `derived/tiles/mask` PNG, not the silhouette fallback.
    pub from_mask: bool,
    /// Animation pivot (anim.mul center), when this art is a mobile frame.
    pub pivot: Option<(i16, i16)>,
}

#[derive(Clone, Copy)]
struct Packed {
    rect: AtlasRect,
    mask: bool,
    pivot: (i16, i16),
}

/// One paperdoll stack (body+equip+hair) baked to a single atlas sprite — avoids Metal
/// multi-layer UV/layer flicker that showed coloured tiles where heads should be.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct MobileStackKey {
    pub bodies: [u16; 5],
    pub hues: [u16; 5],
    pub n: u8,
    pub group: u8,
    pub dir: u8,
    pub frame: u8,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Key {
    Land(u16),
    Static(u16),
    Tex(u16),
    Mobile { body: u16, group: u8, dir: u8, frame: u8 },
    MobileStack(MobileStackKey),
}

fn compose_mobile_stack(install: &Install, key: MobileStackKey) -> Option<(Image, (i16, i16))> {
    let n = key.n as usize;
    if n == 0 || n > 5 {
        return None;
    }
    let mut layers = Vec::with_capacity(n);
    for i in 0..n {
        let body = key.bodies[i];
        let hue = key.hues[i];
        let af = install.anims.frame(body, key.group, key.dir, key.frame as usize)?;
        layers.push((af, hue, i == 0));
    }
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for (af, _, _) in &layers {
        let x0 = -(af.center_x as i32);
        let y0 = -(af.image.height as i32) - (af.center_y as i32);
        min_x = min_x.min(x0);
        min_y = min_y.min(y0);
        max_x = max_x.max(x0 + af.image.width as i32);
        max_y = max_y.max(y0 + af.image.height as i32);
    }
    let w = (max_x - min_x).max(1) as usize;
    let h = (max_y - min_y).max(1) as usize;
    let mut pixels = vec![0u8; w * h * 4];
    for (af, hue, is_body) in &layers {
        let x0 = -(af.center_x as i32) - min_x;
        let y0 = -(af.image.height as i32) - (af.center_y as i32) - min_y;
        let (lw, lh) = (af.image.width as usize, af.image.height as usize);
        let partial = *is_body;
        // Cloth/boot art often only uses the low end of the 5-bit gray ramp (long pants top out
        // around index 12). Feeding that raw gray into the hue table paints near-black legs.
        // Stretch this layer's used gray range to 0..31 so equipment hits the full hue ramp.
        let (g_lo, g_hi) = if *hue != 0 && !partial {
            let mut lo = 31u8;
            let mut hi = 0u8;
            for i in 0..lw * lh {
                let si = i * 4;
                if af.image.pixels[si + 3] < 128 {
                    continue;
                }
                let r = af.image.pixels[si];
                if r == af.image.pixels[si + 1] && r == af.image.pixels[si + 2] {
                    let g = ((r as u32 * 31) / 255) as u8;
                    lo = lo.min(g);
                    hi = hi.max(g);
                }
            }
            if hi > lo { (lo, hi) } else { (0, 31) }
        } else {
            (0, 31)
        };
        let g_span = (g_hi - g_lo).max(1) as u32;
        for ly in 0..lh {
            for lx in 0..lw {
                let si = (ly * lw + lx) * 4;
                if af.image.pixels[si + 3] < 128 {
                    continue;
                }
                let mut rgba = [
                    af.image.pixels[si],
                    af.image.pixels[si + 1],
                    af.image.pixels[si + 2],
                    af.image.pixels[si + 3],
                ];
                if *hue != 0 {
                    let gray = rgba[0] == rgba[1] && rgba[1] == rgba[2];
                    if !partial || gray {
                        let ramp_i = (*hue as usize).saturating_sub(1);
                        if let Some(ramp) = install.hues.ramps.get(ramp_i) {
                            let raw = ((rgba[0] as u32 * 31) / 255) as u8;
                            let idx = if partial {
                                raw as usize
                            } else {
                                ((((raw.saturating_sub(g_lo)) as u32) * 31) / g_span) as usize
                            };
                            let c = ramp[idx.min(31)];
                            let t = uo_assets::color::rgba(c);
                            rgba[0] = t[0];
                            rgba[1] = t[1];
                            rgba[2] = t[2];
                        }
                    }
                }
                let dx = x0 + lx as i32;
                let dy = y0 + ly as i32;
                if dx < 0 || dy < 0 || dx >= w as i32 || dy >= h as i32 {
                    continue;
                }
                let di = (dy as usize * w + dx as usize) * 4;
                pixels[di..di + 4].copy_from_slice(&rgba);
            }
        }
    }
    let cx = (-min_x) as i16;
    let cy = (-min_y - h as i32) as i16;
    Some((
        Image { width: w as u32, height: h as u32, pixels },
        (cx, cy),
    ))
}

impl Key {
    pub fn load(self, install: &Install) -> Option<Art> {
        let (image, pivot) = match self {
            Key::Land(g) => (install.art.land(g)?, None),
            Key::Static(g) => (install.art.statik(g)?, None),
            Key::Tex(t) => (install.texmaps.get(t)?, None),
            Key::Mobile { body, group, dir, frame } => {
                let af = install.anims.frame(body, group, dir, frame as usize)?;
                (af.image, Some((af.center_x, af.center_y)))
            }
            Key::MobileStack(k) => {
                let (image, pivot) = compose_mobile_stack(install, k)?;
                (image, Some(pivot))
            }
        };
        let (kind, id) = match self {
            Key::Land(g) => ("land", g),
            Key::Static(g) => ("static", g),
            Key::Tex(t) => ("tex", t),
            Key::Mobile { body, .. } => ("mobile", body),
            Key::MobileStack(k) => ("mobile", k.bodies[0]),
        };
        let mask = relief::load_mask(kind, id);
        let (relief, from_mask) = match mask {
            Some(m) if m.width == image.width && m.height == image.height => {
                let (data, caster) = match self {
                    Key::Static(g) => {
                        let d = &install.tiledata.statics[g as usize];
                        (Some(d), is_caster(d))
                    }
                    _ => (None, false),
                };
                (Some(relief::bake_from_mask(&image, &m, data, caster)), true)
            }
            _ => match self {
                Key::Static(g) => {
                    let data = &install.tiledata.statics[g as usize];
                    // House walls/roofs always get a relief map so orientation lighting applies.
                    let need = !is_flat(data) || is_house(data);
                    (need.then(|| relief::bake(&image, data, is_caster(data))), false)
                }
                _ => (None, false),
            },
        };
        Some(Art { image, relief, from_mask, pivot })
    }

    /// Art a draw samples (stretched land falls back to its flat art only if the texmap is missing).
    pub fn of(draw: &Draw) -> Key {
        match draw.kind {
            DrawKind::Land { graphic } => Key::Land(graphic),
            DrawKind::Stretched { tex_id, .. } => Key::Tex(tex_id),
            DrawKind::Static { graphic, .. } => Key::Static(graphic),
        }
    }
}

/// Depth-tested opaques: group by atlas layer so the GPU samples one array slice at a time.
/// Depth writes keep isometric order; this is only a texture-cache / batching key.
pub fn sort_by_atlas_layer(sprites: &mut [GpuSprite]) {
    // Stable: equal keys keep draw order (body→clothes→hair) so layers don't flicker.
    sprites.sort_by(|a, b| a.layer.cmp(&b.layer).then(a.diag.cmp(&b.diag)).then(a.sub.total_cmp(&b.sub)));
}

pub fn layer_run_count(sprites: &[GpuSprite]) -> u32 {
    if sprites.is_empty() {
        return 0;
    }
    1 + sprites.windows(2).filter(|w| w[0].layer != w[1].layer).count() as u32
}

fn pack_snorm(n: Vec3, w: f32) -> u32 {
    let b = |v: f32| ((v.clamp(-1.0, 1.0) * 127.0).round() as i8) as u8 as u32;
    b(n.x) | b(n.y) << 8 | b(n.z) << 16 | b(w) << 24
}

pub struct SpriteCache {
    pub atlas: Atlas,
    entries: HashMap<Key, Option<Packed>>,
}

impl SpriteCache {
    pub fn new(max_layers: u32) -> Self {
        Self { atlas: Atlas::new(max_layers), entries: HashMap::new() }
    }

    pub fn contains(&self, key: Key) -> bool {
        self.entries.contains_key(&key)
    }

    /// Adds art decoded elsewhere (e.g. on a worker thread).
    pub fn insert(&mut self, key: Key, art: Option<Art>) {
        if !self.entries.contains_key(&key) {
            self.entries.insert(key, pack(&mut self.atlas, art));
        }
    }

    pub fn preload_static(&mut self, install: &Install, graphic: u16) {
        let _ = self.packed(install, Key::Static(graphic));
    }

    fn packed(&mut self, install: &Install, key: Key) -> Option<Packed> {
        if let Some(r) = self.entries.get(&key) {
            return *r;
        }
        let r = pack(&mut self.atlas, key.load(install));
        self.entries.insert(key, r);
        r
    }

    /// Mobile frame from anim.mul at a world foot position (ClassicUO-style depth).
    pub fn mobile_world(
        &mut self,
        install: &Install,
        facet: &uo_assets::Facet,
        body: u16,
        hue: u16,
        group: u8,
        dir: u8,
        frame: u8,
        wx: f32,
        wy: f32,
        foot_z: f32,
        priority: i32,
        layer: u8,
    ) -> Option<GpuSprite> {
        let p = self.packed(install, Key::Mobile { body, group, dir, frame })?;
        let (ax, ay) = crate::scene::land_surface_anchor(install, facet, wx, wy, foot_z);
        let ix = wx.floor() as i32;
        let iy = wy.floor() as i32;
        let (w, h) = (p.rect.w as f32, p.rect.h as f32);
        let (cx, cy) = p.pivot;
        let mut f = hue as u32 & 0xFFF;
        if layer == 0 {
            f |= FLAG_PARTIAL_HUE;
        }
        f = with_mask(f, p.mask);
        let (sx, sy) = (ax - cx as f32, ay - h as f32 - cy as f32);
        Some(GpuSprite {
            rect: [sx, sy, w, h],
            uv: p.rect.uv(),
            lift: [0.0; 4],
            normals: [0; 4],
            diag: ix + iy,
            // PriorityZ like statics + within-tile fraction (smooth vs floor(diag) pops).
            // No +1.0 (+100 PZ) — that fought trees. Tiny layer delta for multi-part draws.
            sub: (127 + priority) as f32 * 0.01 + wx.fract() * 0.005 + wy.fract() * 0.005 + layer as f32 * 0.05,
            layer: p.rect.layer,
            flags_hue: f,
            blend_uv: [0.0; 4],
            blend_layer: 0,
            seam_mask: 0,
            tile_x: 0,
            tile_y: 0,
            blend2: Blend2::NONE,
        })
    }

    /// Body+clothes+hair baked to one sprite (stable heads — no per-layer atlas flicker).
    pub fn mobile_stack(
        &mut self,
        install: &Install,
        facet: &uo_assets::Facet,
        parts: &[(u16, u16)],
        group: u8,
        dir: u8,
        frame: u8,
        wx: f32,
        wy: f32,
        foot_z: f32,
        priority: i32,
    ) -> Option<GpuSprite> {
        let mut bodies = [0u16; 5];
        let mut hues = [0u16; 5];
        let n = parts.len().min(5) as u8;
        for (i, &(b, h)) in parts.iter().take(5).enumerate() {
            bodies[i] = b;
            hues[i] = h;
        }
        let key = Key::MobileStack(MobileStackKey { bodies, hues, n, group, dir, frame });
        let p = self.packed(install, key)?;
        let (ax, ay) = crate::scene::land_surface_anchor(install, facet, wx, wy, foot_z);
        let ix = wx.floor() as i32;
        let iy = wy.floor() as i32;
        let (w, h) = (p.rect.w as f32, p.rect.h as f32);
        let (cx, cy) = p.pivot;
        Some(GpuSprite {
            rect: [ax - cx as f32, ay - h - cy as f32, w, h],
            uv: p.rect.uv(),
            lift: [0.0; 4],
            normals: [0; 4],
            diag: ix + iy,
            // PriorityZ like statics + fract so depth doesn't jump at tile edges.
            sub: (127 + priority) as f32 * 0.01 + wx.fract() * 0.005 + wy.fract() * 0.005,
            layer: p.rect.layer,
            flags_hue: with_mask(0, p.mask),
            blend_uv: [0.0; 4],
            blend_layer: 0,
            seam_mask: 0,
            tile_x: 0,
            tile_y: 0,
            blend2: Blend2::NONE,
        })
    }

    /// Soft oval under a mobile's feet for the shadow pass.
    /// `lift.x = 1` is the blob sentinel for `vs_shadow` / `fs_shadow` (flat, no UV trick).
    pub fn mobile_foot_shadow(spr: &GpuSprite) -> GpuSprite {
        let mut sh = *spr;
        // Wider than the body so the rim stays visible beside ankles after the sprite is drawn.
        // (A body-narrow oval is fully covered by the mobile pass and looks like "no shadow".)
        let w = (spr.rect[2] * 1.45).max(52.0);
        let h = 26.0;
        let mid_x = spr.rect[0] + spr.rect[2] * 0.5;
        let foot = spr.rect[1] + spr.rect[3];
        sh.rect = [mid_x - w * 0.5, foot - h * 0.5, w, h];
        sh.uv = [0.0, 0.0, 1.0, 1.0];
        sh.lift = [1.0, 0.0, 0.0, 0.0];
        sh.sub = spr.sub;
        sh
    }

    /// World Z encoded in a static's screen Y (`rect.y = d.y - (h - 44)`).
    pub fn static_tile_z(spr: &GpuSprite) -> i8 {
        let tx = spr.tile_x as i32;
        let ty = spr.tile_y as i32;
        let d_y = spr.rect[1] + spr.rect[3] - 44.0;
        let z0_y = ((tx + ty) * 22 - 22) as f32;
        ((z0_y - d_y) / 4.0).round().clamp(i8::MIN as f32, i8::MAX as f32) as i8
    }

    /// ClassicUO-style silhouette caster. Optional `ground_z` re-anchors the art foot to standing
    /// ground. Always late (`lift.z=1`): drawn after opaque statics so the lean lands on walls
    /// and yard (early pass was painted over by wall art).
    /// `indoor`: `lift.w=1` → stencil-gated to interior floors only (no bleed onto the yard).
    pub fn projection_shadow(spr: &GpuSprite, ground_z: Option<i8>, indoor: bool) -> GpuSprite {
        let mut sh = *spr;
        // lift.x/y = 0 → silhouette; lift.z = 1 → after-statics pass; lift.w = indoor clip.
        sh.lift = [0.0, 0.0, 1.0, if indoor { 1.0 } else { 0.0 }];
        if let Some(gz) = ground_z {
            let tx = spr.tile_x as i32;
            let ty = spr.tile_y as i32;
            let (sx, sy) = crate::scene::screen_pos(tx, ty, gz as i32);
            let w = spr.rect[2];
            let h = spr.rect[3];
            // South tip of the ground diamond is sy+44; pools were seated one iso tile (+22) too high.
            let foot = sy as f32 + 44.0 + 22.0;
            sh.rect = [sx as f32 + 22.0 - w * 0.5, foot - h, w, h];
            sh.diag = tx + ty;
            sh.sub = (127 + gz as i32) as f32 * 0.01;
        }
        sh
    }

    pub fn preload_mobile(&mut self, install: &Install, body: u16, group: u8, dir: u8, frame: u8) {
        let _ = self.packed(install, Key::Mobile { body, group, dir, frame });
    }

    pub fn preload_mobile_stack(&mut self, install: &Install, parts: &[(u16, u16)], group: u8, dir: u8, frame: u8) {
        let mut bodies = [0u16; 5];
        let mut hues = [0u16; 5];
        let n = parts.len().min(5) as u8;
        for (i, &(b, h)) in parts.iter().take(5).enumerate() {
            bodies[i] = b;
            hues[i] = h;
        }
        let _ = self.packed(install, Key::MobileStack(MobileStackKey { bodies, hues, n, group, dir, frame }));
    }

    pub fn build(&mut self, install: &Install, draws: &[Draw]) -> Vec<GpuSprite> {
        let mut out = Vec::with_capacity(draws.len());
        for d in draws {
            let base = GpuSprite {
                rect: [0.0; 4],
                uv: [0.0; 4],
                lift: [0.0; 4],
                normals: [0; 4],
                diag: d.tile.0 + d.tile.1,
                sub: (127 + d.priority) as f32 * 0.01,
                layer: 0,
                flags_hue: 0,
                blend_uv: [0.0; 4],
                blend_layer: 0,
                seam_mask: 0,
                tile_x: d.tile.0.max(0) as u32,
                tile_y: d.tile.1.max(0) as u32,
                blend2: Blend2::NONE,
            };
            let sprite = match d.kind {
                DrawKind::Land { graphic } => self.packed(install, Key::Land(graphic)).map(|p| {
                    let mut f = FLAG_GROUND | FLAG_LAND;
                    if let Some(l) = install.tiledata.land.get(graphic as usize) {
                        if is_grass_name(&l.name) {
                            f |= FLAG_GRASS;
                        } else if is_rock_name(&l.name) {
                            f |= FLAG_ROCK;
                        } else if is_water_land(l) {
                            f |= FLAG_WATER | FLAG_WATER_LO;
                        }
                    }
                    GpuSprite {
                        rect: [d.x as f32, d.y as f32, 44.0, 44.0],
                        uv: p.rect.uv(),
                        layer: p.rect.layer,
                        flags_hue: with_mask(f, p.mask),
                        ..base
                    }
                }),
                DrawKind::Stretched {
                    graphic,
                    tex_id,
                    offsets,
                    normals,
                    smooth,
                    seam,
                    seam_mask,
                    seam2,
                    seam_mask2,
                    cliff_face,
                    sea,
                    shore,
                    sea_px,
                } => {
                    let land = install.tiledata.land.get(graphic as usize);
                    // Sea sheets are water whatever land lies under them (sand, grass, rock).
                    let grass = !sea && land.is_some_and(|l| is_grass_name(&l.name));
                    let rock = !sea && land.is_some_and(|l| is_rock_name(&l.name));
                    let water = sea || land.is_some_and(is_water_land);
                    // Shoreline field, 8 bits per corner; 0 = no cut (the default for other sprites).
                    // Cliff faces always pack it — FS reuses the dry contour for the crest grass lip.
                    let shore_pack = if sea {
                        0
                    } else if !cliff_face && shore.iter().all(|&d| d >= 0.999) {
                        0
                    } else {
                        u32::from_le_bytes(shore.map(|d| (d.clamp(0.0, 1.0) * 255.0).round() as u8)).max(1)
                    };
                    let mut cover_uv = |c: Option<Cover>| {
                        c.and_then(|c| {
                            if c.tex_id != 0 && install.texmaps.has(c.tex_id) {
                                self.packed(install, Key::Tex(c.tex_id))
                            } else {
                                self.packed(install, Key::Land(c.graphic))
                            }
                        })
                        .map(|p| (p.rect.uv(), p.rect.layer))
                        .unwrap_or(([0.0; 4], 0))
                    };
                    let (blend_uv, blend_layer) = cover_uv(seam);
                    let (uv2, layer2) = cover_uv(seam2);
                    let seam_mask = seam_mask | zone_draw_bits(seam);
                    let blend2 = Blend2 { uv: uv2, layer: layer2, mask: seam_mask2 | zone_draw_bits(seam2), _pad: [shore_pack, sea_px.to_bits()] };
                    match self
                        .packed(install, Key::Tex(tex_id))
                        .or_else(|| self.packed(install, Key::Land(graphic)))
                    {
                        Some(p) => {
                            let mut f = FLAG_STRETCHED | FLAG_GROUND | FLAG_LAND;
                            if grass {
                                f |= FLAG_GRASS;
                            } else if rock {
                                f |= FLAG_ROCK;
                            } else if water {
                                f |= FLAG_WATER | FLAG_WATER_LO;
                            }
                            // Hard cliff bit — FS skips procedural grass only (own atlas stays).
                            if cliff_face {
                                f |= FLAG_CLIFF;
                            }
                            if !sea && seam.is_some_and(|c| c.sector == Sector::Grass) {
                                f |= FLAG_FOREIGN_GRASS;
                            }
                            Some(GpuSprite {
                                rect: [d.x as f32, (d.y + d.tile.2 as i32 * 4) as f32, 44.0, 44.0],
                                uv: p.rect.uv(),
                                lift: offsets,
                                normals: [0, 1, 2, 3].map(|i| pack_snorm(normals[i], smooth[i])),
                                layer: p.rect.layer,
                                flags_hue: with_mask(f, p.mask),
                                blend_uv,
                                blend_layer,
                                seam_mask,
                                blend2,
                                ..base
                            })
                        }
                        None => None,
                    }
                }
                DrawKind::Static { graphic, hue } => self.packed(install, Key::Static(graphic)).map(|p| {
                    let data = &install.tiledata.statics[graphic as usize];
                    let mut f = hue as u32 & 0xFFF;
                    if data.is(flags::PARTIAL_HUE) {
                        f |= FLAG_PARTIAL_HUE;
                    }
                    if data.is(flags::TRANSLUCENT) {
                        f |= FLAG_TRANSLUCENT;
                    }
                    if is_caster(data) {
                        f |= FLAG_SHADOW_CASTER;
                    }
                    if is_tree_canopy(data) {
                        f |= FLAG_FOLIAGE;
                    }
                    if is_deciduous(data) {
                        f |= FLAG_DECIDUOUS;
                    }
                    if is_house(data) {
                        f |= FLAG_HOUSE | FLAG_HOUSE_LO;
                        // Walls/doors/windows cast a ground silhouette even when tiledata height is 0.
                        // Roofs are also is_house — they must not cast onto themselves.
                        if !is_roof(data) {
                            f |= FLAG_SHADOW_CASTER;
                        }
                    }
                    if is_roof(data) {
                        f |= FLAG_ROOF | FLAG_ROOF_LO;
                    }
                    // Floors stay ground-lit; house walls/roofs always take the relief normal path.
                    // Rugs/carpets are flat but must not peel into the roof/deck pass (stray art on tops).
                    f |= if is_flat(data)
                        && !is_house(data)
                        && !name_has(&data.name, &["rug", "carpet"])
                    {
                        FLAG_GROUND
                    } else {
                        FLAG_RELIEF
                    };
                    f = with_mask(f, p.mask);
                    let (w, h) = (p.rect.w as i32, p.rect.h as i32);
                    GpuSprite {
                        rect: [(d.x - (w / 2 - 22)) as f32, (d.y - (h - 44)) as f32, w as f32, h as f32],
                        uv: p.rect.uv(),
                        layer: p.rect.layer,
                        flags_hue: f,
                        ..base
                    }
                }),
            };
            out.extend(sprite);
        }
        out
    }
}

fn pack(atlas: &mut Atlas, art: Option<Art>) -> Option<Packed> {
    art.and_then(|a| {
        let mask = a.from_mask;
        let pivot = a.pivot.unwrap_or((0, 0));
        atlas.insert(a.image, a.relief).map(|rect| Packed { rect, mask, pivot })
    })
}

/// High seam-mask bits (above the 25 cell bits) telling the FS how a foreign zone is drawn, so a
/// cell paints its neighbour's zone exactly as that zone's own cells do (`ZONE_*` in sprite.wgsl).
fn zone_draw_bits(zone: Option<Cover>) -> u32 {
    match zone.map(|c| c.sector) {
        Some(Sector::Grass) => 1 << 31,
        Some(Sector::Rock | Sector::Cliff) => 1 << 30,
        Some(Sector::Water) => 1 << 29,
        _ => 0,
    }
}

fn with_mask(flags: u32, mask: bool) -> u32 {
    if mask { flags | FLAG_MASK } else { flags }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(layer: u32, diag: i32) -> GpuSprite {
        GpuSprite {
            rect: [0.0; 4],
            uv: [0.0; 4],
            lift: [0.0; 4],
            normals: [0; 4],
            diag,
            sub: 0.0,
            layer,
            flags_hue: 0,
            blend_uv: [0.0; 4],
            blend_layer: 0,
            seam_mask: 0,
            tile_x: 0,
            tile_y: 0,
            blend2: Blend2::NONE,
        }
    }

    #[test]
    fn sorts_by_layer_then_diag() {
        let mut v = vec![s(2, 1), s(0, 9), s(0, 3), s(1, 0)];
        sort_by_atlas_layer(&mut v);
        assert_eq!(v.iter().map(|g| (g.layer, g.diag)).collect::<Vec<_>>(), vec![(0, 3), (0, 9), (1, 0), (2, 1)]);
        assert_eq!(layer_run_count(&v), 3);
        assert_eq!(layer_run_count(&[]), 0);
    }
}
