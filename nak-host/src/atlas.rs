#![forbid(unsafe_code)]

use std::cmp::Reverse;

use crate::layout::{FontAtlas, GlyphMetrics, LayoutError};
use nak_abi::{FONT_SIZES, ICON_CLOSE, ICON_COUNT, MAX_ATLAS_SIZE};

const PHASE_COUNT: usize = 4;
const ATLAS_WORD_BYTES: usize = 4;
const ASCII_FIRST: u32 = 0x20;
const ASCII_LAST: u32 = 0x7E;
const GREEK_FIRST: u32 = 0x370;
const GREEK_LAST: u32 = 0x3FF;
const ICON_FIRST: u32 = ICON_CLOSE as u32;
const ICON_LAST: u32 = ICON_FIRST + ICON_COUNT - 1;
const SLOT_NOTDEF: usize = 0;
const SLOT_ASCII: usize = 1;
const SLOT_GREEK: usize = SLOT_ASCII + (ASCII_LAST - ASCII_FIRST + 1) as usize;
const SLOT_ICON: usize = SLOT_GREEK + (GREEK_LAST - GREEK_FIRST + 1) as usize;
const SLOT_COUNT: usize = SLOT_ICON + ICON_COUNT as usize;

include!(concat!(env!("OUT_DIR"), "/atlas_table.rs"));
const _: () = assert!(GLYPHS.len() == FONT_SIZES.len() * SLOT_COUNT * PHASE_COUNT);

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
            dynamic_base as usize >= PIXELS.len(),
            "the dynamic slot starts after the baked glyphs"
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

    pub fn new_empty() -> Atlas<'static> {
        Atlas::new(&mut [], PIXELS.len() as u32)
    }

    pub fn mark(&self) -> u32 {
        self.cursor
    }

    pub fn rewind(&mut self, mark: u32) {
        self.cursor = mark;
    }
}

impl FontAtlas for Atlas<'_> {
    fn glyph_metrics(&self, ch: char, font_size: u16, subpixel_phase: u8) -> GlyphMetrics {
        let entry_index = (snap_size_index(font_size) * SLOT_COUNT + calculate_slot(ch))
            * PHASE_COUNT
            + usize::from(subpixel_phase) % PHASE_COUNT;
        GLYPHS[entry_index]
    }

    fn line_height(&self, font_size: u16) -> i32 {
        let [_, line_height] = LINE_METRICS[snap_size_index(font_size)];
        line_height
    }

    fn ascent(&self, font_size: u16) -> i32 {
        let [ascent, _] = LINE_METRICS[snap_size_index(font_size)];
        ascent
    }

    fn alloc_rgba_aligned(&mut self, rgba_bytes: &[u8]) -> Result<u32, LayoutError> {
        let start = (self.cursor as usize).next_multiple_of(ATLAS_WORD_BYTES);
        let end = start + rgba_bytes.len();
        if end > self.dynamic.len() {
            return Err(LayoutError::AtlasOverflow {
                requested_bytes: rgba_bytes.len() as u32,
            });
        }
        self.dynamic[start..end].copy_from_slice(rgba_bytes);
        self.cursor = end as u32;
        Ok(self.dynamic_base + start as u32)
    }
}

fn snap_size_index(font_size: u16) -> usize {
    (0..FONT_SIZES.len())
        .min_by_key(|&index| {
            let size = FONT_SIZES[index];
            (font_size.abs_diff(size), Reverse(size))
        })
        .unwrap_or_default()
}

