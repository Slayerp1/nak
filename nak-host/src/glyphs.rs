#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use std::{array, mem, ptr};

use miniz_oxide::inflate::decompress_to_vec_zlib;
use skrifa::charmap::Charmap;
use skrifa::instance::{Location, LocationRef, Size};
use skrifa::metrics::Decoration;
use skrifa::outline::{
    DrawSettings, Engine, GlyphStyles, HintingInstance, HintingOptions, OutlinePen, SmoothMode, Target,
};
use skrifa::raw::types::Fixed;
use skrifa::{FontRef, GlyphId, MetadataProvider, OutlineGlyphCollection};
use zeno::{Command, Format, Mask, Origin, PathBuilder, PathData, Placement, Scratch, Stroke, Transform, Vector};

use crate::layout::{FONT_FACE_BITS, FontMetrics, Fonts, GlyphBitmap, GlyphBitmaps, LineDecoration, SizeMetrics};
use crate::os::fonts::{FaceStyle, SystemFont, find_system_font};
use nak_abi::element::{FONT_BOLD, FONT_ITALIC, FONT_MONO, FONT_PX_MASK};
use nak_abi::icon;

/// The bytes of one of the two glyph pages at the start of the atlas.
pub const GLYPH_PAGE_BYTES: u32 = 4 * 1024 * 1024;
/// The bytes of both glyph pages, which the atlas holds before the slots of the pictures.
pub const GLYPH_PAGE_PAIR_BYTES: usize = 2 * GLYPH_PAGE_BYTES as usize;
/// The logo of Discord, an icon of the pages of the Host that `nak_abi::icon` leaves out, after the last icon there.
pub const DISCORD_ICON: char = '\u{E019}';
pub const DISCORD_ICON_TEXT: &str = "\u{E019}";
/// A keyboard, the mark of the keyboard shortcuts in the menu of the Host, which `nak_abi::icon` leaves out too.
pub const KEYBOARD_ICON: char = '\u{E01A}';
pub const KEYBOARD_ICON_TEXT: &str = "\u{E01A}";
/// Download-tray icon for the Updates menu item and page, kept host-only outside `nak_abi::icon`.
pub const UPDATE_ICON: char = '\u{E01B}';
pub const UPDATE_ICON_TEXT: &str = "\u{E01B}";
#[rustfmt::skip]
const FONT_FILES: [&[u8]; FONT_FILE_COUNT] = [
    include_bytes!(concat!(env!("OUT_DIR"), "/Inter-Regular.ttf.zlib")),
    include_bytes!(concat!(env!("OUT_DIR"), "/Inter-Bold.ttf.zlib")),
    include_bytes!(concat!(env!("OUT_DIR"), "/Inter-Italic.ttf.zlib")),
    include_bytes!(concat!(env!("OUT_DIR"), "/Inter-BoldItalic.ttf.zlib")),
    include_bytes!(concat!(env!("OUT_DIR"), "/CascadiaMono.ttf.zlib")),
    include_bytes!(concat!(env!("OUT_DIR"), "/CascadiaMonoItalic.ttf.zlib")),
];
const FONT_FILE_COUNT: usize = 6;
const FACE_COUNT: usize = 8;
const FACE_SHIFT: u32 = FONT_FACE_BITS.trailing_zeros();
const WEIGHT_AXIS: &str = "wght";
const REGULAR_WEIGHT: f32 = 400.0;
const BOLD_WEIGHT: f32 = 700.0;
#[rustfmt::skip]
const FACES: [FaceSource; FACE_COUNT] = [
    FaceSource { file: 0, axes: &[] },
    FaceSource { file: 1, axes: &[] },
    FaceSource { file: 2, axes: &[] },
    FaceSource { file: 3, axes: &[] },
    FaceSource { file: 4, axes: &[(WEIGHT_AXIS, REGULAR_WEIGHT)] },
    FaceSource { file: 4, axes: &[(WEIGHT_AXIS, BOLD_WEIGHT)] },
    FaceSource { file: 5, axes: &[(WEIGHT_AXIS, REGULAR_WEIGHT)] },
    FaceSource { file: 5, axes: &[(WEIGHT_AXIS, BOLD_WEIGHT)] },
];
const SIZE_COUNT: usize = (FONT_FACE_BITS | FONT_PX_MASK) as usize + 1;
const BLOCK_CODEPOINTS: usize = 128;
const BLOCK_SHIFT: u32 = BLOCK_CODEPOINTS.trailing_zeros();
const BLOCK_COUNT: usize = (char::MAX as usize >> BLOCK_SHIFT) + 1;
// @SECURITY A size keeps the blocks under U+40000 only, which hold the emoji and the CJK extensions, in an index of 16 KiB
// at most, and the metrics keep at most 256 sizes, a size between two whole pixels counted as one, and 8,192 blocks over
// all sizes, so a guest that measures every codepoint in every size keeps them under 9 MB. A block past them measures
// without a table and marks the count past the limit, and the next frame or new size drops every size, which a solve
// measures again alike
const CACHED_BLOCK_END: u32 = 0x4_0000 >> BLOCK_SHIFT;
const KEPT_SIZES: u16 = 256;
const KEPT_BLOCKS: u32 = 8192;
const FRACTIONAL_SIZES: usize = UNITS_PER_PX_26_6 as usize;
const UNRESOLVED: i32 = -1;
const UNRESOLVED_SLOT: u8 = 0;
const NO_FONT_SLOT: u8 = u8::MAX;
// @SECURITY A face asks the system at most 4 times for each block of 128 codepoints, so a guest that measures every
// codepoint in every face asks at most 278,528 times once, spread over frames by the budget of the queries. A HostFonts
// keeps at most 254 fonts of the system, every slot of a block between the unresolved 0 and the 255 of no font
const MAX_FALLBACK_FONTS: usize = NO_FONT_SLOT as usize - 1;
const MAX_QUERIES_PER_BLOCK: u8 = 4;
const EMBOLDEN_EM_FRACTION: i32 = 24;
const UNITS_PER_PX_26_6: i32 = 64;
const TAB_SPACES: i32 = 4;
const FIXED_TO_26_6_SHIFT: u32 = 16 - UNITS_PER_PX_26_6.trailing_zeros();
const GLYPH_TABLE_BUDGET_BYTES: usize = 8 * 1024 * 1024;
const GLYPH_TABLE_BYTES: usize = size_of::<GlyphTable>();
const GLYPH_BLOCK_BYTES: usize = size_of::<GlyphBlock>() + size_of::<(u32, Box<GlyphBlock>)>();
const PHASE_COUNT: usize = 4;
const PHASE_STEP_PX: f32 = 0.25;
const UNHINTED_FROM_PX: u16 = 28;
const ONE_PHASE_FROM_PX: u16 = 40;
const HINTING_INSTANCES: usize = 8;
const GLYPH_ALIGN_BYTES: u32 = 4;
const FRAME_ALIGN_BYTES: u32 = 64;
const FLIP_FRAME_DISTANCE: u64 = 2;
const UNBAKED: GlyphBitmap = GlyphBitmap {
    bearing_x: 0,
    bearing_y: 0,
    width: 0,
    height: 0,
    atlas_offset: u32::MAX,
};
const ICON_FIRST: u32 = icon::CLOSE as u32;
const HOST_ICON_COUNT: u32 = icon::COUNT + 3;
#[rustfmt::skip]
const ICONS: [(char, &str); HOST_ICON_COUNT as usize] = [
    (icon::CLOSE,         "M6 6 L18 18 M18 6 L6 18"),
    (icon::MENU,          "M4 7 H20 M4 12 H20 M4 17 H20"),
    (icon::RELOAD,        "M20 12 A8 8 0 1 1 17.7 6.3 L20 9 M20 4 V9 H15"),
    (icon::SPLIT,         "M12 4 V20 M4 4 H20 V20 H4 Z"),
    (icon::DEVTOOLS,      "M8 9 L4 12 L8 15 M16 9 L20 12 L16 15 M13 6 L11 18"),
    (icon::WARNING,       "M12 4 L22 20 H2 Z M12 10 V14 M12 16 V18"),
    (icon::NEW_VIEW,      "M4 4 H20 V20 H4 Z M12 8 V16 M8 12 H16"),
    (icon::SETTINGS,      "M10.3 5.1 L10.5 2.6 L13.5 2.6 L13.7 5.1 L15.7 5.9 L17.6 4.3 L19.7 6.4 L18.1 8.3 L18.9 10.3 L21.4 10.5 L21.4 13.5 L18.9 13.7 L18.1 15.7 L19.7 17.6 L17.6 19.7 L15.7 18.1 L13.7 18.9 L13.5 21.4 L10.5 21.4 L10.3 18.9 L8.3 18.1 L6.4 19.7 L4.3 17.6 L5.9 15.7 L5.1 13.7 L2.6 13.5 L2.6 10.5 L5.1 10.3 L5.9 8.3 L4.3 6.4 L6.4 4.3 L8.3 5.9 Z M15 12 A3 3 0 1 1 9 12 A3 3 0 1 1 15 12 Z"),
    (icon::LICENSES,      "M5 3 H14 L19 8 V21 H5 Z M14 3 V8 H19 M9 12 H15 M9 17 H15"),
    (icon::MINUS,         "M6 12 H18"),
    (icon::PLUS,          "M12 6 V18 M6 12 H18"),
    (icon::CHECK,         "M4 12 L9 17 L20 6"),
    (icon::RESIZE_CORNER, "M12 21 L21 12 M5 21 L21 5"),
    (icon::RESIZE_X,      "M9 2 V22 M15 6 V18"),
    (icon::RESIZE_Y,      "M2 9 H22 M6 15 H18"),
    (icon::CHEVRON_RIGHT, "M9 6 L15 12 L9 18"),
    (icon::CHEVRON_DOWN,  "M6 9 L12 15 L18 9"),
    (icon::INFO,          "M21 12 A9 9 0 1 1 3 12 A9 9 0 1 1 21 12 Z M12 11 V17 M12 7 V8.5"),
    (icon::ARROW_LEFT,    "M20 12 H4 M10 6 L4 12 L10 18"),
    (icon::ARROW_RIGHT,   "M4 12 H20 M14 6 L20 12 L14 18"),
    (icon::EXTERNAL_LINK, "M14 4 H20 V10 M20 4 L11 13 M18 14 V20 H4 V6 H10"),
    (icon::LIST,          "M9 6 H20 M9 12 H20 M9 18 H20 M4 6 H5 M4 12 H5 M4 18 H5"),
    (icon::TEMPLATE,      "M4 4 H20 V9 H4 Z M4 13 H11 V20 H4 Z M15 13 H20 V20 H15 Z"),
    (icon::HEART,         "M12 20 L4.6 12.6 A5 5 0 0 1 12 6.2 A5 5 0 0 1 19.4 12.6 Z"),
    (icon::COMMENT,       "M4 5 H20 V16 H11 L7 20 V16 H4 Z"),
    (DISCORD_ICON,        "M8.5 6 C6.8 6.3 5.5 6.8 4.3 7.6 C2.6 10.9 2.2 14.1 2.6 17.2 C4.2 18.4 5.8 19.1 7.3 19.5 L8.4 17.6 M15.5 6 C17.2 6.3 18.5 6.8 19.7 7.6 C21.4 10.9 21.8 14.1 21.4 17.2 C19.8 18.4 18.2 19.1 16.7 19.5 L15.6 17.6 M6.5 16.5 C10 18 14 18 17.5 16.5 M8.5 6 L9 7.4 C11 7 13 7 15 7.4 L15.5 6 M10.6 12.5 A1.3 1.3 0 1 1 8 12.5 A1.3 1.3 0 1 1 10.6 12.5 Z M16 12.5 A1.3 1.3 0 1 1 13.4 12.5 A1.3 1.3 0 1 1 16 12.5 Z"),
    (KEYBOARD_ICON,       "M3 6 H21 V18 H3 Z M7 10 H8 M11.5 10 H12.5 M16 10 H17 M8 14 H16"),
    (UPDATE_ICON,         "M12 3 V15 M7 10 L12 15 L17 10 M4 20 H20"),
];
const ICON_VIEWBOX: f32 = 24.0;
const ICON_STROKE_WIDTH: f32 = 2.0;
const ICON_ASCENT_EM: f32 = 7.0 / 8.0;
const _: () = {
    let mut index = 0;
    while index < ICONS.len() {
        assert!(ICONS[index].0 as u32 == ICON_FIRST + index as u32);
        index += 1;
    }
};

static FONT_BYTES: [OnceLock<Box<[u8]>>; FONT_FILE_COUNT] = [const { OnceLock::new() }; FONT_FILE_COUNT];
// @SECURITY A block of the advances of a face in font units holds values only when the face maps a codepoint of it, so a
// guest that measures every codepoint in every face and size measures each block once and keeps only the mapped ones
// @PERF A face takes its blocks on its first use, because an array of every block in the `static` sat in `.data` and made
// `nak.exe` 1.1 MB larger
static FACE_ADVANCES: [OnceLock<Box<[OnceLock<FaceUnits>]>>; FACE_COUNT] = [const { OnceLock::new() }; FACE_COUNT];

/// The fonts of the Host, which every solve of the Shell, of its Views and of `--screenshot` draws with.
pub type HostFonts = Fonts<TextMetrics, GlyphCache>;

impl HostFonts {
    pub fn new() -> Self {
        Self::with_page_bytes(GLYPH_PAGE_BYTES)
    }

    pub(crate) fn with_page_bytes(page_bytes: u32) -> Self {
        Self::with_system(page_bytes, Box::new(find_system_font))
    }

    pub(crate) fn with_system(page_bytes: u32, find_system_font: SystemQuery) -> Self {
        let fallback = Rc::new(RefCell::new(FallbackState::new(find_system_font)));
        Fonts {
            metrics: TextMetrics::new(Rc::clone(&fallback)),
            glyphs: GlyphCache::new(page_bytes, GLYPH_TABLE_BUDGET_BYTES, fallback),
        }
    }

