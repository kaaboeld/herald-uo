use std::path::Path;

use anyhow::Result;

use crate::bytes::u16_at;
use crate::color::rgba;
use crate::mul::IndexedMul;
use crate::uop::Uop;

pub const LAND_SIZE: u32 = 44;

/// Decoded RGBA8 image.
#[derive(Clone)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

enum Source {
    Uop(Uop),
    Mul(IndexedMul),
}

/// Land tiles (index < 0x4000) and statics (0x4000 + graphic), from artLegacyMUL.uop or art.mul.
pub struct Art {
    src: Source,
}

impl Art {
    pub fn open_uop(path: &Path) -> Result<Self> {
        Ok(Self { src: Source::Uop(Uop::open(path, "build/artlegacymul/{}.tga")?) })
    }

    pub fn open_mul(data: &Path, idx: &Path) -> Result<Self> {
        Ok(Self { src: Source::Mul(IndexedMul::open(data, idx)?) })
    }

    fn raw(&self, index: usize) -> Option<&[u8]> {
        match &self.src {
            Source::Uop(u) => {
                let e = u.entry(index)?;
                u.data(&e)
            }
            Source::Mul(m) => m.get(index),
        }
    }

    pub fn land(&self, graphic: u16) -> Option<Image> {
        decode_land(self.raw(graphic as usize & 0x3FFF)?)
    }

    pub fn statik(&self, graphic: u16) -> Option<Image> {
        decode_static(self.raw(0x4000 + graphic as usize)?)
    }

    pub fn has_static(&self, graphic: u16) -> bool {
        self.raw(0x4000 + graphic as usize).is_some()
    }
}

/// 44x44 diamond stored as 22 widening rows then 22 narrowing rows.
fn decode_land(raw: &[u8]) -> Option<Image> {
    let mut px = vec![0u8; 44 * 44 * 4];
    let mut p = 0usize;
    let mut put = |x: usize, y: usize, p: &mut usize| -> Option<()> {
        if *p + 2 > raw.len() {
            return None;
        }
        let c = u16_at(raw, *p);
        *p += 2;
        let i = (y * 44 + x) * 4;
        px[i..i + 4].copy_from_slice(&rgba(c));
        Some(())
    };
    for i in 0..22 {
        let start = 21 - i;
        for x in start..start + (i + 1) * 2 {
            put(x, i, &mut p)?;
        }
    }
    for i in 0..22 {
        for x in i..i + (22 - i) * 2 {
            put(x, i + 22, &mut p)?;
        }
    }
    Some(Image { width: 44, height: 44, pixels: px })
}

/// Run-length encoded static art: per row, (x offset, run length, pixels...) pairs until (0, 0).
fn decode_static(raw: &[u8]) -> Option<Image> {
    if raw.len() < 8 {
        return None;
    }
    let width = u16_at(raw, 4) as usize;
    let height = u16_at(raw, 6) as usize;
    if width == 0 || height == 0 || width > 1024 || height > 1024 {
        return None;
    }
    let lookup = 8;
    let data_start = lookup + height * 2;
    let mut px = vec![0u8; width * height * 4];
    for y in 0..height {
        let mut p = data_start + u16_at(raw, lookup + y * 2) as usize * 2;
        let mut x = 0usize;
        loop {
            if p + 4 > raw.len() {
                return None;
            }
            let offset = u16_at(raw, p) as usize;
            let run = u16_at(raw, p + 2) as usize;
            p += 4;
            if offset + run >= 2048 {
                return None;
            }
            if offset + run == 0 {
                break;
            }
            x += offset;
            for _ in 0..run {
                if p + 2 > raw.len() || x >= width {
                    return None;
                }
                let c = u16_at(raw, p);
                p += 2;
                if c != 0 {
                    let i = (y * width + x) * 4;
                    px[i..i + 4].copy_from_slice(&rgba(c));
                }
                x += 1;
            }
        }
    }
    Some(Image { width: width as u32, height: height as u32, pixels: px })
}
