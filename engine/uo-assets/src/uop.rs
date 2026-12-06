use std::collections::HashMap;
use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result, bail};
use memmap2::Mmap;

use crate::bytes::Reader;

const MAGIC: u32 = 0x0050_594D; // "MYP\0"

#[derive(Clone, Copy, Debug)]
pub struct UopEntry {
    pub offset: u64,
    pub length: u32,
    pub decompressed: u32,
    pub compression: u16,
}

/// A UOP container: entries are looked up by the hash of their path inside the package.
pub struct Uop {
    map: Mmap,
    entries: HashMap<u64, UopEntry>,
    pattern: String,
}

impl Uop {
    /// `pattern` holds one `{}` replaced by the zero-padded 8-digit entry index,
    /// e.g. `build/artlegacymul/{}.tga`.
    pub fn open(path: &Path, pattern: &str) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let map = unsafe { Mmap::map(&file)? };
        let mut r = Reader::new(&map);
        if r.u32()? != MAGIC {
            bail!("{} is not a UOP file", path.display());
        }
        r.skip(8)?; // version, signature
        let mut next = r.i64()?;
        let mut entries = HashMap::new();
        while next != 0 {
            r.seek(next as usize)?;
            let count = r.i32()?;
            next = r.i64()?;
            for _ in 0..count {
                let offset = r.i64()?;
                let header = r.i32()?;
                let compressed = r.i32()?;
                let decompressed = r.i32()?;
                let hash = r.u64()?;
                r.skip(4)?; // crc
                let compression = r.i16()? as u16;
                if offset == 0 {
                    continue;
                }
                entries.insert(
                    hash,
                    UopEntry {
                        offset: (offset + header as i64) as u64,
                        length: compressed as u32,
                        decompressed: decompressed as u32,
                        compression,
                    },
                );
            }
        }
        Ok(Self { map, entries, pattern: pattern.to_string() })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn entry(&self, index: usize) -> Option<UopEntry> {
        let name = self.pattern.replace("{}", &format!("{index:08}"));
        self.entries.get(&hash(name.as_bytes())).copied()
    }

    /// Raw bytes of an uncompressed entry.
    pub fn data(&self, e: &UopEntry) -> Option<&[u8]> {
        if e.compression != 0 {
            return None;
        }
        let start = e.offset as usize;
        self.map.get(start..start + e.length as usize)
    }

  /// Decompressed entry bytes looked up by in-package path (e.g. animation bin files).
    pub fn has_path(&self, path: &str) -> bool {
        lookup_path(self, path).is_some()
    }

    pub fn read_path(&self, path: &str) -> Option<Vec<u8>> {
        let e = lookup_path(self, path)?;
        self.read_entry(e)
    }

    pub fn read_entry(&self, e: UopEntry) -> Option<Vec<u8>> {
        let start = e.offset as usize;
        let end = start + e.length as usize;
        let compressed = self.map.get(start..end)?;
        if e.compression == 0 {
            return Some(compressed.to_vec());
        }
        use std::io::Read;
        let mut out = vec![0u8; e.decompressed as usize];
        let mut dec = flate2::read::ZlibDecoder::new(compressed);
        dec.read_exact(&mut out).ok()?;
        Some(out)
    }

    pub fn bytes(&self) -> &[u8] {
        &self.map
    }
}

/// ClassicUO `UOFileUop.CreateHash` — little-endian words and shifts, not rotates.
pub fn hash_path(s: &str) -> u64 {
    let b = s.as_bytes();
    let shl = |v: u32, n: u32| v.wrapping_shl(n);
    let shr = |v: u32, n: u32| v.wrapping_shr(n);
    let mut num3 = (b.len() as u32).wrapping_add(0xDEAD_BEEF);
    let mut num = num3;
    let mut num2 = num3;
    let mut i = 0usize;
    while i + 12 < b.len() {
        num = num.wrapping_add(u32::from_le_bytes([b[i + 4], b[i + 5], b[i + 6], b[i + 7]]));
        num2 = num2.wrapping_add(u32::from_le_bytes([b[i + 8], b[i + 9], b[i + 10], b[i + 11]]));
        let mut num4 = u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]).wrapping_sub(num2);
        num4 = num4.wrapping_add(num3) ^ shr(num2, 28) ^ shl(num2, 4);
        num2 = num2.wrapping_add(num);
        num = num.wrapping_sub(num4) ^ shr(num4, 26) ^ shl(num4, 6);
        num4 = num4.wrapping_add(num2);
        num2 = num2.wrapping_sub(num) ^ shr(num, 24) ^ shl(num, 8);
        num = num.wrapping_add(num4);
        num3 = num4.wrapping_sub(num2) ^ shr(num2, 16) ^ shl(num2, 16);
        num2 = num2.wrapping_add(num);
        num = num.wrapping_sub(num3) ^ shr(num3, 13) ^ shl(num3, 19);
        num3 = num3.wrapping_add(num2);
        num2 = num2.wrapping_sub(num) ^ shr(num, 28) ^ shl(num, 4);
        num = num.wrapping_add(num3);
        i += 12;
    }
    let rest = b.len() - i;
    if rest == 0 {
        return (num2 as u64) << 32;
    }
    if rest >= 12 {
        num2 = num2.wrapping_add((b[i + 11] as u32) << 24);
    }
    if rest >= 11 {
        num2 = num2.wrapping_add((b[i + 10] as u32) << 16);
    }
    if rest >= 10 {
        num2 = num2.wrapping_add((b[i + 9] as u32) << 8);
    }
    if rest >= 9 {
        num2 = num2.wrapping_add(b[i + 8] as u32);
    }
    if rest >= 8 {
        num = num.wrapping_add((b[i + 7] as u32) << 24);
    }
    if rest >= 7 {
        num = num.wrapping_add((b[i + 6] as u32) << 16);
    }
    if rest >= 6 {
        num = num.wrapping_add((b[i + 5] as u32) << 8);
    }
    if rest >= 5 {
        num = num.wrapping_add(b[i + 4] as u32);
    }
    if rest >= 4 {
        num3 = num3.wrapping_add((b[i + 3] as u32) << 24);
    }
    if rest >= 3 {
        num3 = num3.wrapping_add((b[i + 2] as u32) << 16);
    }
    if rest >= 2 {
        num3 = num3.wrapping_add((b[i + 1] as u32) << 8);
    }
    if rest >= 1 {
        num3 = num3.wrapping_add(b[i] as u32);
    }
    num2 = (num2 ^ num).wrapping_sub(shr(num, 18) ^ shl(num, 14));
    let num5 = (num2 ^ num3).wrapping_sub(shr(num2, 21) ^ shl(num2, 11));
    num = (num ^ num5).wrapping_sub(shr(num5, 7) ^ shl(num5, 25));
    num2 = (num2 ^ num).wrapping_sub(shr(num, 16) ^ shl(num, 16));
    let num4 = (num2 ^ num5).wrapping_sub(shr(num2, 28) ^ shl(num2, 4));
    num = (num ^ num4).wrapping_sub(shr(num4, 18) ^ shl(num4, 14));
    let num6 = (num2 ^ num).wrapping_sub(shr(num, 8) ^ shl(num, 24));
    (num as u64) << 32 | num6 as u64
}