    /// Starts the frame `frame` of the renderer with the bake budget of its Views and a new clock for its queries to the
    /// system, and drops every size of the metrics when a block of the frame before went past their limit.
    pub fn start_frame(&mut self, frame: u64, bake_budget: Option<Duration>) {
        if self.metrics.kept_blocks.get() > KEPT_BLOCKS {
            self.metrics.drop_sizes();
        }
        self.glyphs.start_frame(frame, bake_budget);
        self.glyphs.fallback.borrow_mut().start_frame();
    }

    pub fn set_query_budget(&mut self, budget: Option<Duration>) {
        self.glyphs.fallback.borrow_mut().query_budget = budget;
    }

    pub fn restart_query_clock(&mut self) {
        self.glyphs.fallback.borrow_mut().restart_query_clock();
    }

    pub fn deferred_query_count(&self) -> u64 {
        self.glyphs.fallback.borrow().deferred_queries
    }
}

impl Default for HostFonts {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) type SystemQuery = Box<dyn FnMut(u32, FaceStyle) -> Option<SystemFont>>;

/// The advances and the line metrics of every face and font size, each measured on its first use. A size between two whole
/// pixels sits under the whole size nearest to it, as one of the `26.6` sizes that round to it.
#[rustfmt::skip]
pub struct TextMetrics {
    sizes            : Vec<Option<Box<AdvanceTable>>>,
    fractional_sizes : Vec<Option<Box<FractionalSizes>>>,
    kept_sizes       : u16,
    kept_blocks      : Rc<Cell<u32>>,
    fallback         : Rc<RefCell<FallbackState>>,
}

impl TextMetrics {
    fn new(fallback: Rc<RefCell<FallbackState>>) -> Self {
        Self {
            sizes: (0..SIZE_COUNT).map(|_| None).collect(),
            fractional_sizes: (0..SIZE_COUNT).map(|_| None).collect(),
            kept_sizes: 0,
            kept_blocks: Rc::new(Cell::new(0)),
            fallback,
        }
    }
}

impl FontMetrics for TextMetrics {
    type Size = AdvanceTable;

    #[inline]
    fn find_size(&mut self, font_size: u16) -> &mut AdvanceTable {
        let index = calculate_size_index(font_size);
        if self.sizes[index].is_none() {
            self.keep_new_size();
        }
        let (fallback, kept_blocks) = (&self.fallback, &self.kept_blocks);
        self.sizes[index].get_or_insert_with(|| {
            let px_26_6 = u32::from(font_size & FONT_PX_MASK) * UNITS_PER_PX_26_6 as u32;
            AdvanceTable::new(font_size, px_26_6, Rc::clone(fallback), Rc::clone(kept_blocks))
        })
    }

    #[inline]
    fn find_fractional_size(&mut self, font_size: u16, px_26_6: u32) -> &mut AdvanceTable {
        let index = calculate_size_index(font_size);
        let slot = (px_26_6 as usize + FRACTIONAL_SIZES / 2) % FRACTIONAL_SIZES;
        if (self.fractional_sizes[index].as_ref()).is_none_or(|sizes| sizes[slot].is_none()) {
            self.keep_new_size();
        }
        let (fallback, kept_blocks) = (&self.fallback, &self.kept_blocks);
        let sizes = self.fractional_sizes[index].get_or_insert_with(create_fractional_sizes);
        sizes[slot]
            .get_or_insert_with(|| AdvanceTable::new(font_size, px_26_6, Rc::clone(fallback), Rc::clone(kept_blocks)))
    }
}

impl TextMetrics {
    #[cold]
    #[inline(never)]
    fn keep_new_size(&mut self) {
        if self.kept_sizes == KEPT_SIZES || self.kept_blocks.get() > KEPT_BLOCKS {
            self.drop_sizes();
        }
        self.kept_sizes += 1;
    }

    fn drop_sizes(&mut self) {
        self.sizes.fill_with(|| None);
        self.fractional_sizes.fill_with(|| None);
        self.kept_sizes = 0;
        self.kept_blocks.set(0);
    }
}

/// The `26.6` advances of one face and font size, the ASCII ones measured with the table and the blocks of 128 codepoints
/// under U+40000 it keeps on their first use, with the scale of every other advance and the line metrics of the size.
#[rustfmt::skip]
pub struct AdvanceTable {
    ascii         : [i32; BLOCK_CODEPOINTS],
    blocks        : Vec<Option<Box<[i32; BLOCK_CODEPOINTS]>>>,
    kept_blocks   : Rc<Cell<u32>>,
    scale         : Fixed,
    notdef        : i32,
    ascent        : i32,
    line_height   : i32,
    underline     : LineDecoration,
    strikethrough : LineDecoration,
    font_size     : u16,
    fallback      : Rc<RefCell<FallbackState>>,
}

impl SizeMetrics for AdvanceTable {
    // @PERF A negative advance of a block takes the cold path with one test and a jump, so a codepoint the face lacks and
    // the system has not been asked for yet costs the ASCII and the resolved codepoints nothing more
    #[inline]
    fn measure_advance_26_6(&mut self, ch: char) -> i32 {
        let codepoint = u32::from(ch);
        if let Some(&advance) = self.ascii.get(codepoint as usize) {
            return advance;
        }
        if let Some(Some(advances)) = self.blocks.get((codepoint >> BLOCK_SHIFT) as usize) {
            let advance = advances[codepoint as usize % BLOCK_CODEPOINTS];
            if advance >= 0 {
                return advance;
            }
        }
        self.measure_outside_table(codepoint)
    }

    fn ascent(&self) -> i32 {
        self.ascent
    }

    fn line_height(&self) -> i32 {
        self.line_height
    }

    fn underline(&self) -> LineDecoration {
        self.underline
    }

    fn strikethrough(&self) -> LineDecoration {
        self.strikethrough
    }
}

impl AdvanceTable {
    #[cold]
    #[inline(never)]
    fn new(
        font_size: u16,
        px_26_6: u32,
        fallback: Rc<RefCell<FallbackState>>,
        kept_blocks: Rc<Cell<u32>>,
    ) -> Box<Self> {
        let face = read_face(font_size);
        let px = px_26_6 as f32 / UNITS_PER_PX_26_6 as f32;
        let line = face.font.metrics(Size::new(px), &face.location);
        let units_per_em = Fixed::from_bits(i32::from(line.units_per_em));
        let scale = Fixed::from_bits(px_26_6 as i32) / units_per_em;
        let notdef_units = (face.font.glyph_metrics(Size::unscaled(), &face.location))
            .advance_width(GlyphId::NOTDEF)
            .unwrap_or_default();
        let notdef = scale_advance(scale, notdef_units as i32);
        let mut ascii = match find_face_units(font_size, 0) {
            Some(units) => array::from_fn(|index| scale_advance(scale, units[index])),
            None => [notdef; BLOCK_CODEPOINTS],
        };
        ascii[usize::from(b'\t')] = TAB_SPACES * ascii[usize::from(b' ')];
        ascii[usize::from(b'\r')] = 0;
        Box::new(Self {
            ascii,
            blocks: Vec::new(),
            kept_blocks,
            scale,
            notdef,
            ascent: line.ascent.round() as i32,
            line_height: (line.ascent - line.descent + line.leading).round() as i32,
            underline: round_underline(line.underline),
            strikethrough: round_decoration(line.strikeout),
            font_size,
            fallback,
        })
    }

    // A codepoint the face lacks asks the system here, and the block is written again with every codepoint resolved so far,
    // so a size made before another size resolved a codepoint finds it resolved
    #[cold]
    #[inline(never)]
    fn measure_outside_table(&mut self, codepoint: u32) -> i32 {
        let face = calculate_face_index(self.font_size);
        let block = codepoint >> BLOCK_SHIFT;
        let index = codepoint as usize % BLOCK_CODEPOINTS;
        let face_units = find_face_units(self.font_size, codepoint);
        let mut fallback = self.fallback.borrow_mut();
        let fallback_block = match face_units {
            Some(units) if units[index] != UNRESOLVED => fallback.find_block(face, block),
            // @PERF A query past the budget leaves the table as it is, so a later measure does not rebuild a block
            _ => match fallback.resolve(face, codepoint) {
                Some(resolved) => Some(resolved),
                None => return self.notdef,
            },
        };
        let measure = |index| calculate_advance(self.scale, self.notdef, face_units, fallback_block, index);
        let block = block as usize;
        if block >= CACHED_BLOCK_END as usize {
            return measure(index);
        }
        if self.blocks.get(block).is_none_or(Option::is_none) {
            if self.kept_blocks.get() >= KEPT_BLOCKS {
                self.kept_blocks.set(KEPT_BLOCKS + 1);
                return measure(index);
            }
            self.kept_blocks.set(self.kept_blocks.get() + 1);
        }
        let advances = Box::new(array::from_fn(measure));
        if self.blocks.len() <= block {
            self.blocks.reserve_exact(block + 1 - self.blocks.len());
            self.blocks.resize_with(block + 1, || None);
        }
        self.blocks[block].insert(advances)[index]
    }
}

/// The glyph bitmaps of every face, font size and phase, rasterized on first use into two pages of the atlas. A full page
/// or full tables hand over to the other page, which drops every glyph and moves the epoch on.
#[rustfmt::skip]
pub struct GlyphCache {
    baker        : Option<GlyphBaker>,
    sizes        : Vec<Option<Box<GlyphTable>>>,
    table_bytes  : usize,
    table_budget : usize,
    pages        : GlyphPages,
    bake_budget  : Option<Duration>,
    bake_started : Option<Instant>,
    fallback     : Rc<RefCell<FallbackState>>,
}

impl GlyphCache {
    fn new(page_bytes: u32, table_budget: usize, fallback: Rc<RefCell<FallbackState>>) -> Self {
        assert!(
            page_bytes.is_multiple_of(FRAME_ALIGN_BYTES),
            "a glyph page holds whole cache lines"
        );
        assert!(
            table_budget >= GLYPH_TABLE_BYTES + GLYPH_BLOCK_BYTES,
            "the glyph tables hold a table and a block after a flip"
        );
        Self {
            baker: None,
            sizes: (0..SIZE_COUNT).map(|_| None).collect(),
            table_bytes: 0,
            table_budget,
            pages: GlyphPages {
                staged: [StagedPage::default(), StagedPage::default()],
                current: 0,
                page_bytes,
                epoch: 0,
                frame: None,
                flipped_at: None,
                has_missing_glyphs: false,
            },
            bake_budget: None,
            bake_started: None,
            fallback,
        }
    }

    /// Moves on with every page flip, so a solve kept with an older epoch draws again with offsets in the live page.
    pub fn epoch(&self) -> u32 {
        self.pages.epoch
    }

    pub fn has_missing_glyphs(&self) -> bool {
        self.pages.has_missing_glyphs
    }

    /// Starts the frame `frame` of the renderer, whose begin waited for every frame up to `frame - 2`, with the time
    /// its glyphs may take to rasterize from the first one, past which the rest wait for the next frame.
    pub fn start_frame(&mut self, frame: u64, bake_budget: Option<Duration>) {
        self.pages.frame = Some(frame);
        self.pages.has_missing_glyphs = false;
        self.bake_budget = bake_budget;
        self.bake_started = None;
    }

    pub fn lift_bake_budget(&mut self) {
        self.bake_budget = None;
    }

    /// Writes the glyphs rasterized since the last call into `glyph_pages`, the two pages at the start of the atlas,
    /// right before the submit of the frame that draws them.
    pub fn write_staged(&mut self, glyph_pages: &mut [u8]) {
        let page_bytes = self.pages.page_bytes;
        for (index, page) in self.pages.staged.iter_mut().enumerate() {
            if page.bytes.is_empty() {
                continue;
            }
            let start = index * page_bytes as usize + page.staged_from as usize;
            glyph_pages[start..start + page.bytes.len()].copy_from_slice(&page.bytes);
            page.bytes.clear();
            // @PERF The next frame writes from a new cache line, so the CPU never writes a line that a frame in flight reads
            page.cursor = page.cursor.next_multiple_of(FRAME_ALIGN_BYTES).min(page_bytes);
            page.staged_from = page.cursor;
        }
    }
}

impl GlyphBitmaps for GlyphCache {
    #[inline]
    fn find_glyph(&mut self, ch: char, font_size: u16, subpixel_phase: u8) -> Option<GlyphBitmap> {
        let phase = quantize_phase(font_size, subpixel_phase);
        if let Some(table) = &self.sizes[calculate_size_index(font_size)]
            && let Some(phases) = table.find(u32::from(ch))
            && phases[usize::from(phase)].atlas_offset != UNBAKED.atlas_offset
        {
            return Some(phases[usize::from(phase)]);
        }
        self.bake_glyph(ch, font_size, phase)
    }

    #[inline]
    fn largest_ink_area(&self, font_size: u16) -> u64 {
        (self.sizes[calculate_size_index(font_size)])
            .as_ref()
            .map_or(0, |table| table.largest_ink_area)
    }
}

