//! Shelf packer over the layers of a 2D texture array. Packing happens on the CPU; new images are
//! queued as uploads for the renderer.

use uo_assets::Image;

pub const PAGE: u32 = 2048;
const PAD: u32 = 1;

#[derive(Clone, Copy, Debug)]
pub struct AtlasRect {
    pub layer: u32,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl AtlasRect {
    pub fn uv(&self) -> [f32; 4] {
        let p = PAGE as f32;
        [self.x as f32 / p, self.y as f32 / p, (self.x + self.w) as f32 / p, (self.y + self.h) as f32 / p]
    }
}

pub struct Upload {
    pub rect: AtlasRect,
    pub pixels: Vec<u8>,
    /// Relief map for the same rect in the relief atlas, if the art has one.
    pub relief: Option<Vec<u8>>,
}

struct Shelf {
    y: u32,
    height: u32,
    x: u32,
}

struct Layer {
    shelves: Vec<Shelf>,
    top: u32,
}

pub struct Atlas {
    max_layers: u32,
    layers: Vec<Layer>,
    pub pending: Vec<Upload>,
    /// Set once an insert failed for lack of space.
    pub full: bool,
}

impl Atlas {
    pub fn new(max_layers: u32) -> Self {
        Self { max_layers, layers: Vec::new(), pending: Vec::new(), full: false }
    }

    pub fn layers_used(&self) -> u32 {
        self.layers.len() as u32
    }

    pub fn max_layers(&self) -> u32 {
        self.max_layers
    }

    fn place(layer: &mut Layer, w: u32, h: u32) -> Option<(u32, u32)> {
        let (pw, ph) = (w + PAD, h + PAD);
        // Best-fitting existing shelf, so short sprites do not waste tall shelves.
        let best = layer
            .shelves
            .iter_mut()
            .filter(|s| s.height >= ph && s.height <= ph * 2 && s.x + pw <= PAGE)
            .min_by_key(|s| s.height);
        if let Some(s) = best {
            let x = s.x;
            s.x += pw;
            return Some((x, s.y));
        }
        if layer.top + ph > PAGE || pw > PAGE {
            return None;
        }
        let y = layer.top;
        layer.top += ph;
        layer.shelves.push(Shelf { y, height: ph, x: pw });
        Some((0, y))
    }

    /// Packs `img` and queues its upload; `None` when every layer is full.
    pub fn insert(&mut self, img: Image, relief: Option<Vec<u8>>) -> Option<AtlasRect> {
        let (w, h) = (img.width, img.height);
        let mut found = None;
        for (i, layer) in self.layers.iter_mut().enumerate() {
            if let Some(p) = Self::place(layer, w, h) {
                found = Some((i as u32, p));
                break;
            }
        }
        if found.is_none() && (self.layers.len() as u32) < self.max_layers {
            let mut layer = Layer { shelves: Vec::new(), top: 0 };
            let p = Self::place(&mut layer, w, h)?;
            self.layers.push(layer);
            found = Some((self.layers.len() as u32 - 1, p));
        }
        let Some((layer, (x, y))) = found else {
            self.full = true;
            return None;
        };
        let rect = AtlasRect { layer, x, y, w, h };
        self.pending.push(Upload { rect, pixels: img.pixels, relief });
        Some(rect)
    }
}
