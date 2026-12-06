use std::path::Path;

use anyhow::Result;

use crate::art::Image;
use crate::bytes::{u16_at, u32_at};
use crate::color::rgba;
use crate::mul::IndexedMul;
use crate::uop::Uop;

const FRAME_END: i32 = 0x7FFF_7FFF;

/// Creature animations from anim.mul and, for humans (400+), AnimationFrame*.uop.
pub struct Anims {
    mul: IndexedMul,
    uop: Vec<Uop>,
}

impl Anims {
    pub fn open(dir: &Path) -> Result<Self> {
        let mul = IndexedMul::open(&dir.join("anim.mul"), &dir.join("anim.idx"))?;
        let mut uop = Vec::new();
        for i in 0..10 {
            let path = dir.join(format!("AnimationFrame{i}.uop"));
            if path.exists() {
                uop.push(Uop::open(&path, "")?);
            }
        }
        Ok(Self { mul, uop })
    }

    pub fn uses_uop(&self, body: u16) -> bool {
        body >= 400 && uop_bytes(&self.uop, body, 2).is_some()
    }

    /// `PeopleAnimationGroup`: WalkUnarmed=0, WalkArmed=1, RunUnarmed=2, Stand=4.
    /// UOP people use action 0 for walk as well (not Run=2).
    pub fn walk_group(&self, _body: u16) -> u8 {
        0
    }

    fn mul_group(&self, _body: u16, group: u8) -> u8 {
        group
    }

    pub fn frame(&self, body: u16, group: u8, dir: u8, frame: usize) -> Option<AnimFrame> {
        let (dir, mirror) = anim_dir(dir);
        let mul_g = self.mul_group(body, group);
        let raw = uop_group_frames(&self.uop, body, group, dir)
            .or_else(|| mul_group_frames(&self.mul, body, mul_g, dir))?;
        if raw.is_empty() {
            return None;
        }
        let mut f = raw[frame % raw.len()].clone();
        if mirror {
            f = f.mirrored();
        }
        Some(f)
    }

    pub fn frame_count(&self, body: u16, group: u8, dir: u8) -> usize {
        let (dir, _) = anim_dir(dir);
        let mul_g = self.mul_group(body, group);
        uop_group_frames(&self.uop, body, group, dir)
            .or_else(|| mul_group_frames(&self.mul, body, mul_g, dir))
            .map(|v| v.len())
            .unwrap_or(0)
    }
}

#[derive(Clone)]
pub struct AnimFrame {
    pub image: Image,
    pub center_x: i16,
    pub center_y: i16,
}

impl AnimFrame {
    pub fn opaque_pixels(&self) -> usize {
        self.image.pixels.chunks_exact(4).filter(|p| p[3] > 0).count()
    }

    fn mirrored(&self) -> Self {
        let (w, h) = (self.image.width as usize, self.image.height as usize);
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let src = (y * w + x) * 4;
                let dst = (y * w + (w - 1 - x)) * 4;
                px[dst..dst + 4].copy_from_slice(&self.image.pixels[src..src + 4]);
            }
        }
        Self {
            image: Image { width: w as u32, height: h as u32, pixels: px },
            center_x: (w as i16) - self.center_x,
            center_y: self.center_y,
        }
    }
}

/// ClassicUO `GetAnimDirection` (5 stored facings). East/South share slot 1;
/// CUO mirrors East (`dir == 2`) and leaves South unflipped — same as our pixel flip.
pub fn anim_dir(dir: u8) -> (u8, bool) {
    match dir {
        2 => (1, true),  // East — mirrored
        4 => (1, false), // South — unflipped
        1 => (2, true),
        5 => (2, false),
        0 => (3, true),
        6 => (3, false),
        3 => (0, false),
        _ => (4, false),
    }
}

fn uop_path(body: u16, group: u8) -> String {
    format!("build/animationlegacyframe/{body:06}/{group:02}.bin")
}

fn uop_bytes(uop: &[Uop], body: u16, group: u8) -> Option<Vec<u8>> {
    let path = uop_path(body, group);
    uop.iter().find_map(|u| u.read_path(&path))
}

fn uop_group_frames(uop: &[Uop], body: u16, group: u8, dir: u8) -> Option<Vec<AnimFrame>> {
    let data = uop_bytes(uop, body, group)?;
    decode_uop_group(&data, group, dir)
}

fn mul_group_frames(mul: &IndexedMul, body: u16, group: u8, dir: u8) -> Option<Vec<AnimFrame>> {
    let idx = mul_index(body, group, dir);
    let data = mul.get(idx)?;
    decode_mul_group(data)
}

pub fn mul_index(body: u16, group: u8, dir: u8) -> usize {
    let body = body as usize;
    let base = if body < 200 {
        body * 110
    } else if body < 400 {
        22000 + (body - 200) * 65
    } else {
        35000 + (body - 400) * 175
    };
    base + group as usize * 5 + dir as usize
}