impl GlyphCache {
    #[cold]
    #[inline(never)]
    fn bake_glyph(&mut self, ch: char, font_size: u16, phase: u8) -> Option<GlyphBitmap> {
        if self.is_past_bake_budget() {
            self.pages.has_missing_glyphs = true;
            return None;
        }
        let codepoint = u32::from(ch);
        let epoch = self.pages.epoch;
        let baker = self.baker.get_or_insert_with(GlyphBaker::default);
        // A glyph whose query to the system waits for a later frame stays out of the table, so that frame bakes its font
        let Some(ink) = baker.rasterize(ch, font_size, phase, &self.fallback) else {
            self.pages.has_missing_glyphs = true;
            return None;
        };
        // @INVARIANT A glyph larger than a page stays out of the atlas and draws nothing, so it never asks for a flip
        let has_ink = !baker.ink.is_empty() && baker.ink.len() <= self.pages.page_bytes as usize;
        // @SECURITY The tables of the glyphs since the last flip hold at most `table_budget` bytes. A glyph with ink past it
        // asks for a flip as a full page does, before its bytes are staged, and a glyph that draws nothing stays out of the
        // tables, so it asks for no flip and no redraw
        let new_bytes = calculate_new_table_bytes(&self.sizes, font_size, codepoint);
        if self.table_bytes + new_bytes > self.table_budget {
            if !has_ink {
                return Some(GlyphBitmap::default());
            }
            if !self.pages.can_flip() {
                self.pages.has_missing_glyphs = true;
                return None;
            }
            self.pages.flip();
        }
        let glyph = if has_ink {
            GlyphBitmap {
                atlas_offset: self.pages.place(&baker.ink)?,
                ..ink
            }
        } else {
            GlyphBitmap::default()
        };
        let size_index = calculate_size_index(font_size);
        let mut carried_ink_area = 0;
        // @SECURITY A flip inside a text keeps the largest ink of the size it bakes, which that text charges after its lines
        if self.pages.epoch != epoch {
            carried_ink_area = (self.sizes[size_index].as_ref()).map_or(0, |table| table.largest_ink_area);
            self.sizes.fill_with(|| None);
            self.table_bytes = 0;
        }
        self.table_bytes += calculate_new_table_bytes(&self.sizes, font_size, codepoint);
        let table = self.sizes[size_index].get_or_insert_with(|| {
            Box::new(GlyphTable {
                ascii: [[UNBAKED; PHASE_COUNT]; BLOCK_CODEPOINTS],
                blocks: Vec::new(),
                largest_ink_area: carried_ink_area,
            })
        });
        table.find_or_insert(codepoint)[usize::from(phase)] = glyph;
        let ink_area = u64::from(glyph.width) * u64::from(glyph.height);
        table.largest_ink_area = table.largest_ink_area.max(ink_area);
        Some(glyph)
    }

    // @SECURITY The time starts at the first glyph a frame rasterizes, which always rasterizes, so a guest that asks for new
    // glyphs in every frame holds each frame for about the budget, and a frame with no new glyph reads no clock
    fn is_past_bake_budget(&mut self) -> bool {
        let Some(budget) = self.bake_budget else {
            return false;
        };
        match self.bake_started {
            Some(started) => started.elapsed() >= budget,
            None => {
                self.bake_started = Some(Instant::now());
                false
            }
        }
    }
}

type FaceUnits = Option<Box<[i32; BLOCK_CODEPOINTS]>>;
type FractionalSizes = [Option<Box<AdvanceTable>>; FRACTIONAL_SIZES];
type GlyphPhases = [GlyphBitmap; PHASE_COUNT];
type GlyphBlock = [GlyphPhases; BLOCK_CODEPOINTS];

// @PERF The ASCII codepoints sit in the table itself and every other block of 128 in a list sorted by its block, with no
// hasher. The std `HashMap` took the solve of 10,000 Greek cards from 4.2 to 10.5 ms
struct GlyphTable {
    ascii: GlyphBlock,
    blocks: Vec<(u32, Box<GlyphBlock>)>,
    largest_ink_area: u64,
}

impl GlyphTable {
    #[inline]
    fn find(&self, codepoint: u32) -> Option<&GlyphPhases> {
        let index = codepoint as usize % BLOCK_CODEPOINTS;
        if codepoint < BLOCK_CODEPOINTS as u32 {
            return Some(&self.ascii[index]);
        }
        let at = (self.blocks)
            .binary_search_by_key(&(codepoint >> BLOCK_SHIFT), |&(block, _)| block)
            .ok()?;
        Some(&self.blocks[at].1[index])
    }

    fn find_or_insert(&mut self, codepoint: u32) -> &mut GlyphPhases {
        let index = codepoint as usize % BLOCK_CODEPOINTS;
        if codepoint < BLOCK_CODEPOINTS as u32 {
            return &mut self.ascii[index];
        }
        let block = codepoint >> BLOCK_SHIFT;
        let at = match self.blocks.binary_search_by_key(&block, |&(block, _)| block) {
            Ok(at) => at,
            Err(at) => {
                let phases = Box::new([[UNBAKED; PHASE_COUNT]; BLOCK_CODEPOINTS]);
                self.blocks.insert(at, (block, phases));
                at
            }
        };
        &mut self.blocks[at].1[index]
    }
}

#[rustfmt::skip]
struct FallbackState {
    find_system_font     : SystemQuery,
    fonts                : Vec<FallbackFont>,
    faces                : [Vec<(u32, Box<FallbackBlock>)>; FACE_COUNT],
    query_budget         : Option<Duration>,
    queries_started      : Option<Instant>,
    is_past_query_budget : bool,
    deferred_queries     : u64,
}

impl FallbackState {
    fn new(find_system_font: SystemQuery) -> Self {
        Self {
            find_system_font,
            fonts: Vec::new(),
            faces: array::from_fn(|_| Vec::new()),
            query_budget: None,
            queries_started: None,
            is_past_query_budget: false,
            deferred_queries: 0,
        }
    }

    fn start_frame(&mut self) {
        self.restart_query_clock();
        self.deferred_queries = 0;
    }

    fn restart_query_clock(&mut self) {
        self.queries_started = None;
        self.is_past_query_budget = false;
    }

    fn find_block(&self, face: usize, block: u32) -> Option<&FallbackBlock> {
        let blocks = &self.faces[face];
        let at = blocks.binary_search_by_key(&block, |&(block, _)| block).ok()?;
        Some(&blocks[at].1)
    }

    fn resolve(&mut self, face: usize, codepoint: u32) -> Option<&FallbackBlock> {
        let block = codepoint >> BLOCK_SHIFT;
        let index = codepoint as usize % BLOCK_CODEPOINTS;
        let found = self.faces[face].binary_search_by_key(&block, |&(block, _)| block);
        let is_resolved = found.is_ok_and(|at| self.faces[face][at].1.slots[index] != UNRESOLVED_SLOT);
        if !is_resolved && self.is_past_query_budget() {
            self.deferred_queries += 1;
            return None;
        }
        let at = found.unwrap_or_else(|at| {
            self.faces[face].insert(at, (block, Box::new(FallbackBlock::new())));
            at
        });
        if !is_resolved {
            self.ask_system(face, at, codepoint);
        }
        Some(&self.faces[face][at].1)
    }

    // @SECURITY The time starts at the first query after the clock starts, which always runs, so a budget of zero moves one
    // query a frame and a guest that asks for new fonts in every frame holds each frame for about the budget. Once the budget
    // has run out a flag keeps that, so a deferred character reads no clock
    fn is_past_query_budget(&mut self) -> bool {
        if self.is_past_query_budget {
            return true;
        }
        let Some(budget) = self.query_budget else {
            return false;
        };
        match self.queries_started {
            Some(started) => {
                self.is_past_query_budget = started.elapsed() >= budget;
                self.is_past_query_budget
            }
            None => {
                self.queries_started = Some(Instant::now());
                false
            }
        }
    }

    // The font of the answer resolves every codepoint of the block it maps that is still unresolved, because a block is
    // nearly always one script. The codepoint asked for stays with no font when the answer lacks it
    #[cold]
    #[inline(never)]
    fn ask_system(&mut self, face: usize, at: usize, codepoint: u32) {
        let answer = (self.find_system_font)(codepoint, build_face_style(face));
        let slot = answer.and_then(|font| self.find_or_add_font(font));
        let face_font = read_face((face as u16) << FACE_SHIFT);
        let face_units_per_em = (face_font.font)
            .metrics(Size::unscaled(), &face_font.location)
            .units_per_em;
        let block = &mut self.faces[face][at].1;
        block.queries += 1;
        if let Some(slot) = slot {
            let first = codepoint & !(BLOCK_CODEPOINTS as u32 - 1);
            block.resolve(&self.fonts[usize::from(slot) - 1], slot, first, face_units_per_em);
        }
        let index = codepoint as usize % BLOCK_CODEPOINTS;
        if block.slots[index] == UNRESOLVED_SLOT {
            block.slots[index] = NO_FONT_SLOT;
        }
        if block.queries == MAX_QUERIES_PER_BLOCK {
            for slot in block.slots.iter_mut().filter(|slot| **slot == UNRESOLVED_SLOT) {
                *slot = NO_FONT_SLOT;
            }
        }
    }

    fn find_or_add_font(&mut self, system: SystemFont) -> Option<u8> {
        let known = self.fonts.iter().position(|font| is_same_font(&font.system, &system));
        if let Some(index) = known {
            return Some(index as u8 + 1);
        }
        if self.fonts.len() == MAX_FALLBACK_FONTS {
            return None;
        }
        let font = FontRef::from_index(system.bytes, system.index).ok()?;
        let units_per_em = (font.metrics(Size::unscaled(), LocationRef::default())).units_per_em;
        if units_per_em == 0 {
            return None;
        }
        self.fonts.push(FallbackFont {
            system,
            font,
            units_per_em,
        });
        Some(self.fonts.len() as u8)
    }
}

struct FallbackFont {
    system: SystemFont,
    font: FontRef<'static>,
    units_per_em: u16,
}

struct FallbackBlock {
    slots: [u8; BLOCK_CODEPOINTS],
    units: [i32; BLOCK_CODEPOINTS],
    queries: u8,
}

impl FallbackBlock {
    fn new() -> Self {
        Self {
            slots: [UNRESOLVED_SLOT; BLOCK_CODEPOINTS],
            units: [0; BLOCK_CODEPOINTS],
            queries: 0,
        }
    }

    // A bold the system asks for widens the advance by 1/24 of the em, as `FT_GlyphSlot_Embolden` of FreeType does
    fn resolve(&mut self, fallback: &FallbackFont, slot: u8, first: u32, face_units_per_em: u16) {
        let charmap = fallback.font.charmap();
        let advances = (fallback.font).glyph_metrics(Size::unscaled(), LocationRef::default());
        let embolden_units = if fallback.system.is_emboldened {
            (i32::from(face_units_per_em) + EMBOLDEN_EM_FRACTION / 2) / EMBOLDEN_EM_FRACTION
        } else {
            0
        };
        for (index, (block_slot, units)) in (self.slots.iter_mut().zip(&mut self.units)).enumerate() {
            if *block_slot != UNRESOLVED_SLOT {
                continue;
            }
            let Some(glyph_id) = charmap.map(first + index as u32) else {
                continue;
            };
            let font_units = advances.advance_width(glyph_id).unwrap_or_default().round() as i32;
            let face_units = convert_units(font_units, fallback.units_per_em, face_units_per_em);
            *units = if face_units == 0 {
                0
            } else {
                face_units + embolden_units
            };
            *block_slot = slot;
        }
    }
}

#[rustfmt::skip]
struct GlyphPages {
    staged             : [StagedPage; 2],
    current            : usize,
    page_bytes         : u32,
    epoch              : u32,
    frame              : Option<u64>,
    flipped_at         : Option<u64>,
    has_missing_glyphs : bool,
}

impl GlyphPages {
    fn place(&mut self, bitmap: &[u8]) -> Option<u32> {
        let len = bitmap.len() as u32;
        let mut start = self.staged[self.current].cursor.next_multiple_of(GLYPH_ALIGN_BYTES);
        if u64::from(start) + u64::from(len) > u64::from(self.page_bytes) {
            if !self.can_flip() {
                self.has_missing_glyphs = true;
                return None;
            }
            self.flip();
            start = 0;
        }
        let page = &mut self.staged[self.current];
        page.bytes.resize((start - page.staged_from) as usize, 0);
        page.bytes.extend_from_slice(bitmap);
        page.cursor = start + len;
        Some(self.current as u32 * self.page_bytes + start)
    }

    // @INVARIANT The other page was last read by the frame of the last flip, so it is rewritten only once that frame is
    // at least two frames back and its begin waited for it
    fn can_flip(&self) -> bool {
        self.frame.is_some_and(|frame| {
            self.flipped_at
                .is_none_or(|flipped_at| flipped_at + FLIP_FRAME_DISTANCE <= frame)
        })
    }

    fn flip(&mut self) {
        self.current ^= 1;
        self.staged[self.current] = StagedPage::default();
        self.epoch = self.epoch.wrapping_add(1);
        self.flipped_at = self.frame;
    }
}

#[derive(Default)]
struct StagedPage {
    cursor: u32,
    staged_from: u32,
    bytes: Vec<u8>,
}

#[rustfmt::skip]
#[derive(Default)]
struct GlyphBaker {
    faces          : [Option<FaceBaker>; FACE_COUNT],
    fallback_faces : Vec<Option<FaceBaker>>,
    outline        : ScreenOutline,
    scratch        : Scratch,
    mask           : Vec<u8>,
    stroke         : Vec<u8>,
    union          : Vec<u8>,
    ink            : Vec<u8>,
}

