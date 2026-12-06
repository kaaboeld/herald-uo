//! Turns map data into an ordered list of draws, following ClassicUO's placement and priority rules.

use std::cell::RefCell;
use std::collections::HashMap;

use glam::Vec3;
use uo_assets::tiledata::flags;
use uo_assets::{Facet, Install};

use crate::sprites::{
    is_floor_name, is_grass_name, is_road_name, is_rock_name, is_water_land, is_water_name,
};
use crate::tile_blend::{self, EdgeBlend, Neighbors, Sector};

#[derive(Clone, Copy, Debug)]
pub enum DrawKind {
    /// Flat 44x44 land art.
    Land {
        graphic: u16,
    },
    /// Texmap stretched over the four corner heights (top, right, left, bottom), in pixels.
    Stretched {
        graphic: u16,
        tex_id: u16,
        offsets: [f32; 4],
        normals: [Vec3; 4],
        /// Per corner 0..1: frontal-cliff blur and/or foreign-zone edge mix (see `tile_blend`).
        smooth: [f32; 4],
        /// First foreign zone to crossfade into (`None` = no tex blend).
        seam: Option<tile_blend::Cover>,
        /// Bit i of the 5×5 ⇒ neighbour i belongs to the `seam` zone.
        seam_mask: u32,
        /// Second foreign zone (three-zone junctions) and its 5×5 bits.
        seam2: Option<tile_blend::Cover>,
        seam_mask2: u32,
        /// Frontal cliff face — FS skips procedural grass (atlas only). Not a material override.
        cliff_face: bool,
        /// Flat sea surface (wet land, shallow cell under a water static, or the sheet laid
        /// under coastal land). Forces the water material whatever the land graphic is.
        sea: bool,
        /// Per corner (top, right, left, bottom) Gaussian-smoothed shoreline field: 1 inland,
        /// 0 at sea. The FS drops land fragments seaward of it. All 1 = no shoreline here.
        shore: [f32; 4],
        /// Local sea level in pixels of lift, for the shoreline cut.
        sea_px: f32,
    },
    Static {
        graphic: u16,
        hue: u16,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct Draw {
    pub kind: DrawKind,
    /// World tile.
    pub tile: (i32, i32, i8),
    /// Screen position of the tile's 44x44 cell (top-left), before per-sprite offsets.
    pub x: i32,
    pub y: i32,
    /// ClassicUO's PriorityZ; orders draws within a tile and feeds `depth`.
    pub priority: i32,
    /// Larger is drawn later (in front). GPU mobiles use the same diag+sub key; same-diag
    /// ties lose to map statics via draw order (mobiles pass, then statics).
    pub depth: f32,
}

pub fn screen_pos(x: i32, y: i32, z: i32) -> (i32, i32) {
    ((x - y) * 22 - 22, (x + y) * 22 - z * 4 - 22)
}

pub fn screen_pos_f(wx: f32, wy: f32, wz: f32) -> (f32, f32) {
    ((wx - wy) * 22.0 - 22.0, (wx + wy) * 22.0 - wz * 4.0 - 22.0)
}

/// Land height at fractional coords: bilinear on the four tile corners (same mesh as stretched land).
pub fn land_z_bilinear(facet: &Facet, wx: f32, wy: f32) -> f32 {
    let ix = wx.floor() as i32;
    let iy = wy.floor() as i32;
    let u = wx - ix as f32;
    let v = wy - iy as f32;
    let z = |dx: i32, dy: i32| facet.z(ix + dx, iy + dy) as f32;
    (1.0 - u) * (1.0 - v) * z(0, 0)
        + u * (1.0 - v) * z(1, 0)
        + (1.0 - u) * v * z(0, 1)
        + u * v * z(1, 1)
}

/// ClassicUO draw anchor on the **rendered** land diamond (bilinear on four corner lifts).
pub fn land_surface_anchor(install: &Install, facet: &Facet, wx: f32, wy: f32, foot_z: f32) -> (f32, f32) {
    let ix = wx.floor() as i32;
    let iy = wy.floor() as i32;
    let (dx, dy) = (wx - ix as f32, wy - iy as f32);
    let z = facet.z(ix, iy);
    let (bx, by) = {
        let (sx, sy) = screen_pos(ix, iy, z as i32);
        (sx as f32, (sy + z as i32 * 4) as f32)
    };
    let lift = |ux: i32, uy: i32| corner_lift(install, facet, ix + ux, iy + uy, 0.0);
    let (t, r, l, b) = (lift(0, 0), lift(1, 0), lift(0, 1), lift(1, 1));
    let corners = [
        (bx + 22.0, by - t),
        (bx + 44.0, by + 22.0 - r),
        (bx, by + 22.0 - l),
        (bx + 22.0, by + 44.0 - b),
    ];
    let blend = |i: usize| {
        let w = match i {
            0 => (1.0 - dx) * (1.0 - dy),
            1 => dx * (1.0 - dy),
            2 => (1.0 - dx) * dy,
            _ => dx * dy,
        };
        (corners[i].0 * w, corners[i].1 * w)
    };
    let (sx, sy) = (0..4).fold((0.0f32, 0.0f32), |a, i| {
        let w = blend(i);
        (a.0 + w.0, a.1 + w.1)
    });
    let land = land_z_bilinear(facet, wx, wy);
  // ClassicUO Mobile.Draw: posY -= 3; anchor before `y -= height + Center.Y`.
    let ay = sy - 3.0 - (foot_z - land) * 4.0;
    (sx, ay)
}

pub fn depth(x: i32, y: i32, priority_z: i32) -> f32 {
    (x + y) as f32 + (127 + priority_z) as f32 * 0.01
}

pub fn static_visible(install: &Install, g: u16) -> bool {
    match g {
        1 | 0x21BC | 0xA1FE..=0xA201 | 0x2198..=0x21A4 | 0x63D3 => false,
        0x9E4C | 0x9E64 | 0x9E65 | 0x9E7D => {
            install.tiledata.statics.get(g as usize).is_some_and(|t| !t.is(flags::BACKGROUND) && !t.is(flags::SURFACE))
        }
        _ => install.tiledata.statics.get(g as usize).is_some_and(|t| !t.is(flags::NO_DIAGONAL)),
    }
}

struct Stretch {
    offsets: [f32; 4],
    normals: [Vec3; 4],
    smooth: [f32; 4],
    average_z: i8,
}

fn normal(tile: i8, top: i8, right: i8, bottom: i8, left: i8) -> Option<Vec3> {
    if tile == top && tile == right && tile == bottom && tile == left {
        return None;
    }
    let d = |v: i8| ((v as i32 - tile as i32) * 4) as f32;
    let (t, r, b, l) = (d(top), d(right), d(bottom), d(left));
    let mut n = Vec3::new(-22.0, 22.0, b).cross(Vec3::new(-22.0, -22.0, l));
    n += Vec3::new(22.0, 22.0, r).cross(Vec3::new(-22.0, 22.0, b));
    n += Vec3::new(22.0, -22.0, t).cross(Vec3::new(22.0, 22.0, r));
    n += Vec3::new(-22.0, -22.0, l).cross(Vec3::new(22.0, -22.0, t));
    Some(n.normalize())
}

/// How far the normal at the top edge of a frontal cliff is turned back towards straight up, so the
/// light changes gradually from the ground above down the face instead of at the edge.
const FRONTAL_TOP_SOFTEN: f32 = 0.5;

/// Whether the cell whose top corner is (x, y) is a frontal cliff: the top corner on screen is at
/// least 4 z units (16 px) above the bottom one, and left and right are level within half that drop,
/// so the face looks straight at the camera instead of 45 degrees.
pub(crate) fn frontal_top(facet: &Facet, x: i32, y: i32) -> bool {
    let z = |dx: i32, dy: i32| facet.z(x + dx, y + dy) as i32;
    let drop = z(0, 0) - z(1, 1);
    drop >= 4 && 2 * (z(0, 1) - z(1, 0)).abs() <= drop
}

/// Hard cliff / steep face in any orientation (45°, 90°, diagonals). Same z-bar as `frontal_top`
/// (≥4 z across the cell). Map Z only — no shader span/normal soft tests.
fn steep_cliff_cell(facet: &Facet, x: i32, y: i32) -> bool {
    let z = |dx: i32, dy: i32| facet.z(x + dx, y + dy) as i32;
    let (t, r, l, b) = (z(0, 0), z(1, 0), z(0, 1), z(1, 1));
    let span = t.max(r).max(l).max(b) - t.min(r).min(l).min(b);
    if span < 4 {
        return false;
    }
    // Oriented faces: large drop along one axis/diagonal, sides not steeper than that drop.
    let faces = [
        (t - b, l - r), // frontal NW→SE
        (b - t, l - r), // back SE→NW
        (r - l, t - b), // NE↔SW-ish
        (l - r, t - b),
        (t - r, l - b),
        (r - t, l - b),
        (t - l, r - b),
        (l - t, r - b),
    ];
    faces.iter().any(|&(drop, cross)| drop >= 4 && 2 * cross.abs() <= drop) || span >= 6
}

/// Whether world corner (x, y) is a corner of any frontal cliff cell.
fn touches_frontal(facet: &Facet, x: i32, y: i32) -> bool {
    [(-1, -1), (0, -1), (-1, 0), (0, 0)]
        .iter()
        .any(|&(dx, dy)| frontal_top(facet, x + dx, y + dy))
}

/// How far below the adjacent flat shore a frontal-rock top sits, in screen pixels.
const SHORE_ABOVE_PX: f32 = 13.2;
/// Small downward ease on inland corners of frontal faces.
const FRONTAL_HANG_PX: f32 = 5.0;

/// Whether cell (x, y) is ordinary flat shore: not a frontal rock, and its four corners span at
/// most 2 z (8 px), so it is the shore surface rather than a cliff or a slope.
fn flat_shore(facet: &Facet, x: i32, y: i32) -> bool {
    if frontal_top(facet, x, y) {
        return false;
    }
    let z = |dx: i32, dy: i32| facet.z(x + dx, y + dy) as i32;
    let (a, b, c, d) = (z(0, 0), z(1, 0), z(0, 1), z(1, 1));
    a.max(b).max(c).max(d) - a.min(b).min(c).min(d) <= 2
}

/// Lowest top of the ordinary shore tiles sharing an edge or corner with (x, y). Prefers flat
/// shore; if none, the lowest non-frontal neighbour, so every rock still has a target.
fn adjacent_shore_z(facet: &Facet, x: i32, y: i32) -> i32 {
    let mut flat: Option<i32> = None;
    let mut any: Option<i32> = None;
    for dy in -1..=1 {
        for dx in -1..=1 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let (cx, cy) = (x + dx, y + dy);
            if frontal_top(facet, cx, cy) {
                continue;
            }
            let z = facet.z(cx, cy) as i32;
            any = Some(any.map_or(z, |m| m.min(z)));
            if flat_shore(facet, cx, cy) {
                flat = Some(flat.map_or(z, |m| m.min(z)));
            }
        }
    }
    flat.or(any).unwrap_or(facet.z(x, y) as i32)
}

/// How far a frontal cell is moved, in pixels: its top sits SHORE_ABOVE_PX above the adjacent
/// shore, and every other corner of that cell moves by the same amount so the whole face translates.
fn frontal_extra(facet: &Facet, cx: i32, cy: i32) -> f32 {
    if !frontal_top(facet, cx, cy) {
        return 0.0;
    }
    adjacent_shore_z(facet, cx, cy) as f32 * 4.0 + SHORE_ABOVE_PX - facet.z(cx, cy) as f32 * 4.0
}

/// Pier / bridge / dock deck — must not become a stretched bare cliff face.
fn cell_has_deck(install: &Install, facet: &Facet, x: i32, y: i32) -> bool {
    facet.statics_on(x, y).iter().any(|s| {
        let Some(data) = install.tiledata.statics.get(s.graphic as usize) else {
            return false;
        };
        if data.is(flags::BRIDGE) {
            return true;
        }
        let n = data.name.to_ascii_lowercase();
        n.contains("plank")
            || n.contains("dock")
            || n.contains("pier")
            || n.contains("boardwalk")
            || n.contains("bridge")
            || n.contains("gangplank")
    })
}

// ── Sea model ───────────────────────────────────────────────────────────────────────────
// The visible sea is the flat layer of water *statics* (z -5 on Faerham), not the land tile
// under it: wet land often sits at z -15 (the sea floor) and shallow shore cells are plain
// sand with a water static on top. Drawing water at the land height sank the sea 40 px,
// left the sand under it as stretched "lifts", let the statics show as teal diamonds and
// opened black wedges between the two. A cell is sea when it is wet land or carries a
// water static at or above its land; its level is that static's z.

const NO_SEA: i8 = i8::MIN;
/// A static is buried junk when its top is below this z (under the sea floor, -15) and also
/// this far under the land of its own cell. Dungeon floors keep their statics: their land is low.
const BURIED_BELOW_Z: i32 = -16;
const BURIED_UNDER_LAND_Z: i32 = 8;
/// Deepest land under a water static that still counts as covered by it, in z.
const SEA_STATIC_MAX_DEPTH: i32 = 12;
/// Cells whose smoothed shore field never rises above this are spits / islets: keep them whole.
const SHORE_ISLET_MAX: f32 = 0.36;

#[derive(Clone, Copy)]
struct SeaBlock {
    lv: [i8; 64],
    any: bool,
}

#[derive(Default)]
struct SeaCache {
    last: Option<((usize, i32, i32), SeaBlock)>,
    map: HashMap<(usize, i32, i32), SeaBlock>,
}

thread_local! {
    static SEA_CACHE: RefCell<SeaCache> = RefCell::new(SeaCache::default());
}

fn is_sea_static(data: &uo_assets::tiledata::StaticTile) -> bool {
    data.height == 0 && is_water_name(&data.name)
}

fn build_sea_block(install: &Install, facet: &Facet, bx: i32, by: i32) -> SeaBlock {
    let mut blk = SeaBlock { lv: [NO_SEA; 64], any: false };
    if bx < 0 || by < 0 {
        return blk;
    }
    let Some(cells) = facet.cells(bx as u32, by as u32) else { return blk };
    let mut top = [NO_SEA; 64];
    for s in facet.statics(bx as u32, by as u32) {
        if install.tiledata.statics.get(s.graphic as usize).is_some_and(is_sea_static) {
            let i = s.y as usize * 8 + s.x as usize;
            top[i] = top[i].max(s.z);
        }
    }
    for (i, c) in cells.iter().enumerate() {
        if c.graphic <= 2 {
            continue;
        }
        let wet = install.tiledata.land.get(c.graphic as usize).is_some_and(is_water_land);
        let st = top[i];
        let covered = st != NO_SEA && st >= c.z && st as i32 - c.z as i32 <= SEA_STATIC_MAX_DEPTH;
        let lv = if wet {
            if st != NO_SEA && st >= c.z { st } else { c.z }
        } else if covered && st <= 0 {
            st
        } else {
            NO_SEA
        };
        blk.lv[i] = lv;
        blk.any |= lv != NO_SEA;
    }
    blk
}

fn with_sea_block<R>(install: &Install, facet: &Facet, bx: i32, by: i32, f: impl FnOnce(&SeaBlock) -> R) -> R {
    let key = (facet as *const Facet as usize, bx, by);
    SEA_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if !matches!(c.last, Some((k, _)) if k == key) {
            let blk = match c.map.get(&key) {
                Some(b) => *b,
                None => {
                    if c.map.len() > 4096 {
                        c.map.clear();
                    }
                    let b = build_sea_block(install, facet, bx, by);
                    c.map.insert(key, b);
                    b
                }
            };
            c.last = Some((key, blk));
        }
        f(&c.last.as_ref().unwrap().1)
    })
}

