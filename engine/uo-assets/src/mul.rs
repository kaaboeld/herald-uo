use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result};
use memmap2::Mmap;

use crate::bytes::u32_at;

pub fn map_file(path: &Path) -> Result<Mmap> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    Ok(unsafe { Mmap::map(&file)? })
}

#[derive(Clone, Copy, Debug)]
pub struct IdxEntry {
    pub offset: u32,
    pub length: u32,
    pub extra: u32,
}

/// A MUL data file with its 12-byte-per-entry index (artidx/art, texidx/texmaps...).
pub struct IndexedMul {
    data: Mmap,
    index: Vec<IdxEntry>,
}

impl IndexedMul {
    pub fn open(data: &Path, idx: &Path) -> Result<Self> {
        let raw = map_file(idx)?;
        let index = (0..raw.len() / 12)
            .map(|i| IdxEntry {
                offset: u32_at(&raw, i * 12),
                length: u32_at(&raw, i * 12 + 4),
                extra: u32_at(&raw, i * 12 + 8),
            })
            .collect();
        Ok(Self { data: map_file(data)?, index })
    }

    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn entry(&self, i: usize) -> Option<IdxEntry> {
        let e = *self.index.get(i)?;
        if e.offset == u32::MAX || e.length == 0 || e.length == u32::MAX {
            return None;
        }
        Some(e)
    }

    pub fn get(&self, i: usize) -> Option<&[u8]> {
        let e = self.entry(i)?;
        let start = e.offset as usize;
        self.data.get(start..start + e.length as usize)
    }
}
