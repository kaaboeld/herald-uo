//! Readers for Ultima Online client data files (MUL and UOP).

pub mod anim;
pub mod art;
pub mod bytes;
pub mod color;
pub mod hues;
pub mod map;
pub mod mul;
pub mod texmaps;
pub mod tiledata;
pub mod uop;

use std::path::{Path, PathBuf};

use anyhow::Result;

pub use anim::{AnimFrame, Anims};
pub use art::{Art, Image};
pub use hues::Hues;
pub use map::{Cell, Facet, StaticEntry};
pub use texmaps::Texmaps;
pub use tiledata::{LandTile, StaticTile, TileData};

pub const FACET_SIZES: [(u32, u32); 6] =
    [(7168, 4096), (7168, 4096), (2304, 1600), (2560, 2048), (1448, 1448), (1280, 4096)];

/// Relative client folder shipped with this repo (Git LFS).
pub const BUNDLED_CLIENT: &str = "online/fc/Faerham Citadel";

/// Resolve the UO client directory for binaries and tests.
///
/// Order: `UO_DIR` → walk up from CWD for [`BUNDLED_CLIENT`] → `./online/fc/Faerham Citadel`.
pub fn default_install_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("UO_DIR") {
        let p = PathBuf::from(dir);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    let marker = |root: &Path| root.join(BUNDLED_CLIENT).join("tiledata.mul");
    let mut dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    for _ in 0..8 {
        if marker(&dir).is_file() {
            return dir.join(BUNDLED_CLIENT);
        }
        if !dir.pop() {
            break;
        }
    }
    PathBuf::from(BUNDLED_CLIENT)
}

/// A client installation directory.
pub struct Install {
    pub dir: PathBuf,
    pub art: Art,
    pub tiledata: TileData,
    pub hues: Hues,
    pub texmaps: Texmaps,
    pub anims: Anims,
}

impl Install {
    /// Open the default client (`UO_DIR` or bundled [`BUNDLED_CLIENT`]).
    pub fn open_default() -> Result<Self> {
        Self::open(default_install_dir())
    }

    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        let p = |name: &str| dir.join(name);
        let art = if p("artLegacyMUL.uop").exists() {
            Art::open_uop(&p("artLegacyMUL.uop"))?
        } else {
            Art::open_mul(&p("art.mul"), &p("artidx.mul"))?
        };
        let tiledata_path = p("tiledata.mul");
        let new_format = std::fs::metadata(&tiledata_path)?.len() >= 3_188_736;
        Ok(Self {
            art,
            tiledata: TileData::open(&tiledata_path, new_format)?,
            hues: Hues::open(&p("hues.mul"))?,
            texmaps: Texmaps::open(&p("texmaps.mul"), &p("texidx.mul"))?,
            anims: Anims::open(&dir)?,
            dir,
        })
    }

    /// `unlocked` selects the `x` variant (map0x, staidx0x...), used when the server unlocks Felucca areas.
    pub fn facet(&self, index: u32, unlocked: bool) -> Result<Facet> {
        let x = if unlocked { "x" } else { "" };
        let p = |name: String| {
            let with_x = self.dir.join(&name.replace("{x}", x));
            if with_x.exists() { with_x } else { self.dir.join(name.replace("{x}", "")) }
        };
        let (w, h) = FACET_SIZES.get(index as usize).copied().unwrap_or((7168, 4096));
        let staidx = p(format!("staidx{index}{{x}}.mul"));
        let statics = p(format!("statics{index}{{x}}.mul"));
        let uop = p(format!("map{index}{{x}}LegacyMUL.uop"));
        if uop.exists() {
            Facet::open_uop(&uop, index, &staidx, &statics, w, h)
        } else {
            Facet::open_mul(&p(format!("map{index}{{x}}.mul")), &staidx, &statics, w, h)
        }
    }
}