/// Sea level (z) of cell (x, y), `None` for land.
fn sea_level(install: &Install, facet: &Facet, x: i32, y: i32) -> Option<i32> {
    if x < 0 || y < 0 {
        return None;
    }
    let i = ((y & 7) * 8 + (x & 7)) as usize;
    let lv = with_sea_block(install, facet, x >> 3, y >> 3, |b| b.lv[i]);
    (lv != NO_SEA).then_some(lv as i32)
}

/// Sea level (z) of cell (x, y) for callers outside the scene builder, `None` on land.
pub fn sea_level_at(install: &Install, facet: &Facet, x: i32, y: i32) -> Option<i32> {
    sea_level(install, facet, x, y)
}

fn is_sea(install: &Install, facet: &Facet, x: i32, y: i32) -> bool {
    sea_level(install, facet, x, y).is_some()
}

/// Whether any sea lies in the 3x3 blocks around block (bx, by).
fn sea_near_block(install: &Install, facet: &Facet, bx: i32, by: i32) -> bool {
    (-1..=1).any(|dy| (-1..=1).any(|dx| with_sea_block(install, facet, bx + dx, by + dy, |b| b.any)))
}

fn max_level(a: Option<i32>, b: Option<i32>) -> Option<i32> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// Sea level (z) at world corner (cx, cy): the highest among the sea cells touching it.
/// `Some` exactly for shoreline and open-sea corners.
fn corner_sea(install: &Install, facet: &Facet, cx: i32, cy: i32) -> Option<i32> {
    [(-1, -1), (0, -1), (-1, 0), (0, 0)]
        .iter()
        .fold(None, |m, &(dx, dy)| max_level(m, sea_level(install, facet, cx + dx, cy + dy)))
}

