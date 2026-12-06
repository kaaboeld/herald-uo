//! Client-only atmosphere: autumn leaves, rain, downpour, snow. Never written into the map.

use std::collections::HashMap;

use uo_assets::Image;

use crate::atlas::AtlasRect;
use crate::sprites::{Blend2, FLAG_PARTICLE, FLAG_PARTICLE_LO, FLAG_TRANSLUCENT, GpuSprite};
use crate::world::{CrownEmitter, View};

pub const WEATHER_CLEAR: f32 = 0.0;
pub const WEATHER_RAIN: f32 = 1.0;
pub const WEATHER_DOWNPOUR: f32 = 2.0;
pub const WEATHER_SNOW: f32 = 3.0;

#[derive(Clone, Copy)]
pub struct ParticleArt {
    pub leaf: AtlasRect,
    pub flake: AtlasRect,
    pub drop: AtlasRect,
    pub splash: AtlasRect,
    pub puddle: AtlasRect,
}

pub fn particle_image(kind: u8) -> Image {
    match kind {
        0 => fill(3, 3, [180, 90, 28, 255]),
        1 => flake(),
        2 => streak(),
        3 => splash(),
        5 => puddle_art(),
        _ => fill(3, 3, [240, 244, 250, 220]),
    }
}

fn fill(w: u32, h: u32, c: [u8; 4]) -> Image {
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..w * h {
        pixels.extend_from_slice(&c);
    }
    Image { width: w, height: h, pixels }
}

fn streak() -> Image {
    // 1px needle — wide soft atlases read as “fat” rain after the streak stretch.
    let (w, h) = (1u32, 16u32);
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let t = y as f32 / h.max(1) as f32;
        let a = (70.0 + t * 150.0) as u8;
        let i = (y * 4) as usize;
        pixels[i] = 200;
        pixels[i + 1] = 210;
        pixels[i + 2] = 225;
        pixels[i + 3] = a;
    }
    Image { width: w, height: h, pixels }
}

fn splash() -> Image {
    let (w, h) = (7u32, 4u32);
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let dx = x as i32 - 3;
            let dy = y as i32 - 1;
            let d = dx * dx + dy * dy * 3;
            if d <= 8 {
                let i = ((y * w + x) * 4) as usize;
                pixels[i] = 200;
                pixels[i + 1] = 215;
                pixels[i + 2] = 230;
                pixels[i + 3] = (200 - d * 18).clamp(0, 200) as u8;
            }
        }
    }
    Image { width: w, height: h, pixels }
}

fn puddle_art() -> Image {
    let (w, h) = (16u32, 10u32);
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let (cx, cy) = (w as i32 / 2, h as i32 / 2);
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let nx = (x - cx) as f32 / (cx as f32);
            let ny = (y - cy) as f32 / (cy as f32);
            let d = nx * nx + ny * ny * 1.35;
            if d <= 1.0 {
                let i = ((y as u32 * w + x as u32) * 4) as usize;
                let t = (1.0 - d).clamp(0.0, 1.0);
                pixels[i] = 28;
                pixels[i + 1] = 36;
                pixels[i + 2] = 48;
                pixels[i + 3] = (40.0 + t * 170.0) as u8;
            }
        }
    }
    Image { width: w, height: h, pixels }
}

fn flake() -> Image {
    let (w, h) = (5u32, 5u32);
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    for (x, y) in [(2, 0), (2, 1), (2, 2), (2, 3), (2, 4), (0, 2), (1, 2), (3, 2), (4, 2), (1, 1), (3, 1), (1, 3), (3, 3)]
    {
        let i = ((y * w + x) * 4) as usize;
        pixels[i] = 245;
        pixels[i + 1] = 248;
        pixels[i + 2] = 255;
        pixels[i + 3] = if x == 2 && y == 2 { 255 } else { 200 };
    }
    Image { width: w, height: h, pixels }
}

fn iso_project(wx: f32, wy: f32, wz: f32) -> (f32, f32) {
    ((wx - wy) * 22.0 - 22.0, (wx + wy) * 22.0 - wz * 4.0 - 22.0)
}

fn iso_unproject(sx: f32, sy: f32, wz: f32) -> (f32, f32) {
    let a = (sx + 22.0) / 22.0;
    let b = (sy + 22.0 + wz * 4.0) / 22.0;
    ((a + b) * 0.5, (b - a) * 0.5)
}