impl GlyphBaker {
    fn rasterize(
        &mut self,
        ch: char,
        font_size: u16,
        phase: u8,
        fallback: &RefCell<FallbackState>,
    ) -> Option<GlyphBitmap> {
        let offset = Vector::new(f32::from(phase) * PHASE_STEP_PX, 0.0);
        let px = font_size & FONT_PX_MASK;
        // A tab and a `\r` have no ink, as a space, while most faces lack both and would draw the box of `.notdef`
        let ch = if matches!(ch, '\t' | '\r') { ' ' } else { ch };
        let codepoint = u32::from(ch);
        if let Some(&(_, path)) = ICONS.get(codepoint.wrapping_sub(ICON_FIRST) as usize) {
            let em = f32::from(px);
            let scale = em / ICON_VIEWBOX;
            let mut mask = Mask::with_scratch(path, &mut self.scratch);
            mask.style(Stroke::new(ICON_STROKE_WIDTH)).transform(Some(
                Transform::scale(scale, scale).then_translate(0.0, -em * ICON_ASCENT_EM),
            ));
            let placement = render_mask(&mut mask, offset, &mut self.mask);
            return Some(crop_to_ink(&self.mask, placement, &mut self.ink));
        }
        let face_index = calculate_face_index(font_size);
        let face = self.faces[face_index].get_or_insert_with(|| {
            let face = read_face(font_size);
            FaceBaker::new(face.font, face.location)
        });
        let (baker, glyph_id, system) = match face.charmap.map(ch) {
            Some(glyph_id) => (face, glyph_id, None),
            None if !ch.is_control() => {
                let mut fallback = fallback.borrow_mut();
                let block = fallback.resolve(face_index, codepoint)?;
                match block.slots[codepoint as usize % BLOCK_CODEPOINTS] {
                    NO_FONT_SLOT => (face, GlyphId::NOTDEF, None),
                    slot => {
                        let font = &fallback.fonts[usize::from(slot) - 1];
                        if self.fallback_faces.len() < usize::from(slot) {
                            self.fallback_faces.resize_with(usize::from(slot), || None);
                        }
                        let baker = self.fallback_faces[usize::from(slot) - 1]
                            .get_or_insert_with(|| FaceBaker::new(font.font.clone(), Location::default()));
                        let glyph_id = baker.charmap.map(ch).unwrap_or(GlyphId::NOTDEF);
                        (baker, glyph_id, Some(font.system))
                    }
                }
            }
            None => (face, GlyphId::NOTDEF, None),
        };
        self.outline.0.clear();
        if let Some(glyph) = baker.outlines.get(glyph_id) {
            let hinting = if px < UNHINTED_FROM_PX {
                baker.find_hinting(px)
            } else {
                None
            };
            let drawn = match hinting {
                Some(hinting) => glyph.draw(DrawSettings::hinted(hinting, false), &mut self.outline),
                None => {
                    let size = Size::new(f32::from(px));
                    let settings = DrawSettings::unhinted(size, &baker.location);
                    glyph.draw(settings, &mut self.outline)
                }
            };
            if drawn.is_err() {
                self.outline.0.clear();
            }
        }
        // @INVARIANT The outline is in screen coordinates with y down, so a slant to the right shifts x by `-skew * y`
        let skew = system.map_or(0.0, |system| system.skew);
        let transform = (skew != 0.0).then(|| Transform::new(1.0, 0.0, -skew, 1.0, 0.0, 0.0));
        let placement = if system.is_some_and(|system| system.is_emboldened) {
            self.render_emboldened(px, transform, offset)
        } else {
            let mut mask = Mask::with_scratch(&self.outline.0, &mut self.scratch);
            mask.transform(transform);
            render_mask(&mut mask, offset, &mut self.mask)
        };
        Some(crop_to_ink(&self.mask, placement, &mut self.ink))
    }

    // The bold of FreeType widens the ink by 1/24 of the em. A mask takes one style, so the fill and a stroke of that width
    // render apart and each pixel keeps the larger coverage of the two
    fn render_emboldened(&mut self, px: u16, transform: Option<Transform>, offset: Vector) -> Placement {
        let fill = {
            let mut mask = Mask::with_scratch(&self.outline.0, &mut self.scratch);
            mask.transform(transform);
            render_mask(&mut mask, offset, &mut self.mask)
        };
        let stroke = {
            let width = f32::from(px) / EMBOLDEN_EM_FRACTION as f32;
            let mut mask = Mask::with_scratch(&self.outline.0, &mut self.scratch);
            mask.style(Stroke::new(width)).transform(transform);
            render_mask(&mut mask, offset, &mut self.stroke)
        };
        let placement = merge_coverage([(&self.mask, fill), (&self.stroke, stroke)], &mut self.union);
        mem::swap(&mut self.mask, &mut self.union);
        placement
    }
}

#[rustfmt::skip]
struct FaceBaker {
    charmap  : Charmap<'static>,
    outlines : OutlineGlyphCollection<'static>,
    styles   : GlyphStyles,
    location : Location,
    hinting  : Vec<(u16, HintingInstance)>,
}

impl FaceBaker {
    fn new(font: FontRef<'static>, location: Location) -> Self {
        let outlines = font.outline_glyphs();
        let styles = GlyphStyles::new(&outlines);
        Self {
            charmap: font.charmap(),
            outlines,
            styles,
            location,
            hinting: Vec::with_capacity(HINTING_INSTANCES),
        }
    }

    fn find_hinting(&mut self, px: u16) -> Option<&HintingInstance> {
        let found = self.hinting.iter().position(|(size, _)| *size == px);
        let index = match found {
            Some(index) => index,
            None => {
                let options = HintingOptions {
                    engine: Engine::Auto(Some(self.styles.clone())),
                    target: Target::Smooth {
                        mode: SmoothMode::Normal,
                        symmetric_rendering: false,
                        preserve_linear_metrics: true,
                    },
                };
                let size = Size::new(f32::from(px));
                let instance = HintingInstance::new(&self.outlines, size, &self.location, options).ok()?;
                self.hinting.truncate(HINTING_INSTANCES - 1);
                self.hinting.push((px, instance));
                self.hinting.len() - 1
            }
        };
        self.hinting[..=index].rotate_right(1);
        Some(&self.hinting[0].1)
    }
}

struct FaceSource {
    file: usize,
    axes: &'static [(&'static str, f32)],
}

struct Face {
    font: FontRef<'static>,
    location: Location,
}

#[derive(Default)]
struct ScreenOutline(Vec<Command>);

impl OutlinePen for ScreenOutline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to([x, -y]);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to([x, -y]);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.0.quad_to([cx0, -cy0], [x, -y]);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.0.curve_to([cx0, -cy0], [cx1, -cy1], [x, -y]);
    }

    fn close(&mut self) {
        self.0.close();
    }
}

#[cold]
#[inline(never)]
fn create_fractional_sizes() -> Box<FractionalSizes> {
    Box::new([const { None }; FRACTIONAL_SIZES])
}

#[expect(
    clippy::expect_used,
    reason = "the faces are compressed into the binary at build time and parse in every build"
)]
fn read_face(font_size: u16) -> Face {
    let source = &FACES[calculate_face_index(font_size)];
    let font = FontRef::new(read_font_file(source.file)).expect("the embedded font parses");
    let location = font.axes().location(source.axes);
    Face { font, location }
}

#[expect(
    clippy::expect_used,
    reason = "the faces are compressed into the binary at build time and inflate in every build"
)]
fn read_font_file(file: usize) -> &'static [u8] {
    FONT_BYTES[file].get_or_init(|| {
        decompress_to_vec_zlib(FONT_FILES[file])
            .expect("the embedded font inflates")
            .into_boxed_slice()
    })
}

fn calculate_face_index(font_size: u16) -> usize {
    usize::from((font_size & FONT_FACE_BITS) >> FACE_SHIFT)
}

fn calculate_size_index(font_size: u16) -> usize {
    usize::from(font_size & (FONT_FACE_BITS | FONT_PX_MASK))
}

fn calculate_new_table_bytes(sizes: &[Option<Box<GlyphTable>>], font_size: u16, codepoint: u32) -> usize {
    let is_ascii = codepoint < BLOCK_CODEPOINTS as u32;
    match &sizes[calculate_size_index(font_size)] {
        None if is_ascii => GLYPH_TABLE_BYTES,
        None => GLYPH_TABLE_BYTES + GLYPH_BLOCK_BYTES,
        Some(table) if table.find(codepoint).is_some() => 0,
        Some(_) => GLYPH_BLOCK_BYTES,
    }
}

#[inline]
fn find_face_units(font_size: u16, codepoint: u32) -> &'static FaceUnits {
    let blocks = FACE_ADVANCES[calculate_face_index(font_size)]
        .get_or_init(|| (0..BLOCK_COUNT).map(|_| OnceLock::new()).collect());
    blocks[(codepoint >> BLOCK_SHIFT) as usize]
        .get_or_init(|| measure_face_units(font_size, codepoint & !(BLOCK_CODEPOINTS as u32 - 1)))
}

#[cold]
#[inline(never)]
fn measure_face_units(font_size: u16, first: u32) -> FaceUnits {
    let face = read_face(font_size);
    let charmap = face.font.charmap();
    let unscaled = Size::unscaled();
    let units_per_em = face.font.metrics(unscaled, &face.location).units_per_em;
    let advances = face.font.glyph_metrics(unscaled, &face.location);
    let notdef = advances.advance_width(GlyphId::NOTDEF).unwrap_or_default() as i32;
    let mut is_mapped = false;
    let units = array::from_fn(|index| {
        let codepoint = first + index as u32;
        if codepoint.wrapping_sub(ICON_FIRST) < HOST_ICON_COUNT {
            is_mapped = true;
            return i32::from(units_per_em);
        }
        match charmap.map(codepoint) {
            Some(glyph_id) => {
                is_mapped = true;
                advances.advance_width(glyph_id).unwrap_or_default() as i32
            }
            None if char::from_u32(codepoint).is_some_and(char::is_control) => notdef,
            None => UNRESOLVED,
        }
    });
    is_mapped.then(|| Box::new(units))
}

fn calculate_advance(
    scale: Fixed,
    notdef: i32,
    face_units: &FaceUnits,
    fallback: Option<&FallbackBlock>,
    index: usize,
) -> i32 {
    if let Some(units) = face_units
        && units[index] != UNRESOLVED
    {
        return scale_advance(scale, units[index]);
    }
    match fallback.map(|block| (block.slots[index], block.units[index])) {
        Some((NO_FONT_SLOT, _)) => notdef,
        Some((UNRESOLVED_SLOT, _)) | None => UNRESOLVED,
        Some((_, units)) => scale_advance(scale, units),
    }
}

fn build_face_style(face: usize) -> FaceStyle {
    let face_bits = (face as u16) << FACE_SHIFT;
    FaceStyle {
        is_bold: face_bits & FONT_BOLD != 0,
        is_italic: face_bits & FONT_ITALIC != 0,
        is_mono: face_bits & FONT_MONO != 0,
    }
}

// The system maps each file once, so two answers with the same bytes name the same file
fn is_same_font(left: &SystemFont, right: &SystemFont) -> bool {
    ptr::eq(left.bytes, right.bytes)
        && left.index == right.index
        && left.is_emboldened == right.is_emboldened
        && left.skew.to_bits() == right.skew.to_bits()
}

fn convert_units(units: i32, from_units_per_em: u16, to_units_per_em: u16) -> i32 {
    let product = i64::from(units) * i64::from(to_units_per_em);
    let divisor = i64::from(from_units_per_em);
    ((product.abs() + divisor / 2) / divisor * product.signum()) as i32
}

// @INVARIANT The product, its rounding and its sign are those of `Fixed::mul_div` by 64 in `GlyphMetrics::advance_width`,
// and the round is that of the `* 64` of its `f32`, so every advance equals the one skrifa measures at the size. Below
// `1 << 24` the bits of the `16.16` advance are an exact `f32`, and that round is an integer add and shift
// @PERF `Fixed::mul_div` stays out of line with a 64-bit division, and `f32::round` is a call to `roundf` on this target
#[inline]
fn scale_advance(scale: Fixed, units: i32) -> i32 {
    let divisor = UNITS_PER_PX_26_6 as u64;
    let product = u64::from(scale.to_bits().unsigned_abs()) * u64::from(units.unsigned_abs());
    let magnitude = ((product + divisor / 2) / divisor) as i32;
    let bits = if (scale.to_bits() < 0) != (units < 0) {
        magnitude.wrapping_neg()
    } else {
        magnitude
    };
    if (0..1 << f32::MANTISSA_DIGITS).contains(&bits) {
        (bits + (1 << (FIXED_TO_26_6_SHIFT - 1))) >> FIXED_TO_26_6_SHIFT
    } else {
        (Fixed::from_bits(bits).to_f32() * UNITS_PER_PX_26_6 as f32).round() as i32
    }
}

fn round_underline(decoration: Option<Decoration>) -> LineDecoration {
    let underline = round_decoration(decoration);
    LineDecoration {
        top: underline.top.max(1),
        ..underline
    }
}

fn round_decoration(decoration: Option<Decoration>) -> LineDecoration {
    let decoration = decoration.unwrap_or_default();
    LineDecoration {
        top: -(decoration.offset.round() as i32),
        thickness: (decoration.thickness.round() as i32).max(1),
    }
}

fn quantize_phase(font_size: u16, subpixel_phase: u8) -> u8 {
    let px = font_size & FONT_PX_MASK;
    let phase = subpixel_phase % PHASE_COUNT as u8;
    if px < UNHINTED_FROM_PX {
        phase
    } else if px < ONE_PHASE_FROM_PX {
        phase & 2
    } else {
        0
    }
}

fn render_mask<D: PathData>(mask: &mut Mask<'_, '_, D>, offset: Vector, buffer: &mut Vec<u8>) -> Placement {
    mask.format(Format::Alpha)
        .origin(Origin::TopLeft)
        .offset(offset)
        .render_offset(offset);
    let mut size = 0;
    mask.inspect(|format, width, height| size = format.buffer_size(width, height));
    buffer.clear();
    buffer.resize(size, 0);
    mask.render_into(buffer, None)
}