/// Lookup entry by path trying both hash algorithms (art vs animation UOPs differ in practice).
pub fn lookup_path(uop: &Uop, path: &str) -> Option<UopEntry> {
    uop.entries
        .get(&hash_path(path))
        .or_else(|| uop.entries.get(&hash(path.as_bytes())))
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    #[test]
    fn animation_uop_lookup() {
        let dir = crate::default_install_dir();
        let art = Uop::open(&dir.join("artLegacyMUL.uop"), "build/artlegacymul/{}.tga").unwrap();
        assert!(art.entry(10).is_some(), "art lookup3 broken");
        let art_path = "build/artlegacymul/00000010.tga";
        assert!(art.has_path(art_path), "CreateHash misses art paths");
        let u = Uop::open(&dir.join("AnimationFrame1.uop"), "").unwrap();
        assert!(u.has_path("build/animationlegacyframe/000130/00.bin"));
    }
}
/// Bob Jenkins' lookup3 `hashlittle2` (legacy; UOP paths use [`hash_path`]).
pub fn hash(s: &[u8]) -> u64 {
    let len = s.len();
    let init = (len as u32).wrapping_add(0xDEAD_BEEF);
    let (mut a, mut b, mut c) = (init, init, init);
    let word = |i: usize| -> u32 {
        (s[i] as u32) | (s[i + 1] as u32) << 8 | (s[i + 2] as u32) << 16 | (s[i + 3] as u32) << 24
    };
    let mut i = 0;
    while i + 12 < len {
        a = a.wrapping_add(word(i));
        b = b.wrapping_add(word(i + 4));
        c = c.wrapping_add(word(i + 8));
        a = a.wrapping_sub(c);
        a ^= c.rotate_left(4);
        c = c.wrapping_add(b);
        b = b.wrapping_sub(a);
        b ^= a.rotate_left(6);
        a = a.wrapping_add(c);
        c = c.wrapping_sub(b);
        c ^= b.rotate_left(8);
        b = b.wrapping_add(a);
        a = a.wrapping_sub(c);
        a ^= c.rotate_left(16);
        c = c.wrapping_add(b);
        b = b.wrapping_sub(a);
        b ^= a.rotate_left(19);
        a = a.wrapping_add(c);
        c = c.wrapping_sub(b);
        c ^= b.rotate_left(4);
        b = b.wrapping_add(a);
        i += 12;
    }
    let rest = len - i;
    if rest == 0 {
        return (c as u64) << 32;
    }
    let byte = |k: usize| s[i + k] as u32;
    if rest >= 12 {
        c = c.wrapping_add(byte(11) << 24);
    }
    if rest >= 11 {
        c = c.wrapping_add(byte(10) << 16);
    }
    if rest >= 10 {
        c = c.wrapping_add(byte(9) << 8);
    }
    if rest >= 9 {
        c = c.wrapping_add(byte(8));
    }
    if rest >= 8 {
        b = b.wrapping_add(byte(7) << 24);
    }
    if rest >= 7 {
        b = b.wrapping_add(byte(6) << 16);
    }
    if rest >= 6 {
        b = b.wrapping_add(byte(5) << 8);
    }
    if rest >= 5 {
        b = b.wrapping_add(byte(4));
    }
    if rest >= 4 {
        a = a.wrapping_add(byte(3) << 24);
    }
    if rest >= 3 {
        a = a.wrapping_add(byte(2) << 16);
    }
    if rest >= 2 {
        a = a.wrapping_add(byte(1) << 8);
    }
    a = a.wrapping_add(byte(0));
    c ^= b;
    c = c.wrapping_sub(b.rotate_left(14));
    a ^= c;
    a = a.wrapping_sub(c.rotate_left(11));
    b ^= a;
    b = b.wrapping_sub(a.rotate_left(25));
    c ^= b;
    c = c.wrapping_sub(b.rotate_left(16));
    a ^= c;
    a = a.wrapping_sub(c.rotate_left(4));
    b ^= a;
    b = b.wrapping_sub(a.rotate_left(14));
    c ^= b;
    c = c.wrapping_sub(b.rotate_left(24));
    (b as u64) << 32 | c as u64
}