fn decode_mul_group(data: &[u8]) -> Option<Vec<AnimFrame>> {
    if data.len() < 516 {
        return None;
    }
    let palette: Vec<u16> = (0..256).map(|i| u16_at(data, i * 2)).collect();
    let count = u32_at(data, 512) as usize;
    let mut out = Vec::with_capacity(count);
    for frame in 0..count {
        let off = 512 + u32_at(data, 516 + frame * 4) as usize;
        if off < data.len() {
            if let Some(f) = decode_sprite(&data[off..], &palette, false) {
                out.push(f);
            }
        }
    }
    Some(out)
}

const UOP_HDR: usize = 16;

/// ClassicUO `ReadUOPAnimationFrames`.
fn decode_uop_group(data: &[u8], group: u8, direction: u8) -> Option<Vec<AnimFrame>> {
    if data.len() < 40 {
        return None;
    }
    let num = i32::from_le_bytes(data[32..36].try_into().ok()?);
    let table = u32::from_le_bytes(data[36..40].try_into().ok()?) as usize;
    if table >= data.len() {
        return None;
    }
    let nframes = ((num as f32 / 5.0).round() as usize).clamp(1, 64);
    let mut out = vec![];
    let mut rd = table;
    for d in 0..=direction {
        rd = table;
        for slot in 0..nframes {
            if rd + UOP_HDR > data.len() {
                break;
            }
            let g = u16::from_le_bytes(data[rd..rd + 2].try_into().ok()?);
            if g != group as u16 {
                return if out.is_empty() { None } else { Some(out) };
            }
            let frame_id = u16::from_le_bytes(data[rd + 2..rd + 4].try_into().ok()?);
            let data_off = u32::from_le_bytes(data[rd + 12..rd + 16].try_into().ok()?) as usize;
            let want = ((frame_id as usize).saturating_sub(1)) % nframes;
            if slot < want {
                rd += UOP_HDR;
                continue;
            }
            if slot > want {
                break;
            }
            if d == direction {
                let start = rd + data_off;
                if start + 512 < data.len() {
                    let palette: Vec<u16> = (0..256).map(|i| u16_at(data, start + i * 2)).collect();
                    if let Some(f) = decode_sprite(&data[start + 512..], &palette, true) {
                        out.push(f);
                    }
                }
            }
            rd += UOP_HDR;
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// ClassicUO `ReadSpriteData` for MUL/UOP animations.
fn decode_sprite(data: &[u8], palette: &[u16], alpha_check: bool) -> Option<AnimFrame> {
    if data.len() < 8 {
        return None;
    }
    let cx = i16::from_le_bytes([data[0], data[1]]);
    let cy = i16::from_le_bytes([data[2], data[3]]);
    let w = i16::from_le_bytes([data[4], data[5]]);
    let h = i16::from_le_bytes([data[6], data[7]]);
    if w <= 0 || h <= 0 {
        return None;
    }
    let (w, h) = (w as usize, h as usize);
    let mut px = vec![0u8; w * h * 4];
    let mut rd = 8usize;
    while rd + 4 <= data.len() {
        let v = i32::from_le_bytes(data[rd..rd + 4].try_into().ok()?);
        rd += 4;
        if v == FRAME_END {
            break;
        }
        let run = (v & 0xfff) as usize;
        let mut col = ((v >> 22) & 0x3ff) as i32;
        if col & 0x200 != 0 {
            col |= -512;
        }
        let mut row = ((v >> 12) & 0x3ff) as i32;
        if row & 0x200 != 0 {
            row |= -512;
        }
        col += cx as i32;
        row += cy as i32 + h as i32;
        let mut idx = row * w as i32 + col;
        for _ in 0..run {
            if rd >= data.len() {
                break;
            }
            if idx >= 0 {
                let ui = idx as usize;
                if ui < w * h {
                    let pi = data[rd] as usize;
                    if !alpha_check || pi != 0 {
                        let i = ui * 4;
                        px[i..i + 4].copy_from_slice(&rgba(palette[pi]));
                    }
                }
            }
            rd += 1;
            idx += 1;
        }
    }
    Some(AnimFrame {
        image: Image { width: w as u32, height: h as u32, pixels: px },
        center_x: cx,
        center_y: cy,
    })
}


#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn human_walk_cycle() {
        let a = Anims::open(&crate::default_install_dir()).expect("anims");
        assert_eq!(a.walk_group(400), 0);
        assert!(a.frame_count(400, 0, 3) >= 8);
        let a0 = a.frame(400, 0, 3, 0).unwrap();
        let a4 = a.frame(400, 0, 3, 4).unwrap();
        assert_ne!(
            a0.image.pixels.iter().map(|b| *b as u64).sum::<u64>(),
            a4.image.pixels.iter().map(|b| *b as u64).sum::<u64>(),
            "walk frames must differ"
        );
        assert!(a.frame(434, 0, 3, 0).is_some());
        assert!(a.frame(431, 0, 3, 0).is_some());
    }
}
