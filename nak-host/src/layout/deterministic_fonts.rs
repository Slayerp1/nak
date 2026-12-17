use super::{FontMetrics, Fonts, GlyphBitmap, GlyphBitmaps, LineDecoration, SizeMetrics};
use nak_abi::element::FONT_PX_MASK;

pub(crate) type DeterministicFonts = Fonts<DeterministicAtlas, DeterministicAtlas>;

/// Metrics and glyphs that follow the font size and are the same for every character, so a test computes its numbers
/// by hand. A tab is four characters wide and a `\r` has no width, as in the faces of the Host. As `FontMetrics` it is
/// its own size, set by the last `find_size` or `find_fractional_size`.
#[derive(Clone, Debug)]
pub(crate) struct DeterministicAtlas {
    px_26_6: i32,
}

impl DeterministicAtlas {
    pub(crate) const fn at(font_size: u16) -> Self {
        let px = if font_size == 0 { 1 } else { font_size };
        Self {
            px_26_6: px as i32 * 64,
        }
    }
}

impl Default for DeterministicAtlas {
    fn default() -> Self {
        Self::at(0)
    }
}

impl FontMetrics for DeterministicAtlas {
    type Size = Self;

    fn find_size(&mut self, font_size: u16) -> &mut Self {
        *self = Self::at(font_size & FONT_PX_MASK);
        self
    }

    fn find_fractional_size(&mut self, _font_size: u16, px_26_6: u32) -> &mut Self {
        self.px_26_6 = px_26_6 as i32;
        self
    }
}

impl SizeMetrics for DeterministicAtlas {
    fn measure_advance_26_6(&mut self, ch: char) -> i32 {
        let chars = match ch {
            '\t' => 4,
            '\r' => 0,
            _ => 1,
        };
        chars * ((self.px_26_6 * 38) >> 6)
    }

    fn ascent(&self) -> i32 {
        (self.px_26_6 * 4) / (5 * 64)
    }

    fn line_height(&self) -> i32 {
        (self.px_26_6 * 5 + 3 * 64) / (4 * 64)
    }

    fn underline(&self) -> LineDecoration {
        LineDecoration {
            top: self.px_26_6 / (10 * 64) + 1,
            thickness: self.px_26_6 / (16 * 64) + 1,
        }
    }

    fn strikethrough(&self) -> LineDecoration {
        LineDecoration {
            top: -(self.px_26_6 * 3) / (10 * 64),
            thickness: self.px_26_6 / (16 * 64) + 1,
        }
    }
}

impl GlyphBitmaps for DeterministicAtlas {
    fn find_glyph(&mut self, ch: char, font_size: u16, subpixel_phase: u8) -> Option<GlyphBitmap> {
        let fs = i32::from((font_size & FONT_PX_MASK).max(1));
        let is_space = ch.is_whitespace();
        Some(GlyphBitmap {
            bearing_x: 0,
            bearing_y: ((fs * 4) / 5) as i16,
            width: if is_space { 0 } else { ((fs * 6 + 9) / 10) as u16 },
            height: if is_space { 0 } else { fs as u16 },
            atlas_offset: 64 + ((subpixel_phase as u32) & 3) * 16,
        })
    }

    fn largest_ink_area(&self, font_size: u16) -> u64 {
        let fs = u64::from((font_size & FONT_PX_MASK).max(1));
        (fs * 6).div_ceil(10) * fs
    }
}

impl Default for DeterministicFonts {
    fn default() -> Self {
        Fonts {
            metrics: DeterministicAtlas::default(),
            glyphs: DeterministicAtlas::default(),
        }
    }
}
