use std::path::Path;

use anyhow::Result;

use crate::bytes::Reader;
use crate::mul::map_file;

pub mod flags {
    pub const BACKGROUND: u64 = 0x1;
    pub const TRANSPARENT: u64 = 0x4;
    pub const TRANSLUCENT: u64 = 0x8;
    pub const WALL: u64 = 0x10;
    pub const IMPASSABLE: u64 = 0x40;
    pub const WET: u64 = 0x80;
    pub const SURFACE: u64 = 0x200;
    pub const BRIDGE: u64 = 0x400;
    pub const WINDOW: u64 = 0x1000;
    pub const INTERNAL: u64 = 0x10000;
    pub const FOLIAGE: u64 = 0x20000;
    pub const PARTIAL_HUE: u64 = 0x40000;
    pub const LIGHT_SOURCE: u64 = 0x80_0000;
    pub const ANIMATION: u64 = 0x100_0000;
    pub const NO_DIAGONAL: u64 = 0x200_0000;
    pub const ROOF: u64 = 0x1000_0000;
    pub const DOOR: u64 = 0x2000_0000;
    pub const STAIR_BACK: u64 = 0x4000_0000;
    pub const STAIR_RIGHT: u64 = 0x8000_0000;
    pub const MULTI_MOVABLE: u64 = 0x100_0000_0000;
}

#[derive(Clone, Debug, Default)]
pub struct LandTile {
    pub flags: u64,
    pub tex_id: u16,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct StaticTile {
    pub flags: u64,
    pub weight: u8,
    pub layer: u8,
    pub anim_id: u16,
    pub hue: u16,
    pub light_index: u16,
    pub height: u8,
    pub name: String,
}

impl LandTile {
    pub fn is(&self, f: u64) -> bool {
        self.flags & f != 0
    }
}

impl StaticTile {
    pub fn is(&self, f: u64) -> bool {
        self.flags & f != 0
    }
}

pub struct TileData {
    pub land: Vec<LandTile>,
    pub statics: Vec<StaticTile>,
}

fn name(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).trim_end().to_string()
}

impl TileData {
    /// `new_format`: 64-bit flags, used by clients 7.0.9.0 and later.
    pub fn open(path: &Path, new_format: bool) -> Result<Self> {
        let raw = map_file(path)?;
        let fw = if new_format { 8 } else { 4 };
        let land_group = 4 + 32 * (fw + 2 + 20);
        let static_group = 4 + 32 * (fw + 13 + 20);
        let static_groups = raw.len().saturating_sub(512 * land_group) / static_group;
        let mut r = Reader::new(&raw);
        let flag = |r: &mut Reader| -> Result<u64> { Ok(if new_format { r.u64()? } else { r.u32()? as u64 }) };

        let mut land = Vec::with_capacity(512 * 32);
        for _ in 0..512 {
            r.skip(4)?;
            for _ in 0..32 {
                let flags = flag(&mut r)?;
                let tex_id = r.u16()?;
                let n = name(r.take(20)?);
                land.push(LandTile { flags, tex_id, name: n });
            }
        }
        let mut statics = Vec::with_capacity(static_groups * 32);
        for _ in 0..static_groups {
            r.skip(4)?;
            for _ in 0..32 {
                let flags = flag(&mut r)?;
                let weight = r.u8()?;
                let layer = r.u8()?;
                r.skip(4)?; // count
                let anim_id = r.u16()?;
                let hue = r.u16()?;
                let light_index = r.u16()?;
                let height = r.u8()?;
                let n = name(r.take(20)?);
                statics.push(StaticTile { flags, weight, layer, anim_id, hue, light_index, height, name: n });
            }
        }
        Ok(Self { land, statics })
    }
}
