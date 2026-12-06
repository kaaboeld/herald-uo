//! Relief maps baked on the worker threads next to the decoded sprite.
//!
//! Preferred source is a precomputed height mask under `derived/tiles/mask` (Rec.601 luma, written by
//! `tilegray`). When that file is missing, statics fall back to a silhouette-plus-brightness height
//! field. Either way the output is RGBA8 in the sprite's layout: normal xy in RG, occlusion in B, and
//! in A the brightness scale that keeps the sprite's average shade equal to the original art.

use std::path::{Path, PathBuf};

use glam::{Vec2, Vec3};
use uo_assets::Image;
use uo_assets::tiledata::{StaticTile, flags};

/// Must match SUN in sprite.wgsl: screen space, x right, y down, z towards the viewer.
const SUN: Vec3 = Vec3::new(-0.4, -0.5, 0.77);
/// Upper bound of the brightness scale stored in A (A = 1 means this value).
pub const MAX_SCALE: f32 = 1.5;
const CONTACT_PX: f32 = 6.0;

enum Shape {
    Foliage,
    /// Wall face normal in screen space (left- or right-facing).
    Wall(Vec3),
    /// Roof / stair plane tilted in screen space.
    Roof(Vec3),
    Other,
}

fn shape_for(data: &StaticTile, bottoms: &[Option<usize>]) -> Shape {
    if data.is(flags::FOLIAGE) {
        Shape::Foliage
    } else if data.is(flags::WALL) || data.is(flags::WINDOW) || data.is(flags::DOOR) {
        wall_face(bottoms).map_or(Shape::Other, Shape::Wall)
    } else if data.is(flags::ROOF) || data.is(flags::STAIR_BACK) || data.is(flags::STAIR_RIGHT)
        || (data.is(flags::SURFACE) && data.is(flags::BRIDGE))
    {
        roof_tilt(bottoms).map_or(Shape::Other, Shape::Roof)
    } else {
        Shape::Other
    }
}

fn lit(n: Vec3) -> f32 {
    (n.dot(SUN.normalize()) * 0.5 + 0.5) / (SUN.normalize().z * 0.5 + 0.5)
}

/// Lowest opaque row of every column, `None` for empty columns.
fn column_bottoms(w: usize, h: usize, solid: &[bool]) -> Vec<Option<usize>> {
    (0..w).map(|x| (0..h).rev().find(|&y| solid[y * w + x])).collect()
}

/// Fit slope of the bottom silhouette across opaque columns.
fn bottom_slope(bottoms: &[Option<usize>]) -> Option<f32> {
    let pts: Vec<Vec2> =
        bottoms.iter().enumerate().filter_map(|(x, b)| b.map(|y| Vec2::new(x as f32, y as f32))).collect();
    if pts.len() < 8 {
        return None;
    }
    let n = pts.len() as f32;
    let mean = pts.iter().copied().sum::<Vec2>() / n;
    let (sxy, sxx) = pts.iter().fold((0.0, 0.0), |(a, b), p| (a + (p.x - mean.x) * (p.y - mean.y), b + (p.x - mean.x).powi(2)));
    Some(sxy / sxx.max(1.0))
}

/// Walls are drawn as a "\" (facing left) or "/" (facing right) band; the slope of the bottom contour
/// tells which. Posts and corners have no clear slope and get the generic shape.
fn wall_face(bottoms: &[Option<usize>]) -> Option<Vec3> {
    let slope = bottom_slope(bottoms)?;
    if slope > 0.3 {
        Some(Vec3::new(-0.55, 0.0, 0.83))
    } else if slope < -0.3 {
        Some(Vec3::new(0.55, 0.0, 0.83))
    } else {
        None
    }
}

