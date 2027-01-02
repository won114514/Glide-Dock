//! Reuse storage, never the previous image. One scratch texture per active
//! size is sufficient because the immediate context serializes all draws.

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_ENTRIES: usize = 24;

pub(super) fn allocation(width: u32, height: u32, levels: u32) -> [u32; 3] {
    // Small expanding lenses reuse a size class. The shader clamps to the
    // copied subrectangle. Mip generation must never see padding from the
    // previous draw, so multi-level textures always use the exact size.
    if levels == 1 {
        [width.next_multiple_of(32), height.next_multiple_of(32), 1]
    } else {
        [width, height, levels]
    }
}

fn bytes([mut width, mut height, levels]: [u32; 3]) -> usize {
    let mut total = 0;
    for _ in 0..levels {
        total += width as usize * height as usize * 4;
        width = (width / 2).max(1);
        height = (height / 2).max(1);
    }
    total
}

pub(super) struct Pool<T> {
    entries: Vec<([u32; 3], T)>,
    bytes: usize,
}

impl<T> Pool<T> {
    pub(super) fn new() -> Self {
        Self {
            entries: Vec::new(),
            bytes: 0,
        }
    }

    pub(super) fn take(&mut self, size: [u32; 3]) -> Option<T> {
        let index = self.entries.iter().rposition(|entry| entry.0 == size)?;
        self.bytes -= bytes(size);
        Some(self.entries.remove(index).1)
    }

    pub(super) fn put(&mut self, size: [u32; 3], value: T) {
        let cost = bytes(size);
        // An oversized transient panel should not flush the whole pool.
        if cost > MAX_BYTES {
            return;
        }
        while self.entries.len() >= MAX_ENTRIES || self.bytes + cost > MAX_BYTES {
            self.bytes -= bytes(self.entries.remove(0).0);
        }
        self.entries.push((size, value));
        self.bytes += cost;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_menu_and_expanding_lens_stop_allocating_after_warmup() {
        let mut pool = Pool::new();
        let mut allocations = 0;
        for frame in 0..100 {
            for size in [
                allocation(1131, 86, 5),
                allocation(321, 202, 4),
                allocation(42 + frame % 9, 42 + frame % 9, 1),
            ] {
                let value = pool.take(size).unwrap_or_else(|| {
                    allocations += 1;
                    size
                });
                assert_eq!(size, value);
                pool.put(size, value);
            }
        }
        assert_eq!(allocations, 3);
        assert_eq!(allocation(321, 202, 4), [321, 202, 4]);
    }

    #[test]
    fn mip_cost_and_lru_remain_bounded() {
        assert_eq!(bytes([5, 2, 3]), 4 * (10 + 2 + 1));
        let mut pool = Pool::new();
        for width in 1..=MAX_ENTRIES as u32 + 1 {
            pool.put([width, 1, 1], ());
        }
        assert!(pool.take([1, 1, 1]).is_none());
        assert_eq!(pool.entries.len(), MAX_ENTRIES);
        pool.put([2048, 2048, 1], ());
        assert_eq!(pool.entries.len(), 1);
        assert_eq!(pool.bytes, MAX_BYTES);
        pool.put([2048, 2048, 2], ());
        assert!(pool.take([2048, 2048, 1]).is_some());
        assert_eq!(pool.bytes, 0);
    }
}
