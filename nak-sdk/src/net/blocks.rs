//! Receive-buffer allocator over 57 size classes from 1 KiB to 16 MiB. Free blocks in each class form a singly linked
//! list through their first 4 bytes, with [`Bins`] storing one head offset per class.

use nak_abi::wire::MAX_SQE_RECV_BYTES;

pub(super) const CLASS_COUNT: usize = 57;
const MIN_CLASS_SHIFT: u32 = 10;
const BLOCK_ALIGN: u32 = 16;
const LOOKAHEAD_CLASSES: usize = 2;

/// Per-class intrusive freelist heads (`0` marks an empty class).
pub(super) struct Bins {
    heads: [u32; CLASS_COUNT],
}

impl Bins {
    pub(super) const fn new() -> Self {
        Self {
            heads: [0; CLASS_COUNT],
        }
    }

    /// Pops a free block from `class` or the next two classes above it, falling back to allocating a fresh block of
    /// `class` from `links`. Returns the block's guest address and actual size class.
    #[expect(
        clippy::indexing_slicing,
        reason = "taken lies in class..=last and last is below CLASS_COUNT"
    )]
    pub(super) fn take(&mut self, links: &mut impl Links, class: usize) -> Option<(u32, usize)> {
        let last = (class + LOOKAHEAD_CLASSES).min(CLASS_COUNT - 1);
        if let Some(taken) = (class..=last).find(|&taken| self.heads[taken] != 0) {
            let block = self.heads[taken];
            self.heads[taken] = links.read_next(block);
            return Some((block, taken));
        }
        let block = links.allocate(calculate_class_size(class), BLOCK_ALIGN)?;
        Some((block, class))
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "class is the class take returned for block, below CLASS_COUNT"
    )]
    pub(super) fn free(&mut self, links: &mut impl Links, block: u32, class: usize) {
        links.write_next(block, self.heads[class]);
        self.heads[class] = block;
    }
}

/// Backing memory and intrusive link access for [`Bins`] (guest heap in production, `HashMap` in host unit tests).
pub(super) trait Links {
    fn read_next(&self, block: u32) -> u32;
    fn write_next(&mut self, block: u32, next: u32);
    fn allocate(&mut self, size: u32, align: u32) -> Option<u32>;
}

/// Byte capacity of `class` (`1`, `1.25`, `1.5`, or `1.75` times a power of two).
pub(super) const fn calculate_class_size(class: usize) -> u32 {
    let shift = MIN_CLASS_SHIFT + class as u32 / 4;
    ((1 << shift) / 4) * (4 + class as u32 % 4)
}

/// Returns `true` when `block_class` satisfies `class` within the two-class lookahead window of [`Bins::take`].
pub(super) const fn fits_class(block_class: usize, class: usize) -> bool {
    block_class >= class && block_class <= class + LOOKAHEAD_CLASSES
}

/// Smallest size class holding at least `len` bytes, or `None` when `len` exceeds `MAX_SQE_RECV_BYTES`.
pub(super) const fn find_class(len: u32) -> Option<usize> {
    if len > MAX_SQE_RECV_BYTES {
        return None;
    }
    if len <= 1 << MIN_CLASS_SHIFT {
        return Some(0);
    }
    let shift = 31 - (len - 1).leading_zeros();
    let base = 1 << shift;
    let quarter = ((len - base) * 4).div_ceil(base);
    Some(((shift - MIN_CLASS_SHIFT) * 4 + quarter) as usize)
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::collections::HashMap;
    use std::vec::Vec;

    use super::*;

    const KIB: u32 = 1024;
    const MIB: u32 = 1024 * KIB;

    #[derive(Default)]
    struct MapLinks {
        next: HashMap<u32, u32>,
        high: u32,
    }

    impl Links for MapLinks {
        fn read_next(&self, block: u32) -> u32 {
            self.next[&block]
        }

        fn write_next(&mut self, block: u32, next: u32) {
            self.next.insert(block, next);
        }

        fn allocate(&mut self, size: u32, align: u32) -> Option<u32> {
            let start = (self.high + align).next_multiple_of(align);
            self.high = start + size;
            Some(start)
        }
    }

    // Catches rounding a size down, wasting more than a quarter past 1 KiB, or missing power-of-two boundaries
    #[test]
    fn a_size_takes_the_smallest_class_that_holds_it() {
        assert_eq!(calculate_class_size(0), KIB);
        assert_eq!(calculate_class_size(CLASS_COUNT - 1), 16 * MIB);
        assert_eq!(find_class(1), Some(0));
        assert_eq!(find_class(KIB), Some(0));
        assert_eq!(find_class(KIB + 1), Some(1));
        assert_eq!(find_class(2 * KIB), Some(4));
        assert_eq!(find_class(2 * KIB + 1), Some(5));
        assert_eq!(calculate_class_size(find_class(9 * MIB).unwrap()), 10 * MIB);
        assert_eq!(find_class(16 * MIB), Some(CLASS_COUNT - 1));
        assert_eq!(find_class(16 * MIB + 1), None);
        for len in (1..=16 * MIB).step_by(4093) {
            let size = calculate_class_size(find_class(len).unwrap());
            assert!(size >= len && (len <= KIB || size - len <= size / 4), "{len}");
        }
    }

    // Catches handing out a block twice, exceeding the two-class lookahead, or growing the heap while fitting blocks wait
    #[test]
    fn a_replay_of_requests_reuses_freed_blocks_and_stops_growing_the_heap() {
        let mut bins = Bins::new();
        let mut links = MapLinks::default();
        let sizes = [32 * KIB, 40 * KIB, 48 * KIB, 64 * KIB, 300 * KIB, 9 * MIB];
        let run_page = |bins: &mut Bins, links: &mut MapLinks| {
            let taken: Vec<(u32, usize)> = (sizes.iter())
                .map(|&len| bins.take(links, find_class(len).unwrap()).unwrap())
                .collect();
            let mut addresses: Vec<u32> = taken.iter().map(|&(block, _)| block).collect();
            addresses.sort_unstable();
            addresses.dedup();
            assert_eq!(addresses.len(), sizes.len());
            for (len, &(_, class)) in sizes.iter().zip(&taken) {
                let wanted = find_class(*len).unwrap();
                assert!(class >= wanted && class <= wanted + LOOKAHEAD_CLASSES);
            }
            for (block, class) in taken {
                bins.free(links, block, class);
            }
            links.high
        };
        let first = run_page(&mut bins, &mut links);
        for _ in 0..10 {
            assert_eq!(run_page(&mut bins, &mut links), first);
        }
    }
}
