use std::path::Path;

use anyhow::{Result, bail};
use memmap2::Mmap;

use crate::bytes::{u16_at, u32_at};
use crate::mul::map_file;
use crate::uop::Uop;

pub const BLOCK_BYTES: usize = 4 + 64 * 3;
const BLOCKS_PER_UOP_ENTRY: usize = 4096;

#[derive(Clone, Copy, Debug, Default)]
pub struct Cell {
    pub graphic: u16,
    pub z: i8,
}

#[derive(Clone, Copy, Debug)]
pub struct StaticEntry {
    pub graphic: u16,
    pub x: u8,
    pub y: u8,
    pub z: i8,
    pub hue: u16,
}

enum Terrain {
    /// Data offset of each 4096-block UOP entry.
    Uop(Uop, Vec<Option<usize>>),
    Mul(Mmap),
}

/// One facet: terrain blocks (8x8 cells) and their statics.
pub struct Facet {
    pub width: u32,
    pub height: u32,
    terrain: Terrain,
    staidx: Mmap,
    statics: Mmap,
}

impl Facet {
    /// The `x` variants (map0xLegacyMUL.uop) use the same inner paths as the base map.
    pub fn open_uop(map: &Path, index: u32, staidx: &Path, statics: &Path, width: u32, height: u32) -> Result<Self> {
        let pattern = format!("build/map{index}legacymul/{{}}.dat");
        let uop = Uop::open(map, &pattern)?;
        let blocks = (width as usize / 8) * (height as usize / 8);
        let offsets = (0..blocks.div_ceil(BLOCKS_PER_UOP_ENTRY))
            .map(|i| uop.entry(i).filter(|e| e.compression == 0).map(|e| e.offset as usize))
            .collect();
        Self::new(Terrain::Uop(uop, offsets), staidx, statics, width, height)
    }

    pub fn open_mul(map: &Path, staidx: &Path, statics: &Path, width: u32, height: u32) -> Result<Self> {
        Self::new(Terrain::Mul(map_file(map)?), staidx, statics, width, height)
    }

    fn new(terrain: Terrain, staidx: &Path, statics: &Path, width: u32, height: u32) -> Result<Self> {
        if width % 8 != 0 || height % 8 != 0 {
            bail!("facet size {width}x{height} is not a multiple of 8");
        }
        Ok(Self { width, height, terrain, staidx: map_file(staidx)?, statics: map_file(statics)? })
    }

    pub fn blocks_x(&self) -> u32 {
        self.width / 8
    }

    pub fn blocks_y(&self) -> u32 {
        self.height / 8
    }

    fn block_index(&self, bx: u32, by: u32) -> Option<usize> {
        (bx < self.blocks_x() && by < self.blocks_y()).then(|| (bx * self.blocks_y() + by) as usize)
    }

    fn terrain_block(&self, block: usize) -> Option<&[u8]> {
        match &self.terrain {
            Terrain::Mul(m) => m.get(block * BLOCK_BYTES..(block + 1) * BLOCK_BYTES),
            Terrain::Uop(u, offsets) => {
                let start =
                    (*offsets.get(block / BLOCKS_PER_UOP_ENTRY)?)? + (block % BLOCKS_PER_UOP_ENTRY) * BLOCK_BYTES;
                u.bytes().get(start..start + BLOCK_BYTES)
            }
        }
    }

    /// Cells of block (bx, by), indexed `y * 8 + x`.
    pub fn cells(&self, bx: u32, by: u32) -> Option<[Cell; 64]> {
        let raw = self.terrain_block(self.block_index(bx, by)?)?;
        let mut cells = [Cell::default(); 64];
        for (i, c) in cells.iter_mut().enumerate() {
            let o = 4 + i * 3;
            *c = Cell { graphic: u16_at(raw, o), z: raw[o + 2] as i8 };
        }
        Some(cells)
    }

    pub fn statics(&self, bx: u32, by: u32) -> Vec<StaticEntry> {
        let Some(block) = self.block_index(bx, by) else { return Vec::new() };
        let Some(idx) = self.staidx.get(block * 12..block * 12 + 12) else { return Vec::new() };
        let pos = u32_at(idx, 0);
        let size = u32_at(idx, 4);
        if size == 0 || pos == u32::MAX {
            return Vec::new();
        }
        let count = (size as usize / 7).min(1024);
        let Some(raw) = self.statics.get(pos as usize..pos as usize + count * 7) else { return Vec::new() };
        raw.chunks_exact(7)
            .map(|s| StaticEntry { graphic: u16_at(s, 0), x: s[2], y: s[3], z: s[4] as i8, hue: u16_at(s, 5) })
            .filter(|s| s.graphic != 0 && s.graphic != u16::MAX && s.x < 8 && s.y < 8)
            .collect()
    }

    /// Terrain cell at a world tile.
    pub fn cell(&self, x: i32, y: i32) -> Option<Cell> {
        if x < 0 || y < 0 {
            return None;
        }
        let (x, y) = (x as u32, y as u32);
        let raw = self.terrain_block(self.block_index(x / 8, y / 8)?)?;
        let o = 4 + (((y % 8) * 8 + x % 8) * 3) as usize;
        Some(Cell { graphic: u16_at(raw, o), z: raw[o + 2] as i8 })
    }

    /// Terrain height at a world tile, 0 outside the facet.
    pub fn z(&self, x: i32, y: i32) -> i8 {
        self.cell(x, y).map_or(0, |c| c.z)
    }

    /// Map statics on one world tile.
    pub fn statics_on(&self, x: i32, y: i32) -> Vec<StaticEntry> {
        if x < 0 || y < 0 {
            return Vec::new();
        }
        let (bx, by) = (x.div_euclid(8) as u32, y.div_euclid(8) as u32);
        let lx = x.rem_euclid(8) as u8;
        let ly = y.rem_euclid(8) as u8;
        self.statics(bx, by).into_iter().filter(|s| s.x == lx && s.y == ly).collect()
    }
}