fn calculate_slot(ch: char) -> usize {
    let codepoint = u32::from(ch);
    match codepoint {
        ASCII_FIRST..=ASCII_LAST => SLOT_ASCII + (codepoint - ASCII_FIRST) as usize,
        GREEK_FIRST..=GREEK_LAST => SLOT_GREEK + (codepoint - GREEK_FIRST) as usize,
        ICON_FIRST..=ICON_LAST => SLOT_ICON + (codepoint - ICON_FIRST) as usize,
        _ => SLOT_NOTDEF,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nak_abi::{ICON_DEVTOOLS, ICON_MENU, ICON_RELOAD, ICON_SPLIT, ICON_WARNING};

    fn get_entry(size_index: usize, slot: usize, phase: usize) -> GlyphMetrics {
        GLYPHS[(size_index * SLOT_COUNT + slot) * PHASE_COUNT + phase]
    }

    fn read_bitmap(metrics: GlyphMetrics) -> &'static [u8] {
        let start = metrics.atlas_offset as usize;
        &PIXELS[start..start + usize::from(metrics.width) * usize::from(metrics.height)]
    }

    fn calculate_coverage(metrics: GlyphMetrics) -> u32 {
        read_bitmap(metrics)
            .iter()
            .map(|&coverage| u32::from(coverage))
            .sum()
    }

    fn calculate_ink_centroid_x(metrics: GlyphMetrics) -> f64 {
        let width = usize::from(metrics.width);
        let weighted_columns: f64 = read_bitmap(metrics)
            .iter()
            .enumerate()
            .map(|(index, &coverage)| f64::from(coverage) * ((index % width) as f64 + 0.5))
            .sum();
        f64::from(metrics.bearing_x) + weighted_columns / f64::from(calculate_coverage(metrics))
    }

    #[test]
    fn every_baked_bitmap_lies_inside_the_pixels_and_has_ink_on_all_four_edges() {
        for &metrics in &GLYPHS {
            let end = metrics.atlas_offset as usize
                + usize::from(metrics.width) * usize::from(metrics.height);
            assert!(
                end <= PIXELS.len(),
                "{metrics:?} reads past the baked pixels"
            );
            if metrics.width == 0 || metrics.height == 0 {
                continue;
            }
            let width = usize::from(metrics.width);
            let rows: Vec<&[u8]> = read_bitmap(metrics).chunks_exact(width).collect();
            let has_ink = |row: &&[u8]| row.iter().any(|&coverage| coverage != 0);
            assert!(
                has_ink(&rows[0]) && has_ink(&rows[rows.len() - 1]),
                "{metrics:?} has an empty first or last row"
            );
            assert!(
                rows.iter().any(|row| row[0] != 0) && rows.iter().any(|row| row[width - 1] != 0),
                "{metrics:?} has an empty first or last column"
            );
        }
    }

    #[test]
    fn the_four_phases_of_a_slot_share_one_advance_and_the_space_bakes_no_bitmap() {
        for phases in GLYPHS.as_chunks::<PHASE_COUNT>().0 {
            assert!(
                phases
                    .iter()
                    .all(|metrics| metrics.advance_26_6 == phases[0].advance_26_6),
                "{phases:?} differ in advance"
            );
        }
        let atlas = Atlas::new_empty();
        for font_size in FONT_SIZES {
            for phase in 0..PHASE_COUNT as u8 {
                let space = atlas.glyph_metrics(' ', font_size, phase);
                assert!(
                    space.width == 0 && space.height == 0 && space.advance_26_6 > 0,
                    "the space at {font_size} px phase {phase} is {space:?}"
                );
            }
        }
    }

    #[test]
    fn codepoints_outside_the_charset_and_holes_in_the_greek_block_render_the_notdef_tofu() {
        let atlas = Atlas::new_empty();
        for (size_index, font_size) in FONT_SIZES.into_iter().enumerate() {
            for phase in 0..PHASE_COUNT {
                let notdef = get_entry(size_index, SLOT_NOTDEF, phase);
                assert!(notdef.width > 0 && notdef.height > 0, "{notdef:?}");
                for ch in ['€', '\u{0378}'] {
                    assert_eq!(
                        atlas.glyph_metrics(ch, font_size, phase as u8),
                        notdef,
                        "{ch:?} at {font_size} px phase {phase}"
                    );
                }
            }
        }
    }

    #[test]
    fn font_sizes_off_the_ladder_snap_to_the_nearest_baked_size_with_ties_going_up() {
        let snapped =
            [1, 13, 17, 18, u16::MAX].map(|font_size| FONT_SIZES[snap_size_index(font_size)]);
        assert_eq!(snapped, [12, 14, 16, 20, 24]);
    }

    #[test]
    fn ascent_and_line_height_at_16_px_round_the_font_line_metrics() {
        let atlas = Atlas::new_empty();
        assert_eq!((atlas.ascent(16), atlas.line_height(16)), (16, 19));
    }

    #[test]
    fn phase_3_of_h_moves_its_ink_three_quarters_of_a_pixel_right_and_keeps_its_coverage() {
        let atlas = Atlas::new_empty();
        let phase_0 = atlas.glyph_metrics('H', 16, 0);
        let phase_3 = atlas.glyph_metrics('H', 16, 3);
        let coverage_0 = f64::from(calculate_coverage(phase_0));
        let coverage_3 = f64::from(calculate_coverage(phase_3));
        assert!(
            (coverage_3 - coverage_0).abs() <= coverage_0 * 0.02,
            "the H coverage went from {coverage_0} to {coverage_3}"
        );
        let shift = calculate_ink_centroid_x(phase_3) - calculate_ink_centroid_x(phase_0);
        assert!(
            (0.6..=0.9).contains(&shift),
            "the H ink moved {shift} px from phase 0 to phase 3"
        );
    }

    #[test]
    fn the_icons_keep_their_ink_inside_the_one_em_icon_box() {
        let atlas = Atlas::new_empty();
        for icon in [
            ICON_CLOSE,
            ICON_MENU,
            ICON_RELOAD,
            ICON_SPLIT,
            ICON_DEVTOOLS,
            ICON_WARNING,
        ] {
            for phase in 0..PHASE_COUNT as u8 {
                let metrics = atlas.glyph_metrics(icon, 16, phase);
                assert!(metrics.width > 0 && metrics.height > 0, "{metrics:?}");
                assert_eq!(metrics.advance_26_6, 16 * 64);
                assert!(
                    metrics.bearing_y <= 14
                        && i32::from(metrics.height) - i32::from(metrics.bearing_y) <= 2,
                    "{icon:?} phase {phase} {metrics:?} leaves the icon box vertically"
                );
                assert!(
                    metrics.bearing_x >= 0
                        && i32::from(metrics.bearing_x) + i32::from(metrics.width) <= 16,
                    "{icon:?} phase {phase} {metrics:?} leaves the icon box horizontally"
                );
            }
        }
    }

    #[test]
    fn rgba_allocations_land_word_aligned_after_the_baked_pixels_and_fail_past_the_dynamic_slot() {
        assert!(PIXELS.len().is_multiple_of(ATLAS_WORD_BYTES));
        assert_eq!(
            Atlas::new_empty().alloc_rgba_aligned(&[0; 4]),
            Err(LayoutError::AtlasOverflow { requested_bytes: 4 })
        );
        let base = PIXELS.len() as u32;
        let mut dynamic = [0u8; 64];
        let mut atlas = Atlas::new(&mut dynamic, base);
        assert_eq!(atlas.alloc_rgba_aligned(&[1; 5]), Ok(base));
        assert_eq!(atlas.alloc_rgba_aligned(&[2; 5]), Ok(base + 8));
        assert_eq!(
            atlas.alloc_rgba_aligned(&[3; 60]),
            Err(LayoutError::AtlasOverflow {
                requested_bytes: 60
            })
        );
        assert_eq!(dynamic[..13], [1, 1, 1, 1, 1, 0, 0, 0, 2, 2, 2, 2, 2]);
        let mut edge = [0u8; 8];
        let mut atlas = Atlas::new(&mut edge, MAX_ATLAS_SIZE - 8);
        assert_eq!(atlas.alloc_rgba_aligned(&[0; 4]), Ok(MAX_ATLAS_SIZE - 8));
        assert_eq!(atlas.alloc_rgba_aligned(&[0; 4]), Ok(MAX_ATLAS_SIZE - 4));
        assert_eq!(
            atlas.alloc_rgba_aligned(&[0; 4]),
            Err(LayoutError::AtlasOverflow { requested_bytes: 4 })
        );
    }

    #[test]
    #[should_panic(expected = "the dynamic slot starts after the baked glyphs")]
    fn a_slot_below_the_baked_pixels_is_rejected_at_construction() {
        Atlas::new(&mut [0u8; 4], 0);
    }

    #[test]
    #[should_panic(expected = "the dynamic slot ends inside MAX_ATLAS_SIZE")]
    fn a_slot_past_max_atlas_size_is_rejected_at_construction() {
        Atlas::new(&mut [0u8; 8], MAX_ATLAS_SIZE - 4);
    }
}