fn crown_z(c: CrownEmitter) -> f32 {
    let sy = c.rect[1] + c.rect[3] * 0.4;
    ((c.diag as f32) * 22.0 - 22.0 - sy) / 4.0
}

struct P {
    wx: f32,
    wy: f32,
    wz: f32,
    vwx: f32,
    vwy: f32,
    vwz: f32,
    life: f32,
    max: f32,
    w: f32,
    h: f32,
    kind: u8,
    /// Ground or canopy height in world Z. Rain/snow die when they reach it.
    hit: f32,
    energy: f32,
    drain: f32,
}

pub struct Fx {
    parts: Vec<P>,
    rng: u32,
    acc: f32,
    rain_spawn: f32,
    snow_spawn: f32,
    /// Per-tile wetness and surface Z. Grows where drops land, spreads, dries when rain stops.
    puddles: HashMap<(i32, i32), (f32, f32)>,
}

impl Fx {
    pub fn new() -> Self {
        Self {
            parts: Vec::with_capacity(2048),
            rng: 1,
            acc: 0.0,
            rain_spawn: 0.0,
            snow_spawn: 0.0,
            puddles: HashMap::new(),
        }
    }

    fn unit(&mut self) -> f32 {
        // SplitMix32: consecutive samples are not collinear, so (x, y) does not stripe.
        self.rng = self.rng.wrapping_add(0x9E3779B9);
        let mut z = self.rng;
        z = (z ^ (z >> 16)).wrapping_mul(0x85EBCA6B);
        z = (z ^ (z >> 13)).wrapping_mul(0xC2B2AE35);
        z ^= z >> 16;
        z as f32 / 4294967296.0
    }

    /// Marshall–Palmer-ish diameter (mm): many small drops, few large. Clamp 0.25–4 mm.
    fn rain_diameter(&mut self, heavy: f32) -> f32 {
        let u = self.unit().clamp(1.0e-4, 0.999);
        let mean = 0.45 + 0.55 * heavy;
        (-u.ln() * mean).clamp(0.25, 4.0)
    }

    /// Random world tile in the visible AABB. Gusty rain prefers drifting world patches, not view pixels.
    fn spawn_world(&mut self, view: View, height_at: &impl Fn(i32, i32) -> (f32, f32), gusty: bool) -> (f32, f32, f32, f32) {
        let (x0, x1, y0, y1) = crate::world::visible_world(view);
        let (wx, wy) = if gusty && self.unit() < 0.72 {
            let cell = (self.unit() * 4.0).floor();
            let fx = 0.18 + 0.64 * (0.5 + 0.5 * (self.acc * 0.31 + cell * 1.7).sin());
            let fy = 0.18 + 0.64 * (0.5 + 0.5 * (self.acc * 0.23 + cell * 2.2).cos());
            let jx = (self.unit() * 2.0 - 1.0) * 3.5;
            let jy = (self.unit() * 2.0 - 1.0) * 3.5;
            (x0 + (x1 - x0) * fx + jx, y0 + (y1 - y0) * fy + jy)
        } else {
            (x0 + self.unit() * (x1 - x0), y0 + self.unit() * (y1 - y0))
        };
        // Spawn high above the landing surface so the column runs sky → deck (short bands float).
        let (terrain_z, solid_z) = height_at(wx.round() as i32, wy.round() as i32);
        let base = solid_z.max(terrain_z);
        let wz = base + 22.0 + self.unit() * 48.0;
        (wx, wy, wz, solid_z)
    }

    fn emit_rain(
        &mut self,
        view: View,
        height_at: &impl Fn(i32, i32) -> (f32, f32),
        crowns: &[CrownEmitter],
        acc: f32,
        heavy: f32,
    ) {
        let (wx, wy, wz, mut hit) = self.spawn_world(view, height_at, true);
        // Occasional canopy catch — keep rare so most drops still hit yard/roof.
        if !crowns.is_empty() && self.unit() < 0.08 {
            let c = crowns[(self.unit() * crowns.len() as f32) as usize % crowns.len()];
            hit = hit.max(crown_z(c));
        }
        let d = self.rain_diameter(heavy);
        let vwz = 70.0 + 3.78 * d.powf(0.67) * 28.0;
        let gust = (acc * 0.35).sin() * 0.65 + (acc * 0.13).sin() * 0.35;
        let wind_scale = 1.2 / (0.4 + d);
        let (jx, jy, energy, drain) = (self.unit(), self.unit(), 0.55 + self.unit() * 0.45, 0.04 + self.unit() * 0.10);
        self.push(P {
            wx,
            wy,
            wz: wz.max(hit + 10.0),
            vwx: gust * 0.045 * vwz * wind_scale + (jx - 0.5) * 2.0,
            vwy: -gust * 0.018 * vwz * wind_scale + (jy - 0.5) * 1.2,
            vwz,
            life: 0.0,
            max: 4.0,
            w: 0.9 + d * 0.22,
            h: (7.0 + d * 2.4).clamp(7.0, 14.0),
            kind: 2,
            hit,
            energy,
            drain,
        });
    }