/// Roof / stair faces: gentler lean than walls, with a slight upward tilt toward the viewer.
fn roof_tilt(bottoms: &[Option<usize>]) -> Option<Vec3> {
    match bottom_slope(bottoms) {
        Some(slope) if slope > 0.2 => Some(Vec3::new(-0.42, -0.18, 0.89).normalize()),
        Some(slope) if slope < -0.2 => Some(Vec3::new(0.42, -0.18, 0.89).normalize()),
        Some(_) | None => Some(Vec3::new(0.0, -0.38, 0.925).normalize()),
    }
}

/// Two-pass chamfer distance (in pixels) from each opaque pixel to the nearest transparent one or the
/// image border.
fn edge_distance(w: usize, h: usize, solid: &[bool]) -> Vec<f32> {
    const D: f32 = 1.0;
    const DD: f32 = std::f32::consts::SQRT_2;
    let mut d: Vec<f32> = solid.iter().map(|&s| if s { f32::MAX } else { 0.0 }).collect();
    let at = |d: &[f32], x: isize, y: isize| -> f32 {
        if x < 0 || y < 0 || x >= w as isize || y >= h as isize { 0.0 } else { d[y as usize * w + x as usize] }
    };
    for y in 0..h as isize {
        for x in 0..w as isize {
            let i = y as usize * w + x as usize;
            if d[i] > 0.0 {
                let m = (at(&d, x - 1, y) + D)
                    .min(at(&d, x, y - 1) + D)
                    .min(at(&d, x - 1, y - 1) + DD)
                    .min(at(&d, x + 1, y - 1) + DD);
                d[i] = d[i].min(m);
            }
        }
    }
    for y in (0..h as isize).rev() {
        for x in (0..w as isize).rev() {
            let i = y as usize * w + x as usize;
            if d[i] > 0.0 {
                let m = (at(&d, x + 1, y) + D)
                    .min(at(&d, x, y + 1) + D)
                    .min(at(&d, x + 1, y + 1) + DD)
                    .min(at(&d, x - 1, y + 1) + DD);
                d[i] = d[i].min(m);
            }
        }
    }
    d
}

pub fn bake(img: &Image, data: &StaticTile, caster: bool) -> Vec<u8> {
    let (w, h) = (img.width as usize, img.height as usize);
    let px = &img.pixels;
    let solid: Vec<bool> = (0..w * h).map(|i| px[i * 4 + 3] >= 128).collect();
    let bottoms = column_bottoms(w, h, &solid);
    let shape = shape_for(data, &bottoms);

    let dist = edge_distance(w, h, &solid);
    let (radius, bump) = match shape {
        Shape::Foliage => (10.0, 3.0),
        Shape::Wall(_) => (2.0, 1.5),
        Shape::Roof(_) => (3.0, 1.75),
        Shape::Other => (4.0, 2.0),
    };
    let height: Vec<f32> = (0..w * h)
        .map(|i| {
            if !solid[i] {
                return 0.0;
            }
            let t = (dist[i] / radius).min(1.0);
            let lum = (px[i * 4] as f32 * 0.299 + px[i * 4 + 1] as f32 * 0.587 + px[i * 4 + 2] as f32 * 0.114) / 255.0;
            // Dome profile: steep at the silhouette, flat on top.
            radius * (1.0 - (1.0 - t) * (1.0 - t)).sqrt() + bump * lum
        })
        .collect();
    let base = match shape {
        Shape::Wall(n) | Shape::Roof(n) => n,
        _ => Vec3::Z,
    };
    encode(w, h, &solid, &height, &bottoms, caster, base)
}

/// Height from a `tilegray` mask: R is Rec.601 luma (0 if the art pixel is transparent).
/// When `data` is a house wall/roof, the base normal follows the silhouette orientation so
/// `relief_light` responds to surface facing (masks alone were previously always face-up).
pub fn bake_from_mask(img: &Image, mask: &Image, data: Option<&StaticTile>, caster: bool) -> Vec<u8> {
    let (w, h) = (img.width as usize, img.height as usize);
    let px = &img.pixels;
    let mx = &mask.pixels;
    let solid: Vec<bool> = (0..w * h).map(|i| px[i * 4 + 3] >= 128).collect();
    let bottoms = column_bottoms(w, h, &solid);
    let shape = data.map(|d| shape_for(d, &bottoms)).unwrap_or(Shape::Other);
    let scale = match shape {
        Shape::Wall(_) => 4.5,
        Shape::Roof(_) => 5.0,
        _ => 6.0,
    };
    let height: Vec<f32> = (0..w * h)
        .map(|i| if solid[i] { mx[i * 4] as f32 / 255.0 * scale } else { 0.0 })
        .collect();
    let base = match shape {
        Shape::Wall(n) | Shape::Roof(n) => n,
        _ => Vec3::Z,
    };
    encode(w, h, &solid, &height, &bottoms, caster, base)
}

