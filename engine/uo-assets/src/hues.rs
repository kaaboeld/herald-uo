use std::path::Path;

use anyhow::Result;

use crate::bytes::Reader;
use crate::mul::map_file;

/// hues.mul: groups of 8 hues, each a 32-entry colour ramp.
pub struct Hues {
    pub ramps: Vec<[u16; 32]>,
}

impl Hues {
    pub fn open(path: &Path) -> Result<Self> {
        let raw = map_file(path)?;
        const GROUP: usize = 4 + 8 * (32 * 2 + 4 + 20);
        let mut r = Reader::new(&raw);
        let mut ramps = Vec::with_capacity(raw.len() / GROUP * 8);
        for _ in 0..raw.len() / GROUP {
            r.skip(4)?;
            for _ in 0..8 {
                let mut ramp = [0u16; 32];
                for c in ramp.iter_mut() {
                    *c = r.u16()?;
                }
                r.skip(4 + 20)?;
                ramps.push(ramp);
            }
        }
        Ok(Self { ramps })
    }
}
