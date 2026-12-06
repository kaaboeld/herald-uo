//! Reference software rasterizer for scene draws; used to validate readers and ordering against the GPU path.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use glam::{Vec2, Vec3};
use uo_assets::tiledata::flags;
use uo_assets::{Image, Install};

use crate::scene::{Draw, DrawKind};

pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub origin: (i32, i32),
    pub pixels: Vec<u8>,
}

impl Canvas {
    pub fn new(width: u32, height: u32, origin: (i32, i32)) -> Self {
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        for p in pixels.chunks_exact_mut(4) {
            p[3] = 255;
        }
        Self { width, height, origin, pixels }
    }

    fn put(&mut self, x: i32, y: i32, c: [u8; 4]) {
        let (x, y) = (x - self.origin.0, y - self.origin.1);
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || c[3] == 0 {
            return;
        }
        let i = ((y as u32 * self.width + x as u32) * 4) as usize;
        self.pixels[i..i + 3].copy_from_slice(&c[..3]);
    }

    pub fn save_png(&self, path: &Path) -> Result<()> {
        let file = std::io::BufWriter::new(std::fs::File::create(path)?);
        let mut enc = png::Encoder::new(file, self.width, self.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()?.write_image_data(&self.pixels)?;
        Ok(())
    }
}

#[derive(Default)]
struct Cache {
    land: HashMap<u16, Option<Image>>,
    statics: HashMap<u16, Option<Image>>,
    tex: HashMap<u16, Option<Image>>,
}

fn hued(install: &Install, c: [u8; 4], hue: u16, partial: bool) -> [u8; 4] {
    let h = (hue & 0x3FFF) as usize;
    if h == 0 || c[3] == 0 {
        return c;
    }
    let Some(ramp) = install.hues.ramps.get(h - 1) else { return c };
    if partial && !(c[0] == c[1] && c[1] == c[2]) {
        return c;
    }
    uo_assets::color::rgba(ramp[(c[0] as usize * 31 + 127) / 255])
}

/// ClassicUO's land lighting: half-lambert against a light coming from the bottom of the screen.
fn light(n: Vec3) -> f32 {
    let base = n.normalize().dot(Vec3::new(0.0, 1.0, 1.0).normalize()).max(0.0) * 0.5 + 0.5;
    let flat = std::f32::consts::FRAC_1_SQRT_2 * 0.5 + 0.5;
    (base / flat).min(1.25)
}

fn blit(canvas: &mut Canvas, img: &Image, x: i32, y: i32, tint: impl Fn([u8; 4]) -> [u8; 4]) {
    for py in 0..img.height {
        for px in 0..img.width {
            let i = ((py * img.width + px) * 4) as usize;
            let c: [u8; 4] = img.pixels[i..i + 4].try_into().unwrap();
            if c[3] != 0 {
                canvas.put(x + px as i32, y + py as i32, tint(c));
            }
        }
    }
}

fn edge(a: Vec2, b: Vec2, p: Vec2) -> f32 {
    (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x)
}

/// Fills triangle `v` with texture `img` sampled at `uv` (0..1), shading by interpolated normals.
fn triangle(canvas: &mut Canvas, img: &Image, v: [Vec2; 3], uv: [Vec2; 3], n: [Vec3; 3]) {
    let area = edge(v[0], v[1], v[2]);
    if area.abs() < 1e-6 {
        return;
    }
    let min = v[0].min(v[1]).min(v[2]).floor();
    let max = v[0].max(v[1]).max(v[2]).ceil();
    for y in min.y as i32..max.y as i32 {
        for x in min.x as i32..max.x as i32 {
            let p = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
            let w = [edge(v[1], v[2], p) / area, edge(v[2], v[0], p) / area, edge(v[0], v[1], p) / area];
            if w.iter().any(|&w| w < 0.0) {
                continue;
            }
            let t = uv[0] * w[0] + uv[1] * w[1] + uv[2] * w[2];
            let p = t.x * 0.5;
            let u = 1.0 - ((p - p.floor()) * 2.0 - 1.0).abs();
            let tx = ((u * img.width as f32) as u32).min(img.width - 1);
            let ty = ((t.y * img.height as f32) as u32).min(img.height - 1);
            let i = ((ty * img.width + tx) * 4) as usize;
            let l = light(n[0] * w[0] + n[1] * w[1] + n[2] * w[2]);
            let c = &img.pixels[i..i + 4];
            let s = |v: u8| (v as f32 * l).min(255.0) as u8;
            canvas.put(x, y, [s(c[0]), s(c[1]), s(c[2]), 255]);
        }
    }
}

pub fn render(install: &Install, draws: &[Draw], canvas: &mut Canvas) {
    let mut cache = Cache::default();
    for d in draws {
        match d.kind {
            DrawKind::Land { graphic } => {
                let img = cache.land.entry(graphic).or_insert_with(|| install.art.land(graphic));
                if let Some(img) = img {
                    blit(canvas, img, d.x, d.y, |c| c);
                }
            }
            DrawKind::Stretched { graphic, tex_id, offsets, normals, .. } => {
                let tex = cache.tex.entry(tex_id).or_insert_with(|| install.texmaps.get(tex_id));
                let Some(img) = tex else {
                    if let Some(img) = install.art.land(graphic) {
                        blit(canvas, &img, d.x, d.y, |c| c);
                    }
                    continue;
                };
                let (x, y) = (d.x as f32, (d.y + d.tile.2 as i32 * 4) as f32);
                let [t, r, l, b] = offsets;
                let p = [
                    Vec2::new(x + 22.0, y - t),
                    Vec2::new(x + 44.0, y + 22.0 - r),
                    Vec2::new(x, y + 22.0 - l),
                    Vec2::new(x + 22.0, y + 44.0 - b),
                ];
                let (tx, ty) = (d.tile.0, d.tile.1);
                let uw = |dx: i32, dy: i32| (tx + dx - ty - dy) as f32 * 0.25;
                let uv = [
                    Vec2::new(uw(0, 0), 0.0),
                    Vec2::new(uw(1, 0), 0.0),
                    Vec2::new(uw(0, 1), 1.0),
                    Vec2::new(uw(1, 1), 1.0),
                ];
                triangle(canvas, img, [p[0], p[1], p[2]], [uv[0], uv[1], uv[2]], [normals[0], normals[1], normals[2]]);
                triangle(canvas, img, [p[1], p[3], p[2]], [uv[1], uv[3], uv[2]], [normals[1], normals[3], normals[2]]);
            }
            DrawKind::Static { graphic, hue } => {
                let img = cache.statics.entry(graphic).or_insert_with(|| install.art.statik(graphic));
                if let Some(img) = img {
                    let partial = install.tiledata.statics[graphic as usize].is(flags::PARTIAL_HUE);
                    let x = d.x - (img.width as i32 / 2 - 22);
                    let y = d.y - (img.height as i32 - 44);
                    blit(canvas, img, x, y, |c| hued(install, c, hue, partial));
                }
            }
        }
    }
}
