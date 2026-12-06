use std::path::Path;

use anyhow::Result;

use crate::art::Image;
use crate::bytes::u16_at;
use crate::color::rgba;
use crate::mul::IndexedMul;

/// Square terrain textures (64 or 128 px) used for land tiles stretched over uneven ground.
pub struct Texmaps {
    mul: IndexedMul,
}

impl Texmaps {
    pub fn open(data: &Path, idx: &Path) -> Result<Self> {
        Ok(Self { mul: IndexedMul::open(data, idx)? })
    }

    pub fn len(&self) -> usize {
        self.mul.len()
    }

    pub fn has(&self, id: u16) -> bool {
        self.mul.entry(id as usize).is_some()
    }

    pub fn get(&self, id: u16) -> Option<Image> {
        let raw = self.mul.get(id as usize)?;
        let size = if raw.len() == 8192 { 64 } else { 128 };
        if raw.len() < size * size * 2 {
            return None;
        }
        let mut px = vec![0u8; size * size * 4];
        for i in 0..size * size {
            px[i * 4..i * 4 + 4].copy_from_slice(&rgba(u16_at(raw, i * 2)));
        }
        Some(Image { width: size as u32, height: size as u32, pixels: px })
    }
}