/// As `corner_sea`, widened to the nearest sea within 3 cells. A function of the corner alone,
/// so the flat sea laid under coastal land welds to itself and to the open sea.
fn corner_sea_near(install: &Install, facet: &Facet, cx: i32, cy: i32) -> Option<i32> {
    for r in 0..3 {
        let mut best = None;
        for dy in -1 - r..=r {
            for dx in -1 - r..=r {
                best = max_level(best, sea_level(install, facet, cx + dx, cy + dy));
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

/// Gaussian-smoothed shoreline field: 1 inland, 0 out at sea. Input is 1 for corners with land
/// all round and 0 for corners touching the sea; the kernel is the 5x5 binomial (sigma ~ 1
/// tile). Its 0.35 contour runs along straight coasts and across the roots of the diamond
/// teeth of diagonal ones, so the waterline has no sawtooth. The FS cuts land along it.
///
/// `shore_dryness` for the 9x9 corners of block (bx, by), with corners that have land all
/// round held at 0.5 or more so narrow capes keep a spine instead of dissolving.
fn shore_field(install: &Install, facet: &Facet, bx: i32, by: i32) -> [f32; 81] {
    const W: [f32; 5] = [1.0, 4.0, 6.0, 4.0, 1.0];
    let (ox, oy) = (bx * 8 - 2, by * 8 - 2);
    let mut dry = [false; 169];
    for j in 0..13 {
        for i in 0..13 {
            dry[j * 13 + i] = corner_sea(install, facet, ox + i as i32, oy + j as i32).is_none();
        }
    }
    let mut out = [1.0; 81];
    for j in 0..9 {
        for i in 0..9 {
            let mut acc = 0.0;
            for (b, wy) in W.iter().enumerate() {
                for (a, wx) in W.iter().enumerate() {
                    if dry[(j + b) * 13 + i + a] {
                        acc += wx * wy;
                    }
                }
            }
            let d = acc / 256.0;
            out[j * 9 + i] = if dry[(j + 2) * 13 + i + 2] { d.max(0.5) } else { d };
        }
    }
    out
}

fn corner_near_water(install: &Install, facet: &Facet, cx: i32, cy: i32) -> bool {
    (-1..=1).any(|dy| (-1..=1).any(|dx| is_sea(install, facet, cx + dx, cy + dy)))
}

/// Lift in pixels of world corner (x, y), shared by every cell that owns the corner.
/// Shoreline corners sit exactly on the sea surface, for land and sea quads alike, so the two
/// meshes are welded along the whole coast: no gaps, and no land hanging below the water.
fn corner_lift(install: &Install, facet: &Facet, x: i32, y: i32, _sea_lift: f32) -> f32 {
    // Skip frontal lift when a deck owns this corner — that painted bare rock through piers.
    let deck_corner = cell_has_deck(install, facet, x, y)
        || cell_has_deck(install, facet, x - 1, y)
        || cell_has_deck(install, facet, x, y - 1)
        || cell_has_deck(install, facet, x - 1, y - 1);
    if let Some(level) = corner_sea(install, facet, x, y) {
        if !deck_corner || is_sea(install, facet, x, y) {
            return level as f32 * 4.0;
        }
    }
    let extra = if deck_corner {
        0.0
    } else {
        frontal_extra(facet, x, y)
            .max(frontal_extra(facet, x - 1, y))
            .max(frontal_extra(facet, x, y - 1))
            .max(frontal_extra(facet, x - 1, y - 1))
    };
    let natural = facet.z(x, y) as f32 * 4.0 + extra;
    let hang = if !deck_corner && touches_frontal(facet, x, y) && !corner_near_water(install, facet, x, y) {
        -FRONTAL_HANG_PX
    } else {
        0.0
    };
    natural + hang
}

/// Soft shore weight at world corner (cx, cy), shared by every sea cell that owns it.
/// 1 ≈ dry land at the corner, 0 = open water a few tiles out — soft falloff for foam.
fn shore_proximity(install: &Install, facet: &Facet, cx: i32, cy: i32) -> f32 {
    // ~2 tile reach; FS applies Bezier — keep the field continuous at shared corners.
    let mut best = 3.5f32;
    for dy in -3..=3 {
        for dx in -3..=3 {
            let (x, y) = (cx + dx, cy + dy);
            if facet.cell(x, y).is_some() && !is_sea(install, facet, x, y) {
                best = best.min((dx as f32 + 0.5).hypot(dy as f32 + 0.5));
            }
        }
    }
    (1.0 - best / 2.75).clamp(0.0, 1.0)
}

/// Lowest sea level in the view, in pixels. Camera uniform only.
pub fn view_sea_lift(install: &Install, facet: &Facet, x0: i32, y0: i32, x1: i32, y1: i32) -> f32 {
    let mut m = i32::MAX;
    for y in (y0 - 2..y1 + 2).step_by(2) {
        for x in (x0 - 2..x1 + 2).step_by(2) {
            if let Some(lv) = sea_level(install, facet, x, y) {
                m = m.min(lv);
            }
        }
    }
    if m == i32::MAX { 0.0 } else { m as f32 * 4.0 }
}

/// Unused by the shader now (the shoreline is cut per fragment from `shore_dryness`).
pub fn view_shore_waist(_: &Install, _: &Facet, _: i32, _: i32, _: i32, _: i32, _: f32) -> f32 {
    0.0
}

fn stretch(install: &Install, facet: &Facet, x: i32, y: i32, z: i8, sea: Option<i32>, sea_lift: f32) -> Stretch {
    let zt = |dx: i32, dy: i32| facet.z(x + dx, y + dy);
    let (r, l, b) = (zt(1, 0), zt(0, 1), zt(1, 1));
    const CORNERS: [(i32, i32); 4] = [(0, 0), (1, 0), (0, 1), (1, 1)];
    // Sea: flat on the sea level of each corner. Every corner of a sea cell touches that cell,
    // so the value is shared with the neighbouring sea and with the snapped shoreline corners.
    let (offsets, sea_z) = if let Some(level) = sea {
        let offs = CORNERS.map(|(dx, dy)| corner_sea_near(install, facet, x + dx, y + dy).unwrap_or(level) as f32 * 4.0);
        let avg = ((offs[0] + offs[1] + offs[2] + offs[3]) * 0.25 / 4.0).round() as i8;
        (offs, avg)
    } else {
        (CORNERS.map(|(dx, dy)| corner_lift(install, facet, x + dx, y + dy, sea_lift)), z)
    };
    let sea = sea.is_some();
    let average_z = if sea {
        sea_z
    } else if (z as i32 - b as i32).abs() <= (l as i32 - r as i32).abs() {
        ((z as i32 + b as i32) >> 1) as i8
    } else {
        ((l as i32 + r as i32) >> 1) as i8
    };
    let up = Vec3::Z;
    // Sea: flat normals — facet lighting on underwater ledges re-drew the diamond grid.
    let mut normals = if sea {
        [up; 4]
    } else {
        [
            normal(z, zt(0, -1), r, l, zt(-1, 0)).unwrap_or(up),
            normal(r, zt(1, -1), zt(2, 0), b, z).unwrap_or(up),
            normal(l, z, b, zt(0, 2), zt(-1, 1)).unwrap_or(up),
            normal(b, r, zt(2, 1), zt(1, 2), l).unwrap_or(up),
        ]
    };
    // Per world corner, so every cell sharing the corner gets the same normal and no seam appears.
    if !sea {
        for (n, (dx, dy)) in normals.iter_mut().zip([(0, 0), (1, 0), (0, 1), (1, 1)]) {
            if frontal_top(facet, x + dx, y + dy) {
                *n = n.lerp(up, FRONTAL_TOP_SOFTEN).normalize();
            }
        }
    }
    let smooth = if sea {
        // Shared corner field only — per-tile max/flatten painted solid foam diamonds.
        [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| shore_proximity(install, facet, x + dx, y + dy))
    } else {
        [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| if touches_frontal(facet, x + dx, y + dy) { 1.0 } else { 0.0 })
    };
    Stretch { offsets, normals, smooth, average_z }
}

fn is_uneven(facet: &Facet, x: i32, y: i32, z: i8) -> bool {
    let zt = |dx: i32, dy: i32| facet.z(x + dx, y + dy);
    let (r, l, b) = (zt(1, 0), zt(0, 1), zt(1, 1));
    normal(z, zt(0, -1), r, l, zt(-1, 0)).is_some()
        || normal(r, zt(1, -1), zt(2, 0), b, z).is_some()
        || normal(b, r, zt(2, 1), zt(1, 2), l).is_some()
        || normal(l, z, b, zt(0, 2), zt(-1, 1)).is_some()
}

/// Draws for every tile in `[x0, x1) x [y0, y1)`, sorted back to front.
pub fn build(install: &Install, facet: &Facet, x0: i32, y0: i32, x1: i32, y1: i32) -> Vec<Draw> {
    let mut draws: Vec<Draw> = Vec::new();
    let sea_lift = view_sea_lift(install, facet, x0, y0, x1, y1);
    let (bx0, by0) = (x0.max(0) / 8, y0.max(0) / 8);
    let (bx1, by1) = ((x1 + 7) / 8, (y1 + 7) / 8);
    for bx in bx0..bx1 {
        for by in by0..by1 {
            push_block(install, facet, bx, by, (x0, y0, x1, y1), sea_lift, &mut draws);
        }
    }
    sort(&mut draws);
    draws
}

/// Draws of one 8x8 map block, sorted back to front.
pub fn build_block(install: &Install, facet: &Facet, bx: i32, by: i32) -> Vec<Draw> {
    let mut draws = Vec::with_capacity(96);
    // Every height is a function of the world corner alone (never of the block or the view),
    // so adjacent blocks agree on shared corners and no cracks open between them.
    push_block(install, facet, bx, by, (i32::MIN, i32::MIN, i32::MAX, i32::MAX), 0.0, &mut draws);
    sort(&mut draws);
    draws
}

/// Stable, so land stays ahead of statics with equal priority, as in Chunk.AddGameObject.
pub fn sort(draws: &mut [Draw]) {
    draws.sort_by(|a, b| a.depth.total_cmp(&b.depth));
}

fn push_block(
    install: &Install,
    facet: &Facet,
    bx: i32,
    by: i32,
    bounds: (i32, i32, i32, i32),
    sea_lift: f32,
    draws: &mut Vec<Draw>,
) {
    let (x0, y0, x1, y1) = bounds;
    let Some(cells) = facet.cells(bx as u32, by as u32) else { return };
    let shore_grid = sea_near_block(install, facet, bx, by).then(|| shore_field(install, facet, bx, by));
    for (i, cell) in cells.iter().enumerate() {
        let (x, y) = (bx * 8 + (i % 8) as i32, by * 8 + (i / 8) as i32);
        if x < x0 || y < y0 || x >= x1 || y >= y1 || cell.graphic <= 2 {
            continue;
        }
        let land = install.tiledata.land.get(cell.graphic as usize).cloned().unwrap_or_default();
        let has_tex = !(land.tex_id == 0 && land.is(flags::WET)) && install.texmaps.has(land.tex_id);
        let (sx, sy) = screen_pos(x, y, cell.z as i32);
        // Any texmap cell that shares a corner with a frontal cliff must stretch, so those corners
        // move with the cliff and neighbouring shores do not leave a hole.
        let shares_cliff = has_tex
            && [(0, 0), (1, 0), (0, 1), (1, 1)].iter().any(|&(dx, dy)| touches_frontal(facet, x + dx, y + dy));
        // Grass always uses the stretched path so every cell shares continuous world-space UVs
        // for the procedural grass shader (no 44×44 land-art squares). Rock/cliff does the same
        // for continuous UVs + Voronoi rock↔grass / rock↔rock crossfade.
        let grass = is_grass_name(&land.name);
        let rock = is_rock_name(&land.name);
        // Sea: wet land, or shallow shore land lying under the water statics.
        let sea = sea_level(install, facet, x, y);
        let water = sea.is_some();
        let paved = is_road_name(&land.name) || is_floor_name(&land.name);
        // One Voronoi path for every land sector: 5×5 seeds, foreign = !same_zone (by Sector).
        let neighbors = Neighbors::lookup(install, facet, x, y);
        let zone_edge = neighbors.as_ref().map(EdgeBlend::from_neighbors).unwrap_or_default();
        // Frontal faces are always cliffs: shore cliffs are mostly grass-named land stretched by
        // `frontal_stretch_at`, with no rock tile nearby. Merely steep cells count only next to rock,
        // otherwise meadow slopes lose procedural grass and turn into hard diamonds.
        let rock_near = rock
            || neighbors.as_ref().is_some_and(|n| {
                (-1..=1).any(|dy| (-1..=1).any(|dx| n.cells[((dy + 2) * 5 + dx + 2) as usize].sector == Sector::Rock))
            });
        // Frontal / steep banks. Deck cells never become bare cliff (pier stay on top).
        let deck = cell_has_deck(install, facet, x, y);
        let near_water = (-1..=1).any(|dy| (-1..=1).any(|dx| is_sea(install, facet, x + dx, y + dy)));
        // Smoothed shoreline at the four corners. Land the field reaches is "coastal": it is cut
        // along the field's contour and gets a flat sheet of sea underneath to show there.
        let mut shore = [1.0f32; 4];
        if let (Some(g), false) = (shore_grid.as_ref(), water) {
            let (i, j) = (i % 8, i / 8);
            shore = [g[j * 9 + i], g[j * 9 + i + 1], g[(j + 1) * 9 + i], g[(j + 1) * 9 + i + 1]];
        }
        let coastal = has_tex && shore.iter().any(|&d| d < 0.999);
        if shore.iter().all(|&d| d <= SHORE_ISLET_MAX) {
            shore = [1.0; 4];
        }
        let mut sea_px = 0.0;
        let sea_ref = {
            const CORNERS: [(i32, i32); 4] = [(0, 0), (1, 0), (0, 1), (1, 1)];
            let level = corner_sea_near(install, facet, x, y).unwrap_or(cell.z as i32);
            let offsets =
                CORNERS.map(|(dx, dy)| corner_sea_near(install, facet, x + dx, y + dy).unwrap_or(level) as f32 * 4.0);
            offsets.iter().sum::<f32>() * 0.25
        };
        if coastal {
            const CORNERS: [(i32, i32); 4] = [(0, 0), (1, 0), (0, 1), (1, 1)];
            let level = corner_sea_near(install, facet, x, y).unwrap_or(cell.z as i32);
            let offsets =
                CORNERS.map(|(dx, dy)| corner_sea_near(install, facet, x + dx, y + dy).unwrap_or(level) as f32 * 4.0);
            let kind = DrawKind::Stretched {
                graphic: cell.graphic,
                tex_id: land.tex_id,
                offsets,
                normals: [Vec3::Z; 4],
                smooth: CORNERS.map(|(dx, dy)| shore_proximity(install, facet, x + dx, y + dy)),
                seam: None,
                seam_mask: 0,
                seam2: None,
                seam_mask2: 0,
                cliff_face: false,
                sea: true,
                shore: [1.0; 4],
                sea_px: sea_ref,
            };
            draws.push(Draw { kind, tile: (x, y, cell.z), x: sx, y: sy, priority: -48, depth: depth(x, y, -48) });
        }
        let cliff_face = !water
            && !deck
            && (frontal_top(facet, x, y)
                || (steep_cliff_cell(facet, x, y) && (rock_near || near_water))
                || (shares_cliff && (rock || rock_near)));
        // Crest lip FS needs sea level on cliff faces (shore_pack is flat up there).
        if coastal || near_water || cliff_face {
            sea_px = sea_ref;
        }
        // Up to two foreign zones; the GPU blends own/first/second by their kernel fractions.
        // Never hand land a water foreign zone — Voronoi water on land diamonds segmented the sea.
        let seam = neighbors.as_ref().and_then(|n| {
            let t = n.preferred_foreign()?;
            if t.sector == Sector::Water {
                n.second_foreign(t).filter(|s| s.sector != Sector::Water)
            } else {
                Some(t)
            }
        });
        let seam2 = match (neighbors.as_ref(), seam) {
            (Some(n), Some(t)) => n.second_foreign(t).filter(|s| s.sector != Sector::Water),
            _ => None,
        };
        let mask_of = |t: Option<tile_blend::Cover>| match (neighbors.as_ref(), t) {
            (Some(n), Some(t)) => n.mask_toward(t),
            _ => 0,
        };
        let (seam_mask, seam_mask2) = (mask_of(seam), mask_of(seam2));
        // Water always stretches (even tex_id=0 wet) so procedural ripples share continuous UVs
        // and never fall through the dirt ground-carpet path that painted brown spots.
        let (kind, pz) = if (has_tex || water)
            && (grass
                || rock
                || water
                || paved
                || is_uneven(facet, x, y, cell.z)
                || shares_cliff
                || coastal
                || zone_edge.any()
                || seam.is_some())
        {
            let s = stretch(install, facet, x, y, cell.z, sea, sea_lift);
            let smooth = if cliff_face {
                // Keep cliff hsmooth off the water tip path; zone blur stays on non-cliffs.
                [0.0; 4]
            } else {
                s.smooth
            };
            let kind = DrawKind::Stretched {
                graphic: cell.graphic,
                tex_id: land.tex_id,
                offsets: s.offsets,
                normals: s.normals,
                smooth,
                seam,
                seam_mask,
                seam2,
                seam_mask2,
                cliff_face,
                sea: water,
                shore,
                sea_px,
            };
            // Same priority for all sea cells — per-tile z re-drew diamond edges in the depth buffer.
            let pz = if water {
                -48
            } else {
                s.average_z as i32 - 2
            };
            (kind, pz)
        } else {
            (DrawKind::Land { graphic: cell.graphic }, cell.z as i32 - 2)
        };
        draws.push(Draw { kind, tile: (x, y, cell.z), x: sx, y: sy, priority: pz, depth: depth(x, y, pz) });
    }
    for s in facet.statics(bx as u32, by as u32) {
        let (x, y) = (bx * 8 + s.x as i32, by * 8 + s.y as i32);
        if x < x0 || y < y0 || x >= x1 || y >= y1 || !static_visible(install, s.graphic) {
            continue;
        }
        let data = &install.tiledata.statics[s.graphic as usize];
        // ClassicUO wave/water statics over wet land — diamond alpha tiles that stack into the
        // "tiled translucent sea" mess. Procedural land water already covers the surface.
        // Broad skip: nameless/odd wave arts often miss is_water_name; any flat or translucent
        // static on water is surface clutter.
        let over_water = facet
            .cell(x, y)
            .and_then(|c| install.tiledata.land.get(c.graphic as usize))
            .is_some_and(is_water_land);
        if over_water
            && (data.height == 0
                || data.is(flags::TRANSLUCENT)
                || is_water_name(&data.name))
        {
            continue;
        }
        // The sea statics themselves: the procedural sheet stands in for them on sea cells, and
        // the ones buried under higher land must not show through it as teal diamonds.
        if is_sea_static(data) && (is_sea(install, facet, x, y) || (s.z as i32) < facet.z(x, y) as i32) {
            continue;
        }
        // Map-maker leftovers stashed deep under the ground (walls at z -116 below a z 60 hill).
        // They project hundreds of pixels down the screen; the client hides them behind the
        // tiles drawn later, but the sea here sits at the far plane and cannot cover anything.
        let top = s.z as i32 + data.height as i32;
        if top < BURIED_BELOW_Z && top < facet.z(x, y) as i32 - BURIED_UNDER_LAND_Z {
            continue;
        }
        let mut pz = s.z as i32;
        if data.is(flags::BACKGROUND) {
            pz -= 1;
        }
        if data.height != 0 {
            pz += 1;
        }
        if data.is(flags::MULTI_MOVABLE) {
            pz += 1;
        }
        let (sx, sy) = screen_pos(x, y, s.z as i32);
        let kind = DrawKind::Static { graphic: s.graphic, hue: s.hue };
        draws.push(Draw { kind, tile: (x, y, s.z), x: sx, y: sy, priority: pz, depth: depth(x, y, pz) });
    }
}