    fn emit_snow(&mut self, view: View, height_at: &impl Fn(i32, i32) -> (f32, f32), wind: f32) {
        let (wx, wy, wz, hit) = self.spawn_world(view, height_at, false);
        let (u, jx, jy) = (self.unit(), self.unit(), self.unit());
        let energy = 0.70 + self.unit() * 0.30;
        let drain = 0.03 + self.unit() * 0.08;
        self.push(P {
            wx,
            wy,
            wz: wz.max(hit + 8.0),
            vwx: (jx - 0.5) * 1.4 + wind * 0.006,
            vwy: (jy - 0.5) * 1.4,
            vwz: 72.0 + u * 48.0,
            life: 0.0,
            max: 8.0,
            w: 7.0,
            h: 7.0,
            kind: 1,
            hit,
            energy,
            drain,
        });
    }

    fn push(&mut self, p: P) {
        if self.parts.len() < 3600 {
            self.parts.push(p);
        }
    }

    pub fn tick(
        &mut self,
        dt: f32,
        view: View,
        season: f32,
        weather: f32,
        crowns: &[CrownEmitter],
        height_at: impl Fn(i32, i32) -> (f32, f32),
        art: ParticleArt,
    ) -> Vec<GpuSprite> {
        let dt = dt.min(0.05);
        self.acc += dt;
        let autumn = {
            let s = season.rem_euclid(4.0);
            let d = (s - 2.0).abs().min((s - 6.0).abs());
            (1.0 - (d / 0.85).clamp(0.0, 1.0)).max(0.0)
        };
        let rain = smoothstep(0.18, 0.85, weather) * (1.0 - smoothstep(2.15, 2.75, weather));
        let heavy = smoothstep(1.15, 1.95, weather);
        let snow = smoothstep(2.15, 2.85, weather);
        let cold = season_cold(season);
        let rain_drops = rain * (1.0 - cold);
        let rain_snow = rain * cold;
        let wind = 40.0 + 25.0 * (self.acc * 0.7).sin();

        if autumn > 0.05 {
            let n = (crowns.len() as f32 * 6.0 * dt * autumn).min(12.0) as i32;
            for _ in 0..n {
                if crowns.is_empty() {
                    break;
                }
                let c = crowns[(self.unit() * crowns.len() as f32) as usize % crowns.len()];
                let px = c.rect[0] + self.unit() * c.rect[2];
                let py = c.rect[1] + self.unit() * c.rect[3] * 0.55;
                let cz = crown_z(c).max(8.0);
                let (wx, wy) = iso_unproject(px, py, cz);
                let outward = if px < c.rect[0] + c.rect[2] * 0.5 { -1.0 } else { 1.0 };
                let (u1, u2, u3) = (self.unit(), self.unit(), self.unit());
                self.push(P {
                    wx,
                    wy,
                    wz: cz,
                    vwx: outward * (0.4 + u1 * 0.9) + wind * 0.008,
                    vwy: -outward * (0.15 + u1 * 0.4),
                    vwz: 4.0 + u2 * 6.0,
                    life: 0.0,
                    max: 2.2 + u3 * 1.6,
                    w: 3.0,
                    h: 3.0,
                    kind: 0,
                    hit: 0.0,
                    energy: 1.0,
                    drain: 0.0,
                });
            }
        }

        let rain_rate = 480.0 * rain_drops + 320.0 * rain_drops * heavy;
        self.rain_spawn += rain_rate * dt;
        let rain_n = self.rain_spawn.floor() as i32;
        self.rain_spawn -= rain_n as f32;
        for _ in 0..rain_n {
            self.emit_rain(view, &height_at, crowns, self.acc, heavy);
        }

        let snow_flakes = snow + rain_snow;
        if snow_flakes > 0.02 {
            // Near rain density so winter weather reads as snow, not sparse dust.
            let base = 320.0 + 220.0 * snow + (420.0 + 300.0 * heavy) * rain_snow * 0.95;
            self.snow_spawn += base * dt;
        } else {
            self.snow_spawn = 0.0;
        }
        let snow_n = self.snow_spawn.floor() as i32;
        self.snow_spawn -= snow_n as f32;
        for _ in 0..snow_n {
            self.emit_snow(view, &height_at, wind);
        }

        if autumn < 0.02 && rain_drops < 0.02 && snow_flakes < 0.02 {
            self.parts.retain(|p| p.kind == 0 && p.life < p.max);
        }

        let mut born = Vec::new();
        let mut out = Vec::with_capacity(self.parts.len());
        let mut i = 0;
        while i < self.parts.len() {
            let p = &mut self.parts[i];
            p.life += dt;
            p.wx += p.vwx * dt;
            p.wy += p.vwy * dt;
            p.wz -= p.vwz * dt;
            if p.kind == 0 {
                p.wx += (p.life * 7.0).sin() * 0.25 * dt;
                p.vwz += 8.0 * dt;
            } else if p.kind == 1 || p.kind == 2 {
                p.energy -= dt * p.drain;
                p.hit = height_at(p.wx.round() as i32, p.wy.round() as i32).1;
            }
            let spent = p.energy <= 0.0;
            let landed = (p.kind == 1 || p.kind == 2) && p.wz <= p.hit && !spent;
            if landed {
                p.energy = 0.0;
                p.wz = p.hit;
                if p.kind == 2 && cold < 0.45 {
                    let (ix, iy) = (p.wx.round() as i32, p.wy.round() as i32);
                    let z = height_at(ix, iy).1;
                    let e = self.puddles.entry((ix, iy)).or_insert((0.0, z));
                    e.0 = (e.0 + 0.55).min(1.8);
                    e.1 = z;
                }
            }
            let (sx, sy) = iso_project(p.wx, p.wy, p.wz);
            let off = sy > view.y + view.h + 96.0 || sx < view.x - 80.0 || sx > view.x + view.w + 80.0;
            // Impact frame still draws; spent drops are removed the following tick.
            let dead = p.life >= p.max || off || spent || p.wz < p.hit - 8.0;
            if landed {
                let (wx, wy, wz) = (p.wx, p.wy, p.hit);
                if p.kind == 2 && cold < 0.45 {
                    let n = if heavy > 0.5 { 2 } else { 1 };
                    for k in 0..n {
                        let side = if k % 2 == 0 { -1.0 } else { 1.0 };
                        born.push(P {
                            wx: wx + side * 0.08,
                            wy,
                            wz,
                            vwx: side * 0.5,
                            vwy: 0.0,
                            vwz: -8.0 - k as f32 * 2.0,
                            life: 0.0,
                            max: 0.35 + k as f32 * 0.06,
                            w: 7.0,
                            h: 3.5,
                            kind: 3,
                            hit: wz - 4.0,
                            energy: 1.0,
                            drain: 0.0,
                        });
                    }
                } else if p.kind == 2 || p.kind == 1 {
                    born.push(P {
                        wx,
                        wy,
                        wz: wz + 0.15,
                        vwx: 0.0,
                        vwy: 0.0,
                        vwz: 0.0,
                        life: 0.0,
                        max: 2.2,
                        w: 6.0,
                        h: 6.0,
                        kind: 4,
                        hit: wz,
                        energy: 1.0,
                        drain: 0.0,
                    });
                }
            }
            if dead {
                self.parts.swap_remove(i);
                continue;
            }
            if p.kind == 3 {
                p.vwz -= 28.0 * dt;
                p.w = (p.w + 18.0 * dt).min(12.0);
            }
            let rect = match p.kind {
                0 => art.leaf,
                1 | 4 => art.flake,
                3 => art.splash,
                _ => art.drop,
            };
            let fade = if p.kind == 2 {
                1.0
            } else if p.kind == 1 {
                (p.energy / 0.12).clamp(0.0, 1.0)
            } else if p.kind == 3 || p.kind == 4 {
                1.0 - p.life / p.max
            } else {
                1.0
            };
            if fade > 0.05 {
                let alpha = if p.kind == 2 {
                    0.52 * fade
                } else if p.kind == 1 {
                    0.62 * fade
                } else {
                    0.48 * fade
                };
                let (dx, dy, rw, rh, lift) = if p.kind == 2 {
                    let dsx = 22.0 * (p.vwx - p.vwy);
                    let dsy = 22.0 * (p.vwx + p.vwy) + 4.0 * p.vwz;
                    let speed = (dsx * dsx + dsy * dsy).sqrt().max(1.0);
                    let len = (speed * 0.011).min(p.h).max(3.0);
                    let (hsx, hsy) = iso_project(p.wx, p.wy, p.hit);
                    let to_hx = hsx - sx;
                    let to_hy = hsy - sy;
                    let to_hit = (to_hx * to_hx + to_hy * to_hy).sqrt();
                    // Near the deck, snap the tip onto the surface so impacts read on roof/yard.
                    if to_hit > 0.5 && to_hit <= len * 1.8 {
                        let trail = to_hit.clamp(2.0, len);
                        (hsx, hsy, p.w, trail, [-to_hx, -to_hy, 0.0, 0.0])
                    } else {
                        (sx, sy, p.w, len, [dsx, dsy, 0.0, 0.0])
                    }
                } else if p.kind == 3 {
                    (sx, sy, p.w * fade.max(0.4), p.h * fade, [0.0; 4])
                } else {
                    (sx, sy, p.w, p.h, [0.0; 4])
                };
                out.push(GpuSprite {
                    rect: [dx, dy, rw, rh],
                    uv: rect.uv(),
                    lift,
                    normals: [0; 4],
                    diag: (p.wx + p.wy).round() as i32,
                    sub: (127.0 + p.wz) * 0.01,
                    layer: rect.layer,
                    flags_hue: FLAG_TRANSLUCENT | FLAG_PARTICLE | FLAG_PARTICLE_LO | ((alpha * 255.0) as u32).min(255),
                    blend_uv: [0.0; 4],
                    blend_layer: 0,
                    seam_mask: 0,
                    tile_x: 0,
                    tile_y: 0,
                    blend2: Blend2::NONE,
                });
            }
            i += 1;
        }
        for p in born {
            self.push(p);
        }
        self.tick_puddles(dt, rain_drops > 0.05);
        out
    }