pub fn mask_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../derived/tiles/mask")
}

pub fn load_mask(kind: &str, id: u16) -> Option<Image> {
    read_rgba(&mask_dir().join(kind).join(format!("{id:04x}.png")))
}

fn read_rgba(path: &Path) -> Option<Image> {
    let file = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut reader = png::Decoder::new(file).read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    buf.truncate(info.buffer_size());
    Some(Image { width: info.width, height: info.height, pixels: buf })
}

fn encode(
    w: usize,
    h: usize,
    solid: &[bool],
    height: &[f32],
    bottoms: &[Option<usize>],
    caster: bool,
    base: Vec3,
) -> Vec<u8> {
    let hgt = |x: isize, y: isize| -> f32 {
        if x < 0 || y < 0 || x >= w as isize || y >= h as isize { 0.0 } else { height[y as usize * w + x as usize] }
    };

    let mut out = vec![0u8; w * h * 4];
    // Normalise by the face's own light so the scale only cancels bump/occlusion darkening: a wall
    // facing away from the sun must stay darker than the one facing it, or buildings read flat.
    let face = lit(base.normalize()).max(1e-3);
    let mut sum = 0.0f32;
    let mut count = 0usize;
    const DIRS: [(f32, f32); 8] =
        [(1.0, 0.0), (0.707, 0.707), (0.0, 1.0), (-0.707, 0.707), (-1.0, 0.0), (-0.707, -0.707), (0.0, -1.0), (0.707, -0.707)];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if !solid[i] {
                continue;
            }
            let (xi, yi) = (x as isize, y as isize);
            let gx = (hgt(xi + 1, yi) - hgt(xi - 1, yi)) * 0.5;
            let gy = (hgt(xi, yi + 1) - hgt(xi, yi - 1)) * 0.5;
            let n = (base + Vec3::new(-gx, -gy, 0.0) * 0.5).normalize();

            // Horizon occlusion: how far neighbours rise above this pixel, at a few distances.
            let h0 = height[i];
            let mut occ = 0.0;
            for (dx, dy) in DIRS {
                let mut m: f32 = 0.0;
                for r in [2.0f32, 4.0, 8.0] {
                    let s = hgt(xi + (dx * r).round() as isize, yi + (dy * r).round() as isize);
                    m = m.max((s - h0) / r);
                }
                occ += m.min(1.0);
            }
            let mut ao = 1.0 - 0.35 * occ / DIRS.len() as f32;
            if caster && let Some(b) = bottoms[x] {
                let up = (b - y) as f32;
                if up < CONTACT_PX {
                    ao *= 0.65 + 0.35 * up / CONTACT_PX;
                }
            }
            let shade = lit(n) * ao / face;
            sum += shade;
            count += 1;
            let enc = |v: f32| ((v * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            out[i * 4] = enc(n.x);
            out[i * 4 + 1] = enc(n.y);
            out[i * 4 + 2] = (ao.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    let scale = if count > 0 { (count as f32 / sum.max(1e-3)).clamp(1.0 / MAX_SCALE, MAX_SCALE) } else { 1.0 };
    let a = ((scale - 1.0 / MAX_SCALE) / (MAX_SCALE - 1.0 / MAX_SCALE) * 255.0).round() as u8;
    for i in 0..w * h {
        out[i * 4 + 3] = a;
    }
    out
}
