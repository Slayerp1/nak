#![forbid(unsafe_code)]

use nak_abi::MAX_ATLAS_SIZE;

const ATLAS_WORD_BYTES: usize = 4;

pub struct Atlas<'a> {
    dynamic: &'a mut [u8],
    dynamic_base: u32,
    cursor: u32,
}

impl<'a> Atlas<'a> {
    pub fn new(dynamic: &'a mut [u8], dynamic_base: u32) -> Self {
        assert!(
            (dynamic_base as usize).is_multiple_of(ATLAS_WORD_BYTES),
            "the dynamic slot starts on an atlas word"
        );
        assert!(
            u64::from(dynamic_base) + dynamic.len() as u64 <= u64::from(MAX_ATLAS_SIZE),
            "the dynamic slot ends inside MAX_ATLAS_SIZE"
        );
        Self {
            dynamic,
            dynamic_base,
            cursor: 0,
        }
    }

    pub fn get_used_bytes(&self) -> usize {
        self.cursor as usize
    }

    pub fn alloc_rgba_aligned(&mut self, rgba_bytes: &[u8]) -> Option<u32> {
        let start = (self.cursor as usize).next_multiple_of(ATLAS_WORD_BYTES);
        let end = start + rgba_bytes.len();
        self.dynamic
            .get_mut(start..end)?
            .copy_from_slice(rgba_bytes);
        self.cursor = end as u32;
        Some(self.dynamic_base + start as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glyphs::GLYPH_PAGES_BYTES;

    #[test]
    fn rgba_allocations_land_word_aligned_in_the_dynamic_slot_and_fail_past_it() {
        let base = GLYPH_PAGES_BYTES as u32;
        assert_eq!(Atlas::new(&mut [], base).alloc_rgba_aligned(&[0; 4]), None);
        let mut dynamic = [0u8; 64];
        let mut atlas = Atlas::new(&mut dynamic, base);
        assert_eq!(atlas.alloc_rgba_aligned(&[1; 5]), Some(base));
        assert_eq!(atlas.alloc_rgba_aligned(&[2; 5]), Some(base + 8));
        assert_eq!(atlas.alloc_rgba_aligned(&[3; 60]), None);
        assert_eq!(dynamic[..13], [1, 1, 1, 1, 1, 0, 0, 0, 2, 2, 2, 2, 2]);
        let mut edge = [0u8; 8];
        let mut atlas = Atlas::new(&mut edge, MAX_ATLAS_SIZE - 8);
        assert_eq!(atlas.alloc_rgba_aligned(&[0; 4]), Some(MAX_ATLAS_SIZE - 8));
        assert_eq!(atlas.alloc_rgba_aligned(&[0; 4]), Some(MAX_ATLAS_SIZE - 4));
        assert_eq!(atlas.alloc_rgba_aligned(&[0; 4]), None);
    }

    #[test]
    #[should_panic(expected = "the dynamic slot ends inside MAX_ATLAS_SIZE")]
    fn a_slot_past_max_atlas_size_is_rejected_at_construction() {
        Atlas::new(&mut [0u8; 8], MAX_ATLAS_SIZE - 4);
    }
}