    /// Track landing wetness for shader-only ground darkening later; no screen-space puddle quads.
    fn tick_puddles(&mut self, dt: f32, raining: bool) {
        let dry = if raining { 0.02 } else { 0.14 };
        self.puddles.retain(|_, (w, _)| {
            *w -= dt * dry;
            *w > 0.04
        });
    }
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn circ_dist(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(4.0);
    d.min(4.0 - d)
}

/// 0 in spring/summer, ramps through late autumn, 1 in winter — rain becomes snow.
fn season_cold(season: f32) -> f32 {
    let d = circ_dist(season.rem_euclid(4.0), 3.0);
    1.0 - smoothstep(0.18, 1.05, d)
}

pub fn sky_clear(season: f32, weather: f32, hour: f32) -> [f32; 3] {
    let h = hour.rem_euclid(24.0);
    if h < 5.5 || h > 18.5 {
        return [0.012, 0.016, 0.04];
    }
    let elev = ((h - 6.0) / 12.0).clamp(0.0, 1.0) * std::f32::consts::PI;
    let e = elev.sin();
    let dawn = [0.14, 0.055, 0.03];
    let rain_wx = smoothstep(0.18, 0.85, weather) * (1.0 - smoothstep(2.15, 2.75, weather));
    let heavy = smoothstep(1.15, 1.95, weather);
    let cold = season_cold(season);
    let rain = rain_wx * (1.0 - cold);
    let snow = {
        let wx = smoothstep(2.15, 2.85, weather);
        let se = season_cold(season);
        wx.max(rain_wx * cold).max(se * 0.35)
    };
    let clear = [0.02, 0.02, 0.03];
    let rain_sky = [
        0.045 - 0.015 * heavy,
        0.05 - 0.015 * heavy,
        0.07 - 0.02 * heavy,
    ];
    let snow_sky = [0.11, 0.13, 0.16];
    let noon = [
        clear[0] + (rain_sky[0] - clear[0]) * rain + (snow_sky[0] - clear[0]) * snow * (1.0 - rain),
        clear[1] + (rain_sky[1] - clear[1]) * rain + (snow_sky[1] - clear[1]) * snow * (1.0 - rain),
        clear[2] + (rain_sky[2] - clear[2]) * rain + (snow_sky[2] - clear[2]) * snow * (1.0 - rain),
    ];
    [dawn[0] + (noon[0] - dawn[0]) * e, dawn[1] + (noon[1] - dawn[1]) * e, dawn[2] + (noon[2] - dawn[2]) * e]
}
