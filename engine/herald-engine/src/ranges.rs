//! First-fit allocator of contiguous ranges inside a fixed-size GPU buffer, with coalescing frees.

pub struct RangeAlloc {
    capacity: u32,
    /// Free ranges (offset, len), sorted by offset and never adjacent.
    free: Vec<(u32, u32)>,
}

impl RangeAlloc {
    pub fn new(capacity: u32) -> Self {
        Self { capacity, free: vec![(0, capacity)] }
    }

    pub fn capacity(&self) -> u32 {
        self.capacity
    }

    pub fn free_total(&self) -> u32 {
        self.free.iter().map(|f| f.1).sum()
    }

    pub fn alloc(&mut self, len: u32) -> Option<u32> {
        if len == 0 {
            return Some(0);
        }
        let i = self.free.iter().position(|f| f.1 >= len)?;
        let (off, flen) = self.free[i];
        if flen == len {
            self.free.remove(i);
        } else {
            self.free[i] = (off + len, flen - len);
        }
        Some(off)
    }

    pub fn release(&mut self, off: u32, len: u32) {
        if len == 0 {
            return;
        }
        let i = self.free.partition_point(|f| f.0 < off);
        self.free.insert(i, (off, len));
        if i + 1 < self.free.len() && self.free[i].0 + self.free[i].1 == self.free[i + 1].0 {
            self.free[i].1 += self.free[i + 1].1;
            self.free.remove(i + 1);
        }
        if i > 0 && self.free[i - 1].0 + self.free[i - 1].1 == self.free[i].0 {
            self.free[i - 1].1 += self.free[i].1;
            self.free.remove(i);
        }
    }

    pub fn clear(&mut self) {
        self.free = vec![(0, self.capacity)];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alloc_release_coalesces() {
        let mut a = RangeAlloc::new(100);
        let x = a.alloc(10).unwrap();
        let y = a.alloc(20).unwrap();
        let z = a.alloc(30).unwrap();
        assert_eq!((x, y, z), (0, 10, 30));
        a.release(y, 20);
        a.release(x, 10);
        assert_eq!(a.alloc(30), Some(0));
        a.release(0, 30);
        a.release(z, 30);
        assert_eq!(a.free_total(), 100);
        assert_eq!(a.alloc(100), Some(0));
    }
}
