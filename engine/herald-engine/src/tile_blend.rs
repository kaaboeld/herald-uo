//! Sector joining via Voronoi nearest-seed ownership over a **5×5** neighbourhood.
//!
//! Each land cell is a seed. GPU soft-mins own vs foreign distances, domain-warps the field,
//! and Bézier-eases the frontier so sector lips flow across tiles — not along diamond stairs.
//!
//! CPU packs `seam` (foreign sample) + `seam_mask` (25 bits, row-major dy∈[-2,2], dx∈[-2,2]).

use uo_assets::{Facet, Install};

use crate::sprites::{is_floor_name, is_grass_name, is_road_name, is_rock_name, is_water_land};

/// Land sector for Voronoi ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sector {
    Grass,
    /// Grass-named land on a frontal cliff: drawn with its own texmap (no procedural blades),
    /// so it must seam against plain grass instead of sharing its zone.
    Cliff,
    Paved,
    Rock,
    Water,
    Other,
}


impl Sector {
    pub fn of_land(land: &uo_assets::tiledata::LandTile) -> Self {
        if is_water_land(land) {
            Sector::Water
        } else if is_grass_name(&land.name) {
            Sector::Grass
        } else if is_road_name(&land.name) || is_floor_name(&land.name) {
            Sector::Paved
        } else if is_rock_name(&land.name) {
            Sector::Rock
        } else {
            Sector::Other
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Cover {
    pub graphic: u16,
    pub tex_id: u16,
    pub sector: Sector,
    /// Hash of the tiledata land name: texmap variants of one material ("dirt" has dozens of
    /// tex ids) share it, so they form one zone instead of a patchwork of per-tile seams.
    pub material: u32,
}

fn material_of(name: &str) -> u32 {
    name.trim()
        .bytes()
        .fold(0x811c_9dc5u32, |h, b| (h ^ b.to_ascii_lowercase() as u32).wrapping_mul(0x0100_0193))
}

impl Cover {
    pub fn at(install: &Install, facet: &Facet, x: i32, y: i32) -> Option<Self> {
        let cell = facet.cell(x, y)?;
        if cell.graphic <= 2 {
            return None;
        }
        let land = install.tiledata.land.get(cell.graphic as usize)?;
        let mut sector = Sector::of_land(land);
        if sector == Sector::Grass && crate::scene::frontal_top(facet, x, y) {
            sector = Sector::Cliff;
        }
        Some(Self {
            graphic: cell.graphic,
            tex_id: land.tex_id,
            sector,
            material: material_of(&land.name),
        })
    }

    pub fn same_zone(self, other: Self) -> bool {
        if self.sector != other.sector {
            return false;
        }
        match self.sector {
            Sector::Grass | Sector::Cliff | Sector::Rock | Sector::Water => true,
            Sector::Paved | Sector::Other => self.material == other.material,
        }
    }
}

/// 5×5 neighbourhood around (x, y). Index = (dy+2)*5 + (dx+2); center = 12.
#[derive(Clone, Debug)]
pub struct Neighbors {
    pub center: Cover,
    pub cells: [Cover; 25],
}

fn cell_index(dx: i32, dy: i32) -> usize {
    ((dy + 2) * 5 + (dx + 2)) as usize
}

impl Neighbors {
    pub fn lookup(install: &Install, facet: &Facet, x: i32, y: i32) -> Option<Self> {
        let center = Cover::at(install, facet, x, y)?;
        let mut cells = [center; 25];
        for dy in -2..=2 {
            for dx in -2..=2 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                if let Some(c) = Cover::at(install, facet, x + dx, y + dy) {
                    cells[cell_index(dx, dy)] = c;
                }
            }
        }
        Some(Self { center, cells })
    }

    fn at(&self, dx: i32, dy: i32) -> Cover {
        self.cells[cell_index(dx, dy)]
    }

    /// Diamond corners: top, right, left, bottom.
    pub fn corner_covers(&self) -> [Cover; 4] {
        let c = self.center;
        let pick = |covers: &[Cover]| {
            for &n in covers {
                if !c.same_zone(n) {
                    return n;
                }
            }
            c
        };
        [
            pick(&[self.at(0, -1), self.at(-1, -1), self.at(1, -1)]),
            pick(&[self.at(1, 0), self.at(1, -1), self.at(1, 1)]),
            pick(&[self.at(-1, 0), self.at(-1, -1), self.at(-1, 1)]),
            pick(&[self.at(0, 1), self.at(1, 1), self.at(-1, 1)]),
        ]
    }

    /// Bit i set ⇒ cells[i] is foreign. Bit 12 (center) always clear.
    pub fn foreign_mask(&self) -> u32 {
        let mut m = 0u32;
        for (i, &cov) in self.cells.iter().enumerate() {
            if i == 12 {
                continue;
            }
            if !self.center.same_zone(cov) {
                m |= 1 << i;
            }
        }
        m
    }

    /// Bits of the cells in `target`'s zone. Each zone gets its own mask so the GPU can weigh
    /// own / first / second zone by kernel fraction; neighbours then agree on every weight.
    pub fn mask_toward(&self, target: Cover) -> u32 {
        let mut m = 0u32;
        for (i, &cov) in self.cells.iter().enumerate() {
            if i != 12 && target.same_zone(cov) && !self.center.same_zone(cov) {
                m |= 1 << i;
            }
        }
        m
    }

    /// Prefer cross-sector fringe sample (grass↔paved), scanning the full 5×5.
    pub fn preferred_foreign(&self) -> Option<Cover> {
        self.best_foreign(None)
    }

    /// Best foreign zone other than `first`'s, for three-zone junctions.
    pub fn second_foreign(&self, first: Cover) -> Option<Cover> {
        self.best_foreign(Some(first))
    }

    fn best_foreign(&self, skip: Option<Cover>) -> Option<Cover> {
        let mut best: Option<(u8, Cover)> = None;
        for (i, &c) in self.cells.iter().enumerate() {
            if i == 12 || self.center.same_zone(c) || skip.is_some_and(|s| s.same_zone(c)) {
                continue;
            }
            let score = match self.center.sector {
                Sector::Grass => match c.sector {
                    // Cliff crest before water — water seams are stripped on land, so preferring
                    // water wasted the primary foreign slot and left a hard grass|rock stair.
                    Sector::Cliff => 0,
                    Sector::Rock => 1,
                    Sector::Paved => 2,
                    Sector::Water => 3,
                    Sector::Other => 3,
                    Sector::Grass => 4,
                },
                Sector::Cliff => match c.sector {
                    // Grass crest first — bezier lip on the top of the face (water seams are stripped).
                    Sector::Grass => 0,
                    Sector::Rock => 1,
                    Sector::Paved => 2,
                    Sector::Other => 3,
                    Sector::Water => 4,
                    Sector::Cliff => 4,
                },
                Sector::Paved => match c.sector {
                    Sector::Grass | Sector::Cliff => 0,
                    Sector::Water => 1,
                    Sector::Rock => 2,
                    Sector::Other => 3,
                    Sector::Paved => 4,
                },
                Sector::Rock => match c.sector {
                    Sector::Paved => 0,
                    Sector::Grass | Sector::Cliff => 1,
                    Sector::Water => 2,
                    Sector::Other => 3,
                    Sector::Rock => 4,
                },
                _ => match c.sector {
                    Sector::Grass | Sector::Cliff => 0,
                    Sector::Paved => 1,
                    Sector::Rock => 2,
                    Sector::Water => 3,
                    Sector::Other => 4,
                },
            };
            // Prefer nearer ring (ortho/diag before ring-2).
            let dx = (i % 5) as i32 - 2;
            let dy = (i / 5) as i32 - 2;
            let ring = dx.abs().max(dy.abs()) as u8;
            let score = score + ring * 5;
            match best {
                None => best = Some((score, c)),
                Some((s, _)) if score < s => best = Some((score, c)),
                _ => {}
            }
        }
        best.map(|(_, c)| c)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct EdgeBlend {
    pub corners: [f32; 4],
}

impl EdgeBlend {
    pub fn from_neighbors(n: &Neighbors) -> Self {
        let corners = n.corner_covers().map(|cov| {
            if !n.center.same_zone(cov) {
                1.0
            } else {
                0.0
            }
        });
        Self { corners }
    }

    pub fn any(&self) -> bool {
        self.corners.iter().any(|&w| w > 0.0)
    }

    pub fn max_with(self, other: [f32; 4]) -> [f32; 4] {
        [
            self.corners[0].max(other[0]),
            self.corners[1].max(other[1]),
            self.corners[2].max(other[2]),
            self.corners[3].max(other[3]),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_center_clear() {
        let g = Cover { graphic: 1, tex_id: 1, sector: Sector::Grass, material: material_of("grass") };
        let r = Cover { graphic: 2, tex_id: 2, sector: Sector::Paved, material: material_of("dirt") };
        let mut cells = [g; 25];
        cells[cell_index(1, 0)] = r; // east
        let n = Neighbors { center: g, cells };
        let m = n.foreign_mask();
        assert_eq!(m & (1 << 12), 0);
        assert_ne!(m & (1 << cell_index(1, 0)), 0);
    }

    #[test]
    fn paved_prefers_grass() {
        let dirt = Cover { graphic: 1, tex_id: 10, sector: Sector::Paved, material: material_of("dirt") };
        let grass = Cover { graphic: 2, tex_id: 20, sector: Sector::Grass, material: material_of("grass") };
        let cobble = Cover { graphic: 3, tex_id: 11, sector: Sector::Paved, material: material_of("cobblestones") };
        let mut cells = [dirt; 25];
        cells[cell_index(0, -1)] = cobble;
        cells[cell_index(1, 0)] = grass;
        let n = Neighbors { center: dirt, cells };
        assert_eq!(n.preferred_foreign().map(|c| c.sector), Some(Sector::Grass));
    }

    #[test]
    fn texmap_variants_share_zone() {
        let a = Cover { graphic: 1, tex_id: 1022, sector: Sector::Paved, material: material_of("dirt") };
        let b = Cover { graphic: 2, tex_id: 1027, sector: Sector::Paved, material: material_of("Dirt ") };
        let c = Cover { graphic: 3, tex_id: 1030, sector: Sector::Paved, material: material_of("wooden floor") };
        assert!(a.same_zone(b));
        assert!(!a.same_zone(c));
    }

    #[test]
    fn grass_strip_between_dirt_and_sand_gets_both_zones() {
        let grass = Cover { graphic: 1, tex_id: 1, sector: Sector::Grass, material: material_of("grass") };
        let dirt = Cover { graphic: 2, tex_id: 20, sector: Sector::Paved, material: material_of("dirt") };
        let sand = Cover { graphic: 3, tex_id: 30, sector: Sector::Paved, material: material_of("sand") };
        let mut cells = [grass; 25];
        for dy in -2..=2 {
            cells[cell_index(-1, dy)] = dirt;
            cells[cell_index(-2, dy)] = dirt;
            cells[cell_index(1, dy)] = sand;
            cells[cell_index(2, dy)] = sand;
        }
        let n = Neighbors { center: grass, cells };
        let a = n.preferred_foreign().unwrap();
        let b = n.second_foreign(a).unwrap();
        assert!(!a.same_zone(b));
        let (ma, mb) = (n.mask_toward(a), n.mask_toward(b));
        assert_eq!(ma & mb, 0);
        assert_eq!((ma | mb).count_ones(), 20);
    }

    #[test]
    fn mask_toward_skips_third_zone() {
        let dirt = Cover { graphic: 1, tex_id: 10, sector: Sector::Paved, material: material_of("dirt") };
        let grass = Cover { graphic: 2, tex_id: 20, sector: Sector::Grass, material: material_of("grass") };
        let cobble = Cover { graphic: 3, tex_id: 11, sector: Sector::Paved, material: material_of("cobblestones") };
        let mut cells = [dirt; 25];
        cells[cell_index(0, -1)] = cobble;
        cells[cell_index(1, 0)] = grass;
        let n = Neighbors { center: dirt, cells };
        let m = n.mask_toward(grass);
        assert_ne!(m & (1 << cell_index(1, 0)), 0);
        assert_eq!(m & (1 << cell_index(0, -1)), 0);
    }
}