fn merge_coverage(masks: [(&[u8], Placement); 2], union: &mut Vec<u8>) -> Placement {
    let inked = || masks.iter().filter(|(_, at)| at.width > 0 && at.height > 0);
    let left = inked().map(|(_, at)| at.left).min().unwrap_or_default();
    let top = inked().map(|(_, at)| at.top).min().unwrap_or_default();
    let right = inked().map(|(_, at)| at.left + at.width as i32).max();
    let bottom = inked().map(|(_, at)| at.top + at.height as i32).max();
    let width = (right.unwrap_or(left) - left) as usize;
    let height = (bottom.unwrap_or(top) - top) as usize;
    union.clear();
    union.resize(width * height, 0);
    for (coverage, at) in inked() {
        let x = (at.left - left) as usize;
        for (row, line) in coverage.chunks_exact(at.width as usize).enumerate() {
            let start = ((at.top - top) as usize + row) * width + x;
            for (target, &value) in union[start..start + line.len()].iter_mut().zip(line) {
                *target = (*target).max(value);
            }
        }
    }
    Placement {
        left,
        top,
        width: width as u32,
        height: height as u32,
    }
}

fn crop_to_ink(bytes: &[u8], placement: Placement, ink: &mut Vec<u8>) -> GlyphBitmap {
    ink.clear();
    let width = placement.width as usize;
    let mut bounds: Option<[usize; 4]> = None;
    for (index, _) in bytes.iter().enumerate().filter(|&(_, &coverage)| coverage != 0) {
        let (x, y) = (index % width, index / width);
        let [min_x, min_y, max_x, max_y] = bounds.unwrap_or([x, y, x, y]);
        bounds = Some([min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y)]);
    }
    let Some([min_x, min_y, max_x, max_y]) = bounds else {
        return GlyphBitmap::default();
    };
    for y in min_y..=max_y {
        ink.extend_from_slice(&bytes[y * width + min_x..=y * width + max_x]);
    }
    GlyphBitmap {
        bearing_x: (placement.left + min_x as i32) as i16,
        bearing_y: -(placement.top + min_y as i32) as i16,
        width: (max_x - min_x + 1) as u16,
        height: (max_y - min_y + 1) as u16,
        atlas_offset: 0,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::gpu_primitive::GpuPrimitive;
    use crate::layout::{ClipRect, LayoutSolver, MAX_DRAWN_VIEW_AREAS};
    use crate::scroll::ScrollStates;
    use nak_ui::Style;

    const ASCII_FIRST: u32 = 0x20;
    const ASCII_LAST: u32 = 0x7E;
    const SMALL_PAGE_BYTES: u32 = 4096;
    const SMALL_PAGE_FRAMES: u64 = 40;
    const INTER_REGULAR_FILE: usize = 0;
    const CASCADIA_MONO_FILE: usize = 4;
    const BOX_DRAWING_BLOCK: u32 = 0x2500;
    const BLOCK_ELEMENTS_BLOCK: u32 = 0x2580;
    const CJK_FIRST: u32 = 0x4E00;
    const CJK_BLOCKS: u32 = 164;
    const TTC_HEADER_BYTES: usize = 12;
    const SFNT_HEADER_BYTES: usize = 12;
    const TABLE_RECORD_BYTES: usize = 16;
    const CMAP_PLATFORM_WINDOWS: u16 = 3;
    const CMAP_ENCODING_FULL: u16 = 10;
    const CMAP_FORMAT_SEGMENTED: u16 = 12;
    const CMAP_HEADER_BYTES: u32 = 12;
    const CMAP_SUBTABLE_HEADER_BYTES: u32 = 16;
    const CMAP_GROUP_BYTES: u32 = 12;
    const UNMAPPED_PLANE_FIRST: u32 = 0x1_0000;
    const TINY_FONT_PX: u16 = 3;
    const TINY_VIEW: [i32; 2] = [8, 4];
    const TINY_BOX_COLOR: u32 = 0xCDD6_F4FF;

    impl GlyphCache {
        pub(crate) fn cursor(&self) -> u32 {
            self.pages.staged[self.pages.current].cursor
        }

        pub(crate) fn count_baked_glyphs(&self) -> usize {
            let tables = self.sizes.iter().flatten();
            let blocks = tables
                .flat_map(|table| std::iter::once(&table.ascii).chain(table.blocks.iter().map(|(_, block)| &**block)));
            (blocks.flatten().flatten())
                .filter(|glyph| glyph.atlas_offset != UNBAKED.atlas_offset)
                .count()
        }
    }

    impl HostFonts {
        /// The fonts of a machine with no fonts of the system, so a test draws the same on every machine.
        pub(crate) fn with_empty_system() -> Self {
            Self::with_system(GLYPH_PAGE_BYTES, create_empty_system())
        }
    }

    impl SystemFont {
        pub(crate) fn map_to_inter_capitals(codepoints: &[u32]) -> Self {
            let inter = read_font_file(INTER_REGULAR_FILE);
            let charmap = FontRef::new(inter).unwrap().charmap();
            let groups: Vec<u8> = (codepoints.iter().enumerate())
                .flat_map(|(index, &codepoint)| {
                    let capital = char::from(b'A' + (index % 26) as u8);
                    let glyph = charmap.map(capital).unwrap().to_u32();
                    [codepoint, codepoint, glyph].map(u32::to_be_bytes)
                })
                .flatten()
                .collect();
            let mut font = inter.to_vec();
            font.resize(font.len().next_multiple_of(4), 0);
            let cmap_at = font.len();
            font.extend(
                [0u16, 1, CMAP_PLATFORM_WINDOWS, CMAP_ENCODING_FULL]
                    .map(u16::to_be_bytes)
                    .as_flattened(),
            );
            font.extend(CMAP_HEADER_BYTES.to_be_bytes());
            font.extend([CMAP_FORMAT_SEGMENTED, 0].map(u16::to_be_bytes).as_flattened());
            let subtable_bytes = CMAP_SUBTABLE_HEADER_BYTES + groups.len() as u32;
            let group_count = groups.len() as u32 / CMAP_GROUP_BYTES;
            font.extend([subtable_bytes, 0, group_count].map(u32::to_be_bytes).as_flattened());
            font.extend(groups);
            let table_count = usize::from(u16::from_be_bytes([font[4], font[5]]));
            let record = (0..table_count)
                .map(|table| SFNT_HEADER_BYTES + table * TABLE_RECORD_BYTES)
                .find(|&record| &font[record..record + 4] == b"cmap")
                .unwrap();
            let cmap_bytes = (font.len() - cmap_at) as u32;
            font[record + 8..record + 12].copy_from_slice(&(cmap_at as u32).to_be_bytes());
            font[record + 12..record + 16].copy_from_slice(&cmap_bytes.to_be_bytes());
            Self {
                bytes: Box::leak(font.into_boxed_slice()),
                index: 0,
                is_emboldened: false,
                skew: 0.0,
            }
        }
    }

    struct BakedGlyphs {
        fonts: HostFonts,
        glyph_pages: Vec<u8>,
    }

    impl BakedGlyphs {
        fn new(page_bytes: u32) -> Self {
            Self::with_fonts(HostFonts::with_system(page_bytes, create_empty_system()))
        }

        fn with_system(find_system_font: SystemQuery) -> Self {
            Self::with_fonts(HostFonts::with_system(GLYPH_PAGE_BYTES, find_system_font))
        }

        fn with_fonts(fonts: HostFonts) -> Self {
            Self {
                glyph_pages: vec![0; 2 * fonts.glyphs.pages.page_bytes as usize],
                fonts,
            }
        }

        fn measure(&mut self, ch: char, font_size: u16) -> i32 {
            self.fonts.metrics.find_size(font_size).measure_advance_26_6(ch)
        }

        fn bake(&mut self, ch: char, font_size: u16, phase: u8) -> Option<(GlyphBitmap, Vec<u8>)> {
            let glyph = self.fonts.glyphs.find_glyph(ch, font_size, phase)?;
            self.fonts.glyphs.write_staged(&mut self.glyph_pages);
            let len = usize::from(glyph.width) * usize::from(glyph.height);
            let start = glyph.atlas_offset as usize;
            Some((glyph, self.glyph_pages[start..start + len].to_vec()))
        }
    }

    fn create_counted_system(
        answer: impl Fn(u32, FaceStyle) -> Option<SystemFont> + 'static,
    ) -> (SystemQuery, Rc<Cell<usize>>) {
        let queries = Rc::new(Cell::new(0));
        let counted = Rc::clone(&queries);
        let system = Box::new(move |codepoint, style| {
            counted.set(counted.get() + 1);
            answer(codepoint, style)
        });
        (system, queries)
    }

    fn create_empty_system() -> SystemQuery {
        Box::new(|_, _| None)
    }

    fn answer_with_embedded_font(codepoint: u32, style: FaceStyle) -> Option<SystemFont> {
        let file = if style.is_mono {
            INTER_REGULAR_FILE
        } else {
            CASCADIA_MONO_FILE
        };
        let bytes = read_font_file(file);
        FontRef::new(bytes).ok()?.charmap().map(codepoint)?;
        Some(SystemFont {
            bytes,
            index: 0,
            is_emboldened: false,
            skew: 0.0,
        })
    }

    fn collect_cascadia_only_codepoints() -> Vec<u32> {
        let inter = read_face(0).font.charmap();
        let cascadia = read_face(FONT_MONO).font.charmap();
        (cascadia.mappings().map(|(codepoint, _)| codepoint))
            .filter(|&codepoint| inter.map(codepoint).is_none())
            .filter(|&codepoint| !char::from_u32(codepoint).is_some_and(char::is_control))
            .collect()
    }

    fn find_cascadia_only_char(block: u32) -> char {
        let codepoint = (collect_cascadia_only_codepoints().into_iter())
            .find(|&codepoint| codepoint >> BLOCK_SHIFT == block >> BLOCK_SHIFT)
            .unwrap();
        char::from_u32(codepoint).unwrap()
    }

    fn build_collection(fonts: [&[u8]; 2]) -> Vec<u8> {
        let read_u16 = |bytes: &[u8], at: usize| usize::from(u16::from_be_bytes([bytes[at], bytes[at + 1]]));
        let read_u32 = |bytes: &[u8], at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let directory_bytes = |font: &[u8]| SFNT_HEADER_BYTES + read_u16(font, 4) * TABLE_RECORD_BYTES;
        let header_bytes = TTC_HEADER_BYTES + 4 * fonts.len();
        let mut collection = b"ttcf".to_vec();
        collection.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        collection.extend_from_slice(&(fonts.len() as u32).to_be_bytes());
        let mut directory_at = header_bytes;
        for font in fonts {
            collection.extend_from_slice(&(directory_at as u32).to_be_bytes());
            directory_at += directory_bytes(font);
        }
        let mut tables = Vec::new();
        for font in fonts {
            let mut directory = font[..directory_bytes(font)].to_vec();
            for record in (SFNT_HEADER_BYTES..directory.len()).step_by(TABLE_RECORD_BYTES) {
                let [offset, len] = [read_u32(font, record + 8), read_u32(font, record + 12)];
                let moved = directory_at + tables.len();
                directory[record + 8..record + 12].copy_from_slice(&(moved as u32).to_be_bytes());
                tables.extend_from_slice(&font[offset..offset + len]);
                tables.resize(tables.len().next_multiple_of(4), 0);
            }
            collection.extend_from_slice(&directory);
        }
        collection.extend_from_slice(&tables);
        collection
    }

    fn calculate_row_centroid_x(glyph: GlyphBitmap, bitmap: &[u8], row: usize) -> f64 {
        let width = usize::from(glyph.width);
        let line = &bitmap[row * width..(row + 1) * width];
        let coverage: f64 = line.iter().map(|&value| f64::from(value)).sum();
        let weighted_columns: f64 = (line.iter().enumerate())
            .map(|(column, &value)| f64::from(value) * (column as f64 + 0.5))
            .sum();
        weighted_columns / coverage
    }

    fn calculate_ink_centroid_x(glyph: GlyphBitmap, bitmap: &[u8]) -> f64 {
        let width = usize::from(glyph.width);
        let coverage: f64 = bitmap.iter().map(|&value| f64::from(value)).sum();
        let weighted_columns: f64 = (bitmap.iter().enumerate())
            .map(|(index, &value)| f64::from(value) * ((index % width) as f64 + 0.5))
            .sum();
        f64::from(glyph.bearing_x) + weighted_columns / coverage
    }

    fn collect_test_chars() -> Vec<char> {
        (ASCII_FIRST..=ASCII_LAST)
            .chain(0x391..=0x3A9)
            .chain(ICON_FIRST..ICON_FIRST + HOST_ICON_COUNT)
            .filter_map(char::from_u32)
            .collect()
    }

    // Catches a bitmap cut past its ink or short of it, which draws a blank row or column or clips a stem
    #[test]
    fn every_bitmap_has_ink_on_all_four_edges_and_the_space_has_none() {
        let mut glyphs = BakedGlyphs::new(GLYPH_PAGE_BYTES);
        for font_size in [12, 16, 27, 28, 40] {
            for ch in collect_test_chars() {
                let (glyph, bitmap) = glyphs.bake(ch, font_size, 1).unwrap();
                if ch == ' ' {
                    assert_eq!((glyph.width, glyph.height), (0, 0));
                    continue;
                }
                let width = usize::from(glyph.width);
                let rows: Vec<&[u8]> = bitmap.chunks_exact(width).collect();
                let has_ink = |row: &&[u8]| row.iter().any(|&value| value != 0);
                assert!(
                    has_ink(&rows[0]) && has_ink(&rows[rows.len() - 1]),
                    "{ch:?} at {font_size} px has an empty first or last row"
                );
                assert!(
                    rows.iter().any(|row| row[0] != 0) && rows.iter().any(|row| row[width - 1] != 0),
                    "{ch:?} at {font_size} px has an empty first or last column"
                );
            }
        }
    }

    // Catches a character that no font has and draws nothing or a stray glyph in place of the tofu
    #[test]
    fn a_character_no_font_has_draws_the_notdef_box_of_the_face() {
        let mut glyphs = BakedGlyphs::with_system(create_empty_system());
        let (hole, hole_bitmap) = glyphs.bake('\u{0378}', 16, 0).unwrap();
        let (missing, missing_bitmap) = glyphs.bake('\u{4E00}', 16, 0).unwrap();
        assert!(missing.width > 0 && missing.height > 0);
        assert_eq!(
            (missing.bearing_x, missing.bearing_y, missing.width, missing.height),
            (hole.bearing_x, hole.bearing_y, hole.width, hole.height)
        );
        assert_eq!(missing_bitmap, hole_bitmap);
        let advance = glyphs.fonts.metrics.find_size(16).measure_advance_26_6('\u{4E00}');
        assert!(advance > 0);
    }

    // Catches a phase that rasterizes at the pen of phase 0, which moves the text by whole pixels as it scrolls sideways
    #[test]
    fn phase_3_of_h_moves_its_ink_three_quarters_of_a_pixel_right_and_keeps_its_coverage() {
        let mut glyphs = BakedGlyphs::new(GLYPH_PAGE_BYTES);
        let (phase_0, bitmap_0) = glyphs.bake('H', 16, 0).unwrap();
        let (phase_3, bitmap_3) = glyphs.bake('H', 16, 3).unwrap();
        let coverage = |bitmap: &[u8]| bitmap.iter().map(|&value| f64::from(value)).sum::<f64>();
        let [coverage_0, coverage_3] = [coverage(&bitmap_0), coverage(&bitmap_3)];
        assert!(
            (coverage_3 - coverage_0).abs() <= coverage_0 * 0.02,
            "the H coverage went from {coverage_0} to {coverage_3}"
        );
        let shift = calculate_ink_centroid_x(phase_3, &bitmap_3) - calculate_ink_centroid_x(phase_0, &bitmap_0);
        assert!(
            (0.6..=0.9).contains(&shift),
            "the H ink moved {shift} px from phase 0 to phase 3"
        );
    }

    // Catches an icon drawn off its one em box, which overlaps the label beside it or sits off the baseline
    #[test]
    fn the_icons_keep_their_ink_inside_the_one_em_icon_box() {
        let mut glyphs = BakedGlyphs::new(GLYPH_PAGE_BYTES);
        for icon in (ICON_FIRST..ICON_FIRST + HOST_ICON_COUNT).filter_map(char::from_u32) {
            assert_eq!(glyphs.fonts.metrics.find_size(16).measure_advance_26_6(icon), 16 * 64);
            for phase in 0..PHASE_COUNT as u8 {
                let (glyph, _) = glyphs.bake(icon, 16, phase).unwrap();
                assert!(glyph.width > 0 && glyph.height > 0, "{glyph:?}");
                assert!(
                    glyph.bearing_y <= 14 && i32::from(glyph.height) - i32::from(glyph.bearing_y) <= 2,
                    "{icon:?} phase {phase} {glyph:?} leaves the icon box vertically"
                );
                assert!(
                    glyph.bearing_x >= 0 && i32::from(glyph.bearing_x) + i32::from(glyph.width) <= 16,
                    "{icon:?} phase {phase} {glyph:?} leaves the icon box horizontally"
                );
            }
        }
    }

    // Catches a size that keeps a phase the rule drops, which bakes up to four bitmaps where one or two are drawn
    #[test]
    fn text_below_28_px_keeps_four_phases_from_28_px_two_and_from_40_px_one() {
        let mut glyphs = BakedGlyphs::new(GLYPH_PAGE_BYTES);
        let mut count_offsets = |font_size| {
            let mut offsets: Vec<u32> = (0..PHASE_COUNT as u8)
                .map(|phase| glyphs.bake('o', font_size, phase).unwrap().0.atlas_offset)
                .collect();
            offsets.dedup();
            offsets.len()
        };
        assert_eq!([27, 28, 39, 40, 41].map(&mut count_offsets), [4, 2, 2, 1, 1]);
    }

    // Catches an advance off the one skrifa measures at its size, from a scale or a rounding other than skrifa's, a size
    // between two whole pixels measured at a whole one, a block of a face filled from the wrong first codepoint, or an icon
    // that is not one em wide
    #[test]
    fn every_advance_equals_the_one_skrifa_measures_at_its_size() {
        let mut metrics = HostFonts::with_system(GLYPH_PAGE_BYTES, create_empty_system()).metrics;
        for face_bits in (0..FACE_COUNT as u16).map(|face| face << FACE_SHIFT) {
            let face = read_face(face_bits);
            let charmap = face.font.charmap();
            let codepoints: Vec<u32> = (charmap.mappings().map(|(codepoint, _)| codepoint))
                .filter(|&codepoint| codepoint != u32::from('\r'))
                .chain(ICON_FIRST..ICON_FIRST + HOST_ICON_COUNT)
                .chain([0x4E00, 0xE0001, 0x10FFFF])
                .collect();
            let whole_sizes = [1, 6, 12, 14, 16, 23, 28, 40, 97, 255, 256, 300, 1023].map(|px| px * 64);
            let fractional_sizes = [65, 13 * 64 + 26, 16 * 64 + 1, 27 * 64 + 32, 1022 * 64 + 63];
            for px_26_6 in whole_sizes.into_iter().chain(fractional_sizes) {
                let ppem = px_26_6 as f32 / UNITS_PER_PX_26_6 as f32;
                let advances = (face.font).glyph_metrics(Size::new(ppem), &face.location);
                let font_size = face_bits | ((px_26_6 + 32) >> 6) as u16;
                let is_whole = px_26_6 % 64 == 0;
                let size = if is_whole {
                    metrics.find_size(font_size)
                } else {
                    metrics.find_fractional_size(font_size, px_26_6)
                };
                for &codepoint in &codepoints {
                    let is_icon = codepoint.wrapping_sub(ICON_FIRST) < HOST_ICON_COUNT;
                    let expected = if is_icon {
                        px_26_6 as i32
                    } else {
                        let glyph_id = charmap.map(codepoint).unwrap_or(GlyphId::NOTDEF);
                        let advance_px = advances.advance_width(glyph_id).unwrap_or_default();
                        (advance_px * UNITS_PER_PX_26_6 as f32).round() as i32
                    };
                    let icon_slack = i32::from(is_icon && !is_whole);
                    let ch = char::from_u32(codepoint).unwrap();
                    let advance = size.measure_advance_26_6(ch);
                    assert!(
                        (advance - expected).abs() <= icon_slack,
                        "{ch:?} in face {face_bits:#06x} at {px_26_6} in 26.6: {advance} {expected}"
                    );
                }
            }
        }
    }

    // Catches a block of a face that keeps 128 advances while the face maps none of its codepoints, which lets a guest grow
    // the advances of the faces by every block of Unicode
    #[test]
    fn a_codepoint_of_a_block_the_face_maps_nowhere_measures_as_notdef_and_keeps_no_block() {
        let mut metrics = HostFonts::with_system(GLYPH_PAGE_BYTES, create_empty_system()).metrics;
        for face_bits in (0..FACE_COUNT as u16).map(|face| face << FACE_SHIFT) {
            let size = metrics.find_size(face_bits | 16);
            assert_eq!(size.measure_advance_26_6('\u{10FFFF}'), size.notdef);
            let block = &FACE_ADVANCES[calculate_face_index(face_bits)].get().unwrap()[0x10FFFF >> BLOCK_SHIFT];
            assert_eq!(block.get(), Some(&None));
        }
    }

    // Catches metrics that keep every block of every size, which let a guest that makes its sizes first and measures
    // every block of Unicode in each of them after grow the metrics of the Host, a limit that stays reached in the sizes
    // already made, which measures every new block of them on every use, and metrics that keep every size
    #[test]
    fn the_blocks_of_every_size_and_the_sizes_stay_inside_their_limits_with_cjk_text_in_many_sizes() {
        let mut fonts = HostFonts::with_system(GLYPH_PAGE_BYTES, create_empty_system());
        let count_blocks = |metrics: &TextMetrics| {
            (metrics.sizes.iter().flatten())
                .map(|size| size.blocks.iter().flatten().count())
                .sum::<usize>()
        };
        let metrics = &mut fonts.metrics;
        for px in 1..=64 {
            metrics.find_size(px);
        }
        let mut px = 0;
        while metrics.kept_blocks.get() <= KEPT_BLOCKS {
            px += 1;
            let size = metrics.find_size(px);
            for block in 0..CJK_BLOCKS {
                size.measure_advance_26_6(char::from_u32(CJK_FIRST + (block << BLOCK_SHIFT)).unwrap());
            }
        }
        assert_eq!(count_blocks(metrics), KEPT_BLOCKS as usize);
        let last = char::from_u32(CJK_FIRST + ((CJK_BLOCKS - 1) << BLOCK_SHIFT) + 1).unwrap();
        let mut fresh = HostFonts::with_system(GLYPH_PAGE_BYTES, create_empty_system()).metrics;
        let at_the_limit = metrics.sizes[calculate_size_index(px)].as_mut().unwrap();
        assert_eq!(
            at_the_limit.measure_advance_26_6(last),
            fresh.find_size(px).measure_advance_26_6(last)
        );
        metrics.find_size(1).measure_advance_26_6(last);
        assert_eq!(count_blocks(metrics), KEPT_BLOCKS as usize);
        fonts.start_frame(1, None);
        assert_eq!(count_blocks(&fonts.metrics), 0);
        fonts.metrics.find_size(1).measure_advance_26_6(last);
        assert_eq!(count_blocks(&fonts.metrics), 1);
        let mut metrics = HostFonts::with_system(GLYPH_PAGE_BYTES, create_empty_system()).metrics;
        for px in 1..=300 {
            metrics.find_size(px);
        }
        assert_eq!(metrics.sizes.iter().flatten().count(), 300 - usize::from(KEPT_SIZES));
    }

    // Catches a size between two whole pixels that the limits of the metrics leave out, which lets a guest that drags a
    // track through thousands of sizes, or measures every block in each of them, grow the metrics past their limits
    #[test]
    fn a_drag_through_sizes_between_two_whole_pixels_stays_inside_the_limits_of_the_metrics() {
        let mut fonts = HostFonts::with_system(GLYPH_PAGE_BYTES, create_empty_system());
        let count_blocks_per_table = |metrics: &TextMetrics| {
            let sizes = metrics.fractional_sizes.iter().flatten();
            let tables = sizes.flat_map(|sizes| sizes.iter().flatten());
            tables
                .map(|table| table.blocks.iter().flatten().count())
                .collect::<Vec<_>>()
        };
        let fractional_sizes = (16 * 64..48 * 64).filter(|px_26_6| px_26_6 % 64 != 0);
        let drag_count = fractional_sizes.clone().count();
        for (frame, px_26_6) in fractional_sizes.clone().chain(fractional_sizes).enumerate() {
            fonts.start_frame(frame as u64, None);
            let size = fonts
                .metrics
                .find_fractional_size(((px_26_6 + 32) >> 6) as u16, px_26_6);
            for block in (0..CJK_BLOCKS).filter(|_| frame >= drag_count) {
                size.measure_advance_26_6(char::from_u32(CJK_FIRST + (block << BLOCK_SHIFT)).unwrap());
            }
            let blocks_per_table = count_blocks_per_table(&fonts.metrics);
            assert!(blocks_per_table.len() <= usize::from(KEPT_SIZES), "{frame}");
            assert!(
                blocks_per_table.iter().sum::<usize>() <= KEPT_BLOCKS as usize,
                "{frame}"
            );
        }
    }

    // Catches emoji and CJK extensions measured on the cold path, and an index of blocks that grows past 16 KiB
    #[test]
    fn text_under_u40000_measures_from_the_table_of_its_size_and_text_past_it_keeps_the_index_short() {
        let mut metrics = HostFonts::with_empty_system().metrics;
        let size = metrics.find_size(16);
        for ch in ['\u{1F600}', '\u{20000}', '\u{3FFFD}'] {
            let advance = size.measure_advance_26_6(ch);
            let codepoint = u32::from(ch);
            let block = size.blocks[(codepoint >> BLOCK_SHIFT) as usize].as_ref().unwrap();
            assert_eq!(block[codepoint as usize % BLOCK_CODEPOINTS], advance);
        }
        size.measure_advance_26_6('\u{E0100}');
        assert!(size.blocks.capacity() <= CACHED_BLOCK_END as usize);
    }

    // Catches glyph tables that grow past their budget, which lets a guest that draws a new size or block in every glyph
    // fill the memory of the Host while the page stays almost empty, a full budget that asks for no flip, and a glyph with
    // no ink that flips a page or asks for a redraw
    #[test]
    fn the_glyph_tables_stay_inside_their_budget_and_a_full_budget_hands_over_like_a_full_page() {
        let budget = GLYPH_TABLE_BYTES + GLYPH_BLOCK_BYTES;
        let fallback = Rc::new(RefCell::new(FallbackState::new(create_empty_system())));
        let mut cache = GlyphCache::new(GLYPH_PAGE_BYTES, budget, fallback);
        let [mut flips, mut missing] = [0, 0];
        for frame in 0..20 {
            cache.start_frame(frame, None);
            for px in 10..20 {
                let epoch = cache.epoch();
                let glyph = cache.find_glyph('α', px, 0);
                assert!(
                    cache.table_bytes <= budget,
                    "{} bytes at frame {frame}",
                    cache.table_bytes
                );
                flips += usize::from(cache.epoch() != epoch);
                missing += usize::from(glyph.is_none());
            }
            assert!(cache.has_missing_glyphs());
            let epoch = cache.epoch();
            let space = cache.find_glyph(' ', 500, 0).unwrap();
            assert_eq!([space.width, space.height], [0, 0]);
            assert_eq!(cache.epoch(), epoch);
            assert!(cache.table_bytes <= budget);
        }
        assert_eq!([flips, missing], [10, 175]);
    }

    // Catches a flip that rewrites a page a frame in flight still reads, a glyph placed past the live page or outside its
    // cursor, and a flip that keeps a glyph of the old page
    #[test]
    fn many_flips_of_small_pages_place_every_glyph_in_the_live_page_with_the_bytes_of_a_fresh_cache() {
        let mut small = BakedGlyphs::new(SMALL_PAGE_BYTES);
        let mut fresh = BakedGlyphs::new(GLYPH_PAGE_BYTES);
        let chars: Vec<char> = ('A'..='Z').chain('a'..='z').collect();
        let mut flip_frames = Vec::new();
        let mut missing_frames = 0;
        for frame in 1..=SMALL_PAGE_FRAMES {
            small.fonts.glyphs.start_frame(frame, None);
            let font_size = 12 + (frame % 9) as u16;
            for (index, &ch) in chars.iter().enumerate() {
                let phase = (index % PHASE_COUNT) as u8;
                let epoch = small.fonts.glyphs.epoch();
                let Some((glyph, bitmap)) = small.bake(ch, font_size, phase) else {
                    assert!(small.fonts.glyphs.has_missing_glyphs());
                    missing_frames += 1;
                    break;
                };
                if small.fonts.glyphs.epoch() != epoch {
                    flip_frames.push(frame);
                }
                let page = small.fonts.glyphs.pages.current as u32;
                let len = u32::from(glyph.width) * u32::from(glyph.height);
                assert!(
                    glyph.atlas_offset >= page * SMALL_PAGE_BYTES
                        && glyph.atlas_offset + len <= page * SMALL_PAGE_BYTES + small.fonts.glyphs.cursor(),
                    "{ch:?} at {font_size} px lands at {} outside page {page} and its cursor",
                    glyph.atlas_offset
                );
                let (fresh_glyph, fresh_bitmap) = fresh.bake(ch, font_size, phase).unwrap();
                assert_eq!(
                    (glyph.bearing_x, glyph.bearing_y, glyph.width, glyph.height),
                    (
                        fresh_glyph.bearing_x,
                        fresh_glyph.bearing_y,
                        fresh_glyph.width,
                        fresh_glyph.height
                    )
                );
                assert_eq!(bitmap, fresh_bitmap, "{ch:?} at {font_size} px phase {phase}");
            }
        }
        assert!(flip_frames.len() >= 5, "flips at frames {flip_frames:?}");
        assert!(missing_frames > 0, "no frame filled both pages");
        for pair in flip_frames.windows(2) {
            assert!(
                pair[1] >= pair[0] + FLIP_FRAME_DISTANCE,
                "flips at frames {flip_frames:?}"
            );
        }
    }

    // Catches a second flip within two frames, which rewrites the page the last frame still reads, and glyphs that
    // stay missing after the frames in flight finished
    #[test]
    fn a_second_flip_waits_two_frames_and_the_glyphs_it_left_out_come_back() {
        let mut glyphs = BakedGlyphs::new(SMALL_PAGE_BYTES);
        let fill_page = |glyphs: &mut BakedGlyphs| {
            let epoch = glyphs.fonts.glyphs.epoch();
            (40..400).find_map(|font_size| match glyphs.bake('W', font_size, 0) {
                None => Some(false),
                Some(_) if glyphs.fonts.glyphs.epoch() != epoch => Some(true),
                Some(_) => None,
            })
        };
        glyphs.fonts.glyphs.start_frame(1, None);
        assert_eq!(fill_page(&mut glyphs), Some(true));
        assert_eq!(glyphs.fonts.glyphs.epoch(), 1);
        glyphs.fonts.glyphs.start_frame(2, None);
        assert_eq!(fill_page(&mut glyphs), Some(false));
        assert!(glyphs.fonts.glyphs.has_missing_glyphs());
        assert_eq!(glyphs.fonts.glyphs.epoch(), 1);
        glyphs.fonts.glyphs.start_frame(3, None);
        assert!(!glyphs.fonts.glyphs.has_missing_glyphs());
        assert_eq!(fill_page(&mut glyphs), Some(true));
        assert_eq!(glyphs.fonts.glyphs.epoch(), 2);
    }

    // Catches a flip inside a text that clears the largest ink of its size, so the text charges its wide glyph at the
    // square of its font size
    #[test]
    fn a_flip_inside_a_text_keeps_the_largest_ink_of_its_size() {
        let fallback = Rc::new(RefCell::new(FallbackState::new(create_empty_system())));
        let mut fonts = Fonts {
            metrics: TextMetrics::new(Rc::clone(&fallback)),
            glyphs: GlyphCache::new(GLYPH_PAGE_BYTES, GLYPH_TABLE_BYTES + GLYPH_BLOCK_BYTES, fallback),
        };
        fonts.glyphs.start_frame(1, None);
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0);
        let stacked = Style::new().overlay().expand_w().expand_h();
        ui.container(Style::new().expand_w().expand_h(), |ui| {
            for _ in 1..MAX_DRAWN_VIEW_AREAS {
                ui.container(stacked.bg(TINY_BOX_COLOR), |_| {});
            }
            ui.container(Style::new().overlay().w(7).h(3).bg(TINY_BOX_COLOR), |_| {});
            ui.text(
                stacked.font_size(TINY_FONT_PX).text_color(TINY_BOX_COLOR),
                "\u{2030}\u{3B9}",
            );
        });
        let mut primitives = vec![GpuPrimitive::default(); 128];
        let solved = solver.solve(
            ClipRect::from_viewport(0, 0, TINY_VIEW[0], TINY_VIEW[1]),
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut fonts,
            &mut primitives,
        );
        let em_area = u64::from(TINY_FONT_PX) * u64::from(TINY_FONT_PX);
        assert_eq!(fonts.glyphs.epoch(), 1);
        assert!(fonts.glyphs.largest_ink_area(TINY_FONT_PX) > em_area);
        assert_eq!(solved.dropped_primitives, 1);
        assert!(solved.is_past_pixel_budget);
    }

    // Catches a bake that leaves the largest ink of its size behind, and a largest ink that outlives a flip
    #[test]
    fn the_largest_ink_of_a_size_follows_its_widest_glyph_until_a_flip() {
        let mut glyphs = BakedGlyphs::new(SMALL_PAGE_BYTES);
        glyphs.fonts.glyphs.start_frame(1, None);
        let (wide, _) = glyphs.bake('W', 40, 0).unwrap();
        glyphs.bake('i', 40, 0).unwrap();
        let wide_area = u64::from(wide.width) * u64::from(wide.height);
        assert!(wide_area > 0);
        assert_eq!(glyphs.fonts.glyphs.largest_ink_area(40), wide_area);
        assert_eq!(glyphs.fonts.glyphs.largest_ink_area(41), 0);
        let epoch = glyphs.fonts.glyphs.epoch();
        let flipped_at = (41..400).find(|&font_size| {
            glyphs.bake('W', font_size, 0).unwrap();
            glyphs.fonts.glyphs.epoch() != epoch
        });
        assert!(flipped_at.is_some());
        assert_eq!(glyphs.fonts.glyphs.largest_ink_area(40), 0);
    }

    // Catches a glyph larger than a page that flips the pages on every frame, which drops every other glyph of the window
    #[test]
    fn a_glyph_larger_than_a_page_draws_nothing_and_flips_no_page() {
        let mut glyphs = BakedGlyphs::new(SMALL_PAGE_BYTES);
        glyphs.fonts.glyphs.start_frame(1, None);
        let (glyph, _) = glyphs.bake('W', 200, 0).unwrap();
        assert_eq!((glyph.width, glyph.height), (0, 0));
        assert_eq!(glyphs.fonts.glyphs.epoch(), 0);
        assert!(!glyphs.fonts.glyphs.has_missing_glyphs());
    }

    // Catches a style bit that keeps the regular face, a mono face with one advance per character, and a bold or italic
    // mono that takes the regular weight or the upright file
    #[test]
    fn every_style_picks_a_separate_face_and_the_mono_faces_keep_one_advance() {
        let mut glyphs = BakedGlyphs::new(GLYPH_PAGE_BYTES);
        let faces = [
            0,
            FONT_BOLD,
            FONT_ITALIC,
            FONT_BOLD | FONT_ITALIC,
            FONT_MONO,
            FONT_MONO | FONT_BOLD,
            FONT_MONO | FONT_ITALIC,
            FONT_MONO | FONT_BOLD | FONT_ITALIC,
        ];
        let bitmaps: Vec<Vec<u8>> = (faces.iter())
            .map(|&face| glyphs.bake('g', face | 16, 0).unwrap().1)
            .collect();
        for (index, bitmap) in bitmaps.iter().enumerate() {
            let others = bitmaps[..index].iter().filter(|other| *other == bitmap);
            assert_eq!(others.count(), 0, "face {index} draws like an earlier face");
        }
        for face in faces {
            let size = glyphs.fonts.metrics.find_size(face | 16);
            let [i, w] = ['i', 'W'].map(|ch| size.measure_advance_26_6(ch));
            assert_eq!(i == w, face & FONT_MONO != 0, "face {face:#06x} gives i {i} and W {w}");
        }
    }

    // Catches an underline above the baseline or a strikethrough below it, a decoration that rounds to no pixel at a small
    // size, and a strikethrough that misses the lowercase letters
    #[test]
    fn the_decorations_of_every_face_sit_below_and_across_the_baseline_and_are_at_least_one_pixel_thick() {
        let mut metrics = HostFonts::new().metrics;
        for face in (0..FACE_COUNT as u16).map(|face| face << FACE_SHIFT) {
            for px in [6, 16, 40] {
                let size = metrics.find_size(face | px);
                let [underline, strikethrough] = [size.underline(), size.strikethrough()];
                assert!(underline.top > 0 && underline.top <= size.line_height() - size.ascent());
                assert!(strikethrough.top < 0 && -strikethrough.top < size.ascent() / 2 + 1);
                assert!(underline.thickness >= 1 && strikethrough.thickness >= 1);
            }
        }
    }

    // Catches a printable ASCII character a face lacks, which the ASCII table of every size returns as the unresolved -1
    #[test]
    fn every_face_maps_every_printable_ascii_character() {
        for face in (0..FACE_COUNT as u16).map(|face| face << FACE_SHIFT) {
            let units = find_face_units(face, 0).as_ref().unwrap();
            for codepoint in ASCII_FIRST..=ASCII_LAST {
                assert_ne!(
                    units[codepoint as usize], UNRESOLVED,
                    "U+{codepoint:04X} in face {face:#06x}"
                );
            }
        }
    }

    // Catches a character the face lacks that keeps the tofu, or takes another advance or bitmap than the font of the
    // system draws it with
    #[test]
    fn a_character_the_face_lacks_measures_and_draws_with_the_font_of_the_system() {
        let (system, queries) = create_counted_system(answer_with_embedded_font);
        let mut glyphs = BakedGlyphs::with_system(system);
        let mut mono = BakedGlyphs::with_system(create_empty_system());
        let ch = find_cascadia_only_char(BOX_DRAWING_BLOCK);
        for px in [16, 40] {
            assert_eq!(glyphs.measure(ch, px), mono.measure(ch, FONT_MONO | px));
            let (glyph, bitmap) = glyphs.bake(ch, px, 0).unwrap();
            let (mono_glyph, mono_bitmap) = mono.bake(ch, FONT_MONO | px, 0).unwrap();
            assert_eq!(
                (glyph.bearing_x, glyph.bearing_y, glyph.width, glyph.height),
                (
                    mono_glyph.bearing_x,
                    mono_glyph.bearing_y,
                    mono_glyph.width,
                    mono_glyph.height
                )
            );
            assert_eq!(bitmap, mono_bitmap, "{ch:?} at {px} px");
        }
        assert_eq!(queries.get(), 1);
    }

    // Catches a block that asks the system for every codepoint it measures, which costs a query per character of a CJK
    // page, and a block that asks with no limit, which lets a guest hold a frame on queries
    #[test]
    fn a_block_asks_once_for_the_codepoints_its_answer_maps_and_at_most_four_times() {
        let (system, queries) = create_counted_system(answer_with_embedded_font);
        let mut glyphs = BakedGlyphs::with_system(system);
        for px in [16, 20] {
            for codepoint in BOX_DRAWING_BLOCK..BOX_DRAWING_BLOCK + BLOCK_CODEPOINTS as u32 {
                glyphs.measure(char::from_u32(codepoint).unwrap(), px);
            }
        }
        assert_eq!(queries.get(), 1);
        let (system, queries) = create_counted_system(|_, _| None);
        let mut glyphs = BakedGlyphs::with_system(system);
        let notdef = glyphs.fonts.metrics.find_size(16).notdef;
        let chars: Vec<char> = (CJK_FIRST..CJK_FIRST + 6).filter_map(char::from_u32).collect();
        for px in [16, 20] {
            for &ch in &chars {
                let advance = glyphs.measure(ch, px);
                assert!(px != 16 || advance == notdef);
                glyphs.bake(ch, px, 0).unwrap();
            }
        }
        assert_eq!(queries.get(), usize::from(MAX_QUERIES_PER_BLOCK));
    }

    // Catches a list of fonts without a limit or under the 254 slots of a block, and a 255th font drawn as another
    #[test]
    fn the_255th_font_of_the_system_measures_and_draws_the_notdef_box_of_the_face() {
        let mut answers = 0u16;
        let mut glyphs = BakedGlyphs::with_system(Box::new(move |_, _| {
            answers += 1;
            Some(SystemFont {
                bytes: read_font_file(CASCADIA_MONO_FILE),
                index: 0,
                is_emboldened: false,
                skew: f32::from(answers) / 1000.0,
            })
        }));
        let slots = usize::from(NO_FONT_SLOT - 1);
        for block in 0..slots as u32 {
            glyphs.measure(
                char::from_u32(UNMAPPED_PLANE_FIRST + (block << BLOCK_SHIFT)).unwrap(),
                16,
            );
        }
        assert_eq!(glyphs.fonts.glyphs.fallback.borrow().fonts.len(), slots);
        let ch = find_cascadia_only_char(BOX_DRAWING_BLOCK);
        let mut empty = BakedGlyphs::with_system(create_empty_system());
        assert_eq!(glyphs.measure(ch, 16), empty.measure(ch, 16));
        let notdef = empty.bake(ch, 16, 0).unwrap();
        let (glyph, bitmap) = glyphs.bake(ch, 16, 0).unwrap();
        assert_eq!(
            (glyph.width, glyph.height, bitmap),
            (notdef.0.width, notdef.0.height, notdef.1)
        );
    }

    // Catches a deferred character that inserts a block of the system or rebuilds the table of its size on each measure
    #[test]
    fn a_deferred_character_measures_notdef_without_a_block_and_its_glyph_waits_for_the_next_frame() {
        let (system, queries) = create_counted_system(answer_with_embedded_font);
        let mut glyphs = BakedGlyphs::with_system(system);
        let mut mono = BakedGlyphs::with_system(create_empty_system());
        let asked = find_cascadia_only_char(BOX_DRAWING_BLOCK);
        let deferred = find_cascadia_only_char(BLOCK_ELEMENTS_BLOCK);
        let inter = read_face(0).font.charmap();
        let mapped = (BLOCK_ELEMENTS_BLOCK..BLOCK_ELEMENTS_BLOCK + BLOCK_CODEPOINTS as u32)
            .find(|&codepoint| inter.map(codepoint).is_some())
            .and_then(char::from_u32)
            .unwrap();
        let unmeasured = (collect_cascadia_only_codepoints().into_iter())
            .find(|&codepoint| {
                ![asked, deferred]
                    .map(|ch| u32::from(ch) >> BLOCK_SHIFT)
                    .contains(&(codepoint >> BLOCK_SHIFT))
            })
            .and_then(char::from_u32)
            .unwrap();
        let find_table_block = |glyphs: &mut BakedGlyphs, ch: char| {
            let blocks = &glyphs.fonts.metrics.find_size(16).blocks;
            let block = blocks
                .get((u32::from(ch) >> BLOCK_SHIFT) as usize)
                .and_then(Option::as_ref);
            block.map(|advances| advances.as_ptr())
        };
        glyphs.fonts.set_query_budget(Some(Duration::ZERO));
        glyphs.fonts.start_frame(1, Some(Duration::ZERO));
        let notdef = glyphs.fonts.metrics.find_size(16).notdef;
        assert_eq!(glyphs.measure(asked, 16), mono.measure(asked, FONT_MONO | 16));
        glyphs.measure(mapped, 16);
        let table_block = find_table_block(&mut glyphs, deferred);
        let kept_blocks = glyphs.fonts.metrics.kept_blocks.get();
        for _ in 0..3 {
            assert_eq!(glyphs.measure(deferred, 16), notdef);
            assert_eq!(glyphs.measure(unmeasured, 16), notdef);
        }
        assert!(table_block.is_some());
        assert_eq!(find_table_block(&mut glyphs, deferred), table_block);
        assert_eq!(find_table_block(&mut glyphs, unmeasured), None);
        assert_eq!(glyphs.fonts.metrics.kept_blocks.get(), kept_blocks);
        let fallback = glyphs.fonts.glyphs.fallback.borrow();
        for ch in [deferred, unmeasured] {
            assert!(fallback.find_block(0, u32::from(ch) >> BLOCK_SHIFT).is_none());
        }
        drop(fallback);
        assert!(glyphs.bake(deferred, 16, 0).is_none());
        assert!(glyphs.fonts.glyphs.has_missing_glyphs());
        assert!(glyphs.fonts.deferred_query_count() > 0);
        assert_eq!(queries.get(), 1);
        glyphs.fonts.start_frame(2, Some(Duration::ZERO));
        assert_eq!(glyphs.fonts.deferred_query_count(), 0);
        assert_eq!(glyphs.measure(deferred, 16), mono.measure(deferred, FONT_MONO | 16));
        assert_eq!(
            glyphs.bake(deferred, 16, 0).unwrap().1,
            mono.bake(deferred, FONT_MONO | 16, 0).unwrap().1
        );
        assert_eq!(queries.get(), 2);
    }

    // Catches a Greek or Latin text, or a control character, that asks the system, which costs every window a query
    #[test]
    fn greek_latin_and_control_characters_ask_the_system_nothing() {
        let (system, queries) = create_counted_system(answer_with_embedded_font);
        let mut glyphs = BakedGlyphs::with_system(system);
        let text = "Καλημέρα κόσμε, ΆΈΉΊΌΎΏ άέήίόύώ ϊϋΐΰ ς. The quick brown fox, €10 → 5 ± 2 «»";
        let controls = (0..0x20).chain(0x7F..0xA0).filter_map(char::from_u32);
        for face in (0..FACE_COUNT as u16).map(|face| face << FACE_SHIFT) {
            for ch in text.chars().chain(controls.clone()) {
                glyphs.measure(ch, face | 16);
                glyphs.bake(ch, face | 16, 0).unwrap();
            }
        }
        assert_eq!(queries.get(), 0);
    }

    // Catches a tab or a `\r` that draws the tofu of the face, a tab with the advance of one space, and a `\r` that moves
    // the text after it, at a fractional size too
    #[test]
    fn a_tab_is_four_empty_spaces_and_a_carriage_return_has_no_width_in_every_face() {
        let mut glyphs = BakedGlyphs::with_system(create_empty_system());
        for face in (0..FACE_COUNT as u16).map(|face| face << FACE_SHIFT) {
            for px in [1, 13, 16, 300] {
                let space = glyphs.measure(' ', face | px);
                assert!(space > 0);
                assert_eq!(glyphs.measure('\t', face | px), 4 * space);
                assert_eq!(glyphs.measure('\r', face | px), 0);
                for ch in ['\t', '\r'] {
                    let (glyph, bitmap) = glyphs.bake(ch, face | px, 0).unwrap();
                    assert_eq!((glyph.width, glyph.height, bitmap.len()), (0, 0, 0), "{ch:?} at {px}");
                }
            }
            let size = glyphs.fonts.metrics.find_fractional_size(face | 13, 13 * 64 + 26);
            let space = size.measure_advance_26_6(' ');
            assert_eq!(size.measure_advance_26_6('\t'), 4 * space);
            assert_eq!(size.measure_advance_26_6('\r'), 0);
        }
    }

    // Catches a size whose block kept a codepoint unresolved before another size resolved it, which measures the -1 of
    // the unresolved codepoint as its advance
    #[test]
    fn a_size_made_before_its_codepoint_resolved_measures_the_resolved_advance() {
        let (system, queries) = create_counted_system(answer_with_embedded_font);
        let mut glyphs = BakedGlyphs::with_system(system);
        let mut mono = BakedGlyphs::with_system(create_empty_system());
        let inter = read_face(0).font.charmap();
        let mapped = (BLOCK_ELEMENTS_BLOCK..BLOCK_ELEMENTS_BLOCK + BLOCK_CODEPOINTS as u32)
            .find(|&codepoint| inter.map(codepoint).is_some())
            .and_then(char::from_u32)
            .unwrap();
        let missing = find_cascadia_only_char(BLOCK_ELEMENTS_BLOCK);
        glyphs.measure(mapped, 16);
        assert_eq!(queries.get(), 0);
        glyphs.measure(missing, 20);
        assert_eq!(queries.get(), 1);
        assert_eq!(glyphs.measure(missing, 16), mono.measure(missing, FONT_MONO | 16));
        assert_eq!(queries.get(), 1);
    }

    // Catches a glyph of a codepoint the face lacks that draws the tofu because no text measured it first
    #[test]
    fn a_glyph_drawn_with_no_measure_before_it_resolves_its_codepoint() {
        let (system, queries) = create_counted_system(answer_with_embedded_font);
        let mut glyphs = BakedGlyphs::with_system(system);
        let mut mono = BakedGlyphs::with_system(create_empty_system());
        let ch = find_cascadia_only_char(BOX_DRAWING_BLOCK);
        assert_eq!(
            glyphs.bake(ch, 16, 0).unwrap().1,
            mono.bake(ch, FONT_MONO | 16, 0).unwrap().1
        );
        assert_eq!(glyphs.measure(ch, 16), mono.measure(ch, FONT_MONO | 16));
        assert_eq!(queries.get(), 1);
    }

    // Catches a conversion of the units of a font of the system that truncates, rounds a half toward zero, or drifts on
    // the way to the units of the face and back
    #[test]
    fn units_convert_between_units_per_em_with_the_half_away_from_zero() {
        assert_eq!(convert_units(500, 1000, 2048), 1024);
        assert_eq!(convert_units(3, 1000, 2048), 6);
        assert_eq!(convert_units(1, 2048, 1000), 0);
        assert_eq!(convert_units(2, 2048, 1000), 1);
        assert_eq!(convert_units(1, 2, 1), 1);
        assert_eq!(convert_units(-1, 2, 1), -1);
        assert_eq!(convert_units(-3, 1000, 2048), -6);
        for units in 0..=2000 {
            assert_eq!(convert_units(convert_units(units, 1000, 2048), 2048, 1000), units);
        }
    }

    // Catches the index of a face inside a collection that is dropped, which draws the first face of the file
    #[test]
    fn the_second_face_of_a_collection_draws_from_that_face() {
        let fonts = [read_font_file(INTER_REGULAR_FILE), read_font_file(CASCADIA_MONO_FILE)];
        let collection: &'static [u8] = Vec::leak(build_collection(fonts));
        let mut glyphs = BakedGlyphs::with_system(Box::new(move |_, _| {
            Some(SystemFont {
                bytes: collection,
                index: 1,
                is_emboldened: false,
                skew: 0.0,
            })
        }));
        let mut mono = BakedGlyphs::with_system(create_empty_system());
        let ch = find_cascadia_only_char(BOX_DRAWING_BLOCK);
        assert_eq!(glyphs.measure(ch, 16), mono.measure(ch, FONT_MONO | 16));
        assert_eq!(
            glyphs.bake(ch, 16, 0).unwrap().1,
            mono.bake(ch, FONT_MONO | 16, 0).unwrap().1
        );
    }

    // Catches an oblique the system asks for that leans the ink left, leaves it upright, or changes the advance
    #[test]
    fn an_oblique_moves_the_top_rows_of_the_ink_right_and_keeps_the_advance() {
        let skewed = |skew| {
            BakedGlyphs::with_system(Box::new(move |codepoint, style| {
                Some(SystemFont {
                    skew,
                    ..answer_with_embedded_font(codepoint, style)?
                })
            }))
        };
        let [mut upright, mut oblique] = [skewed(0.0), skewed(0.25)];
        let ch = find_cascadia_only_char(BOX_DRAWING_BLOCK + 2);
        assert_eq!(oblique.measure(ch, 40), upright.measure(ch, 40));
        let lean = |glyphs: &mut BakedGlyphs| {
            let (glyph, bitmap) = glyphs.bake(ch, 40, 0).unwrap();
            let last = usize::from(glyph.height) - 1;
            let top = calculate_row_centroid_x(glyph, &bitmap, 0);
            let bottom = calculate_row_centroid_x(glyph, &bitmap, last);
            (top - bottom) / last as f64
        };
        let [upright_lean, oblique_lean] = [lean(&mut upright), lean(&mut oblique)];
        assert!(upright_lean.abs() < 0.02, "the upright stem leans {upright_lean}");
        assert!(
            (0.2..=0.3).contains(&oblique_lean),
            "the oblique stem leans {oblique_lean}"
        );
    }

    // Catches a bold the system asks for that leaves the ink or the advance as they are, or widens them by another
    // amount than the 1/24 of the em of FreeType
    #[test]
    fn a_bold_widens_the_coverage_and_the_advance_by_a_24th_of_the_em() {
        let emboldened = |is_emboldened| {
            BakedGlyphs::with_system(Box::new(move |codepoint, style| {
                Some(SystemFont {
                    is_emboldened,
                    ..answer_with_embedded_font(codepoint, style)?
                })
            }))
        };
        let [mut regular, mut bold] = [emboldened(false), emboldened(true)];
        let ch = find_cascadia_only_char(BOX_DRAWING_BLOCK + 2);
        let em_24th = 48 * UNITS_PER_PX_26_6 / EMBOLDEN_EM_FRACTION;
        let widening = bold.measure(ch, 48) - regular.measure(ch, 48);
        assert!((widening - em_24th).abs() <= 1, "the advance grew by {widening}");
        let (regular_glyph, regular_bitmap) = regular.bake(ch, 48, 0).unwrap();
        let (bold_glyph, bold_bitmap) = bold.bake(ch, 48, 0).unwrap();
        let coverage = |bitmap: &[u8]| bitmap.iter().map(|&value| u32::from(value)).sum::<u32>();
        assert!(coverage(&bold_bitmap) > coverage(&regular_bitmap));
        let wider = i32::from(bold_glyph.width) - i32::from(regular_glyph.width);
        assert!((1..=3).contains(&wider), "the ink grew by {wider} px");
    }

    // Catches an empty mask of a synthetic bold that stretches the union back to the origin, which allocates and scans a
    // buffer as large as the distance of the ink from it
    #[test]
    fn the_union_of_an_empty_fill_and_a_stroke_is_the_box_of_the_stroke() {
        let empty = Placement::default();
        let stroke = Placement {
            left: 400,
            top: -800,
            width: 2,
            height: 2,
        };
        let mut union = Vec::new();
        let placement = merge_coverage([(&[], empty), (&[255; 4], stroke)], &mut union);
        assert_eq!(
            (placement.left, placement.top, placement.width, placement.height),
            (400, -800, 2, 2)
        );
        assert_eq!(union, [255; 4]);
    }
}
