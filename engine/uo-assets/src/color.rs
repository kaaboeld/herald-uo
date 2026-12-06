const TABLE: [u8; 32] = [
    0, 8, 16, 24, 32, 41, 49, 57, 65, 74, 82, 90, 98, 106, 115, 123, 131, 139, 148, 156, 164, 172, 180, 189, 197, 205,
    213, 222, 230, 238, 246, 255,
];

/// UO 1555 colour to RGBA8 bytes (opaque).
#[inline]
pub fn rgba(c: u16) -> [u8; 4] {
    [TABLE[((c >> 10) & 0x1F) as usize], TABLE[((c >> 5) & 0x1F) as usize], TABLE[(c & 0x1F) as usize], 255]
}
