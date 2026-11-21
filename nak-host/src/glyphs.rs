#![forbid(unsafe_code)]

use std::array;
use std::sync::OnceLock;

use miniz_oxide::inflate::decompress_to_vec_zlib;
use skrifa::charmap::Charmap;
use skrifa::instance::{Location, Size};
use skrifa::metrics::Decoration;
use skrifa::outline::{
    DrawSettings, Engine, GlyphStyles, HintingInstance, HintingOptions, OutlinePen, SmoothMode,
    Target,
};
use skrifa::{FontRef, GlyphId, MetadataProvider, OutlineGlyphCollection};
use zeno::{
    Command, Format, Mask, Origin, PathBuilder, PathData, Placement, Scratch, Stroke, Transform,
    Vector,
};

use crate::layout::{
    FONT_FACE_BITS, FontMetrics, Fonts, GlyphBitmap, GlyphBitmaps, LineDecoration, SizeMetrics,
};
use nak_abi::{
    FONT_PX_MASK, ICON_CHECK, ICON_CLOSE, ICON_COUNT, ICON_DEVTOOLS, ICON_LICENSES, ICON_MENU,
    ICON_MINUS, ICON_NEW_VIEW, ICON_PLUS, ICON_RELOAD, ICON_SETTINGS, ICON_SPLIT, ICON_WARNING,
};

/// The bytes of one of the two glyph pages at the start of the atlas.
pub const GLYPH_PAGE_BYTES: u32 = 4 * 1024 * 1024;
/// The bytes of both glyph pages, which the atlas holds before the slots of the pictures.
pub const GLYPH_PAGES_BYTES: usize = 2 * GLYPH_PAGE_BYTES as usize;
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
// A face is a file and a position on its axes, indexed by the bold, italic and mono bits of `font_size`. The static Inter
// files sit at their default position, and the variable Cascadia Mono files at the weight of the face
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
const UNITS_PER_PX_26_6: i32 = 64;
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
const ICON_FIRST: u32 = ICON_CLOSE as u32;
#[rustfmt::skip]
const ICONS: [(char, &str); ICON_COUNT as usize] = [
    (ICON_CLOSE,    "M6 6 L18 18 M18 6 L6 18"),
    (ICON_MENU,     "M4 7 H20 M4 12 H20 M4 17 H20"),
    (ICON_RELOAD,   "M20 12 A8 8 0 1 1 17.7 6.3 L20 9 M20 4 V9 H15"),
    (ICON_SPLIT,    "M12 4 V20 M4 4 H20 V20 H4 Z"),
    (ICON_DEVTOOLS, "M8 9 L4 12 L8 15 M16 9 L20 12 L16 15 M13 6 L11 18"),
    (ICON_WARNING,  "M12 4 L22 20 H2 Z M12 10 V14 M12 16 V18"),
    (ICON_NEW_VIEW, "M4 4 H20 V20 H4 Z M12 8 V16 M8 12 H16"),
    (ICON_SETTINGS, "M10.3 5.1 L10.5 2.6 L13.5 2.6 L13.7 5.1 L15.7 5.9 L17.6 4.3 L19.7 6.4 L18.1 8.3 L18.9 10.3 L21.4 10.5 L21.4 13.5 L18.9 13.7 L18.1 15.7 L19.7 17.6 L17.6 19.7 L15.7 18.1 L13.7 18.9 L13.5 21.4 L10.5 21.4 L10.3 18.9 L8.3 18.1 L6.4 19.7 L4.3 17.6 L5.9 15.7 L5.1 13.7 L2.6 13.5 L2.6 10.5 L5.1 10.3 L5.9 8.3 L4.3 6.4 L6.4 4.3 L8.3 5.9 Z M15 12 A3 3 0 1 1 9 12 A3 3 0 1 1 15 12 Z"),
    (ICON_LICENSES, "M5 3 H14 L19 8 V21 H5 Z M14 3 V8 H19 M9 12 H15 M9 17 H15"),
    (ICON_MINUS,    "M6 12 H18"),
    (ICON_PLUS,     "M12 6 V18 M6 12 H18"),
    (ICON_CHECK,    "M4 12 L9 17 L20 6"),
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

static FONT_BYTES: [OnceLock<Box<[u8]>>; FONT_FILE_COUNT] =
    [const { OnceLock::new() }; FONT_FILE_COUNT];

/// The fonts of the Host, which every solve of the Shell, of its Views and of `--screenshot` draws with.
pub type HostFonts = Fonts<TextMetrics, GlyphCache>;

impl HostFonts {
    pub fn new() -> Self {
        Self::with_page_bytes(GLYPH_PAGE_BYTES)
    }

    pub(crate) fn with_page_bytes(page_bytes: u32) -> Self {
        Fonts {
            metrics: TextMetrics::new(),
            glyphs: GlyphCache::new(page_bytes),
        }
    }
}

impl Default for HostFonts {
    fn default() -> Self {
        Self::new()
    }
}

/// The advances and the line metrics of every face and font size, each measured on its first use.
pub struct TextMetrics {
    sizes: Vec<Option<Box<AdvanceTable>>>,
}

impl TextMetrics {
    pub fn new() -> Self {
        Self {
            sizes: (0..SIZE_COUNT).map(|_| None).collect(),
        }
    }
}

impl Default for TextMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl FontMetrics for TextMetrics {
    type Size = AdvanceTable;

    #[inline]
    fn find_size(&mut self, font_size: u16) -> &mut AdvanceTable {
        self.sizes[find_size_index(font_size)].get_or_insert_with(|| AdvanceTable::new(font_size))
    }
}

/// The `26.6` advances of one face and font size, the ASCII ones measured with the table and every other block of 128
/// codepoints on its first use, with the line metrics of the size.
#[rustfmt::skip]
pub struct AdvanceTable {
    advances      : CodepointTable<i32>,
    ascent        : i32,
    line_height   : i32,
    underline     : LineDecoration,
    strikethrough : LineDecoration,
    font_size     : u16,
}

impl SizeMetrics for AdvanceTable {
    #[inline]
    fn measure_advance_26_6(&mut self, ch: char) -> i32 {
        let codepoint = u32::from(ch);
        match self.advances.find(codepoint) {
            Some(&advance) => advance,
            None => self.measure_new_block(codepoint),
        }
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
    fn new(font_size: u16) -> Box<Self> {
        let face = read_face(font_size);
        let size = Size::new(f32::from(font_size & FONT_PX_MASK));
        let line = face.font.metrics(size, &face.location);
        Box::new(Self {
            advances: CodepointTable::new(measure_block(&face, font_size, 0)),
            ascent: line.ascent.round() as i32,
            line_height: (line.ascent - line.descent + line.leading).round() as i32,
            underline: round_underline(line.underline),
            strikethrough: round_decoration(line.strikeout),
            font_size,
        })
    }

    #[cold]
    #[inline(never)]
    fn measure_new_block(&mut self, codepoint: u32) -> i32 {
        let first = codepoint & !(BLOCK_CODEPOINTS as u32 - 1);
        let advances = measure_block(&read_face(self.font_size), self.font_size, first);
        self.advances.insert_block(codepoint, advances)[codepoint as usize % BLOCK_CODEPOINTS]
    }
}

/// The glyph bitmaps of every face, font size and phase, rasterized on first use into two pages of the atlas. A full page
/// hands over to the other, which drops every glyph and moves the epoch on.
pub struct GlyphCache {
    baker: Option<GlyphBaker>,
    sizes: Vec<Option<Box<GlyphTable>>>,
    pages: GlyphPages,
}

impl GlyphCache {
    pub(crate) fn new(page_bytes: u32) -> Self {
        assert!(
            page_bytes.is_multiple_of(FRAME_ALIGN_BYTES),
            "a glyph page holds whole cache lines"
        );
        Self {
            baker: None,
            sizes: (0..SIZE_COUNT).map(|_| None).collect(),
            pages: GlyphPages {
                staged: [StagedPage::default(), StagedPage::default()],
                current: 0,
                page_bytes,
                epoch: 0,
                frame: None,
                flipped_at: None,
                has_missing_glyphs: false,
            },
        }
    }

    /// Moves on with every page flip, so a solve kept with an older epoch draws again with offsets in the live page.
    pub fn epoch(&self) -> u32 {
        self.pages.epoch
    }

    pub fn has_missing_glyphs(&self) -> bool {
        self.pages.has_missing_glyphs
    }

    /// Starts the frame `frame` of the renderer, whose begin waited for every frame up to `frame - 2`.
    pub fn start_frame(&mut self, frame: u64) {
        self.pages.frame = Some(frame);
        self.pages.has_missing_glyphs = false;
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
            page.cursor = page
                .cursor
                .next_multiple_of(FRAME_ALIGN_BYTES)
                .min(page_bytes);
            page.staged_from = page.cursor;
        }
    }
}

impl GlyphBitmaps for GlyphCache {
    #[inline]
    fn find_glyph(&mut self, ch: char, font_size: u16, subpixel_phase: u8) -> Option<GlyphBitmap> {
        let phase = quantize_phase(font_size, subpixel_phase);
        if let Some(table) = &self.sizes[find_size_index(font_size)]
            && let Some(phases) = table.find(u32::from(ch))
            && phases[usize::from(phase)].atlas_offset != UNBAKED.atlas_offset
        {
            return Some(phases[usize::from(phase)]);
        }
        self.bake_glyph(ch, font_size, phase)
    }
}

impl GlyphCache {
    #[cold]
    #[inline(never)]
    fn bake_glyph(&mut self, ch: char, font_size: u16, phase: u8) -> Option<GlyphBitmap> {
        let baker = self.baker.get_or_insert_with(GlyphBaker::default);
        let ink = baker.rasterize(ch, font_size, phase);
        // @INVARIANT A glyph larger than a page stays out of the atlas and draws nothing, so it never asks for a flip
        let glyph = if baker.ink.is_empty() || baker.ink.len() > self.pages.page_bytes as usize {
            GlyphBitmap::default()
        } else {
            let epoch = self.pages.epoch;
            let atlas_offset = self.pages.place(&baker.ink)?;
            if self.pages.epoch != epoch {
                self.sizes.fill_with(|| None);
            }
            GlyphBitmap {
                atlas_offset,
                ..ink
            }
        };
        let table = self.sizes[find_size_index(font_size)].get_or_insert_with(|| {
            Box::new(CodepointTable::new(
                [[UNBAKED; PHASE_COUNT]; BLOCK_CODEPOINTS],
            ))
        });
        table.find_or_insert(u32::from(ch), [UNBAKED; PHASE_COUNT])[usize::from(phase)] = glyph;
        Some(glyph)
    }
}

type GlyphTable = CodepointTable<[GlyphBitmap; PHASE_COUNT]>;

// @PERF The ASCII codepoints sit in the table itself and every other block of 128 behind one pointer, with no hasher.
// The std `HashMap` took the solve of 10,000 Greek cards from 4.2 to 10.5 ms
struct CodepointTable<T> {
    ascii: [T; BLOCK_CODEPOINTS],
    blocks: Vec<Option<Box<[T; BLOCK_CODEPOINTS]>>>,
}

impl<T: Copy> CodepointTable<T> {
    fn new(ascii: [T; BLOCK_CODEPOINTS]) -> Self {
        Self {
            ascii,
            blocks: Vec::new(),
        }
    }

    #[inline]
    fn find(&self, codepoint: u32) -> Option<&T> {
        let index = codepoint as usize % BLOCK_CODEPOINTS;
        if codepoint < BLOCK_CODEPOINTS as u32 {
            return Some(&self.ascii[index]);
        }
        let block = self.blocks.get((codepoint >> BLOCK_SHIFT) as usize)?;
        block.as_ref().map(|values| &values[index])
    }

    fn insert_block(
        &mut self,
        codepoint: u32,
        values: [T; BLOCK_CODEPOINTS],
    ) -> &mut [T; BLOCK_CODEPOINTS] {
        let block = (codepoint >> BLOCK_SHIFT) as usize;
        if self.blocks.len() <= block {
            self.blocks.resize_with(block + 1, || None);
        }
        self.blocks[block].insert(Box::new(values))
    }

    fn find_or_insert(&mut self, codepoint: u32, empty: T) -> &mut T {
        let index = codepoint as usize % BLOCK_CODEPOINTS;
        if codepoint < BLOCK_CODEPOINTS as u32 {
            return &mut self.ascii[index];
        }
        if self.find(codepoint).is_none() {
            self.insert_block(codepoint, [empty; BLOCK_CODEPOINTS]);
        }
        let block = self.blocks[(codepoint >> BLOCK_SHIFT) as usize].as_mut();
        &mut block.expect("the block was just inserted")[index]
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
        let mut start = self.staged[self.current]
            .cursor
            .next_multiple_of(GLYPH_ALIGN_BYTES);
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
    faces   : [Option<FaceBaker>; FACE_COUNT],
    outline : ScreenOutline,
    scratch : Scratch,
    mask    : Vec<u8>,
    ink     : Vec<u8>,
}

impl GlyphBaker {
    fn rasterize(&mut self, ch: char, font_size: u16, phase: u8) -> GlyphBitmap {
        let offset = Vector::new(f32::from(phase) * PHASE_STEP_PX, 0.0);
        let px = font_size & FONT_PX_MASK;
        let codepoint = u32::from(ch);
        let placement =
            if let Some(&(_, path)) = ICONS.get(codepoint.wrapping_sub(ICON_FIRST) as usize) {
                let em = f32::from(px);
                let scale = em / ICON_VIEWBOX;
                let mut mask = Mask::with_scratch(path, &mut self.scratch);
                mask.style(Stroke::new(ICON_STROKE_WIDTH)).transform(Some(
                    Transform::scale(scale, scale).then_translate(0.0, -em * ICON_ASCENT_EM),
                ));
                render_mask(&mut mask, offset, &mut self.mask)
            } else {
                self.outline.0.clear();
                let face = self.faces[find_face_index(font_size)]
                    .get_or_insert_with(|| FaceBaker::new(font_size));
                let glyph_id = face.charmap.map(ch).unwrap_or(GlyphId::NOTDEF);
                if let Some(glyph) = face.outlines.get(glyph_id) {
                    let drawn = if px < UNHINTED_FROM_PX {
                        let hinting = face.find_hinting(px);
                        glyph.draw(DrawSettings::hinted(hinting, false), &mut self.outline)
                    } else {
                        let size = Size::new(f32::from(px));
                        glyph.draw(
                            DrawSettings::unhinted(size, &face.location),
                            &mut self.outline,
                        )
                    };
                    if drawn.is_err() {
                        self.outline.0.clear();
                    }
                }
                let mut mask = Mask::with_scratch(&self.outline.0, &mut self.scratch);
                render_mask(&mut mask, offset, &mut self.mask)
            };
        crop_to_ink(&self.mask, placement, &mut self.ink)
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
    fn new(font_size: u16) -> Self {
        let face = read_face(font_size);
        let outlines = face.font.outline_glyphs();
        let styles = GlyphStyles::new(&outlines);
        Self {
            charmap: face.font.charmap(),
            outlines,
            styles,
            location: face.location,
            hinting: Vec::with_capacity(HINTING_INSTANCES),
        }
    }

    fn find_hinting(&mut self, px: u16) -> &HintingInstance {
        let found = self.hinting.iter().position(|(size, _)| *size == px);
        let entry = match found {
            Some(index) => self.hinting.remove(index),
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
                let instance = HintingInstance::new(&self.outlines, size, &self.location, options)
                    .expect("the autohinter takes every size");
                self.hinting.truncate(HINTING_INSTANCES - 1);
                (px, instance)
            }
        };
        self.hinting.insert(0, entry);
        &self.hinting[0].1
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

fn read_face(font_size: u16) -> Face {
    let source = &FACES[find_face_index(font_size)];
    let bytes = FONT_BYTES[source.file].get_or_init(|| {
        decompress_to_vec_zlib(FONT_FILES[source.file])
            .expect("the embedded font inflates")
            .into_boxed_slice()
    });
    let font = FontRef::new(bytes).expect("the embedded font parses");
    let location = font.axes().location(source.axes);
    Face { font, location }
}

fn find_face_index(font_size: u16) -> usize {
    usize::from((font_size & FONT_FACE_BITS) >> FACE_SHIFT)
}

fn find_size_index(font_size: u16) -> usize {
    usize::from(font_size & (FONT_FACE_BITS | FONT_PX_MASK))
}

fn measure_block(face: &Face, font_size: u16, first: u32) -> [i32; BLOCK_CODEPOINTS] {
    let px = font_size & FONT_PX_MASK;
    let charmap = face.font.charmap();
    let advances = face
        .font
        .glyph_metrics(Size::new(f32::from(px)), &face.location);
    array::from_fn(|index| {
        let codepoint = first + index as u32;
        if codepoint.wrapping_sub(ICON_FIRST) < ICON_COUNT {
            return i32::from(px) * UNITS_PER_PX_26_6;
        }
        let glyph_id = charmap.map(codepoint).unwrap_or(GlyphId::NOTDEF);
        let advance_px = advances.advance_width(glyph_id).unwrap_or_default();
        (advance_px * UNITS_PER_PX_26_6 as f32).round() as i32
    })
}

// An underline starts at least one pixel below the baseline, so at a small size it never touches the letters
fn round_underline(decoration: Option<Decoration>) -> LineDecoration {
    let underline = round_decoration(decoration);
    LineDecoration {
        top: underline.top.max(1),
        ..underline
    }
}

// A decoration sits on whole device pixels and is at least one pixel thick, so a line never fades out at small sizes
fn round_decoration(decoration: Option<Decoration>) -> LineDecoration {
    let decoration = decoration.unwrap_or_default();
    LineDecoration {
        top: -(decoration.offset.round() as i32),
        thickness: (decoration.thickness.round() as i32).max(1),
    }
}

// Below 28 device pixels the text is hinted with 4 phases, from 28 it is unhinted with 2 and from 40 with 1, so the
// key of a glyph keeps its phase in quarters of a pixel at every size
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

fn render_mask<D: PathData>(
    mask: &mut Mask<'_, '_, D>,
    offset: Vector,
    buffer: &mut Vec<u8>,
) -> Placement {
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

fn crop_to_ink(bytes: &[u8], placement: Placement, ink: &mut Vec<u8>) -> GlyphBitmap {
    ink.clear();
    let width = placement.width as usize;
    let mut bounds: Option<[usize; 4]> = None;
    for (index, _) in bytes
        .iter()
        .enumerate()
        .filter(|&(_, &coverage)| coverage != 0)
    {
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
    use super::*;
    use nak_abi::{FONT_BOLD, FONT_ITALIC, FONT_MONO};

    const ASCII_FIRST: u32 = 0x20;
    const ASCII_LAST: u32 = 0x7E;
    const SMALL_PAGE_BYTES: u32 = 4096;
    const SMALL_PAGE_FRAMES: u64 = 40;

    impl GlyphCache {
        pub(crate) fn cursor(&self) -> u32 {
            self.pages.staged[self.pages.current].cursor
        }
    }

    struct BakedGlyphs {
        fonts: HostFonts,
        glyph_pages: Vec<u8>,
    }

    impl BakedGlyphs {
        fn new(page_bytes: u32) -> Self {
            Self {
                fonts: HostFonts::with_page_bytes(page_bytes),
                glyph_pages: vec![0; 2 * page_bytes as usize],
            }
        }

        fn bake(&mut self, ch: char, font_size: u16, phase: u8) -> Option<(GlyphBitmap, Vec<u8>)> {
            let glyph = self.fonts.glyphs.find_glyph(ch, font_size, phase)?;
            self.fonts.glyphs.write_staged(&mut self.glyph_pages);
            let len = usize::from(glyph.width) * usize::from(glyph.height);
            let start = glyph.atlas_offset as usize;
            Some((glyph, self.glyph_pages[start..start + len].to_vec()))
        }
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
            .chain(ICON_FIRST..ICON_FIRST + ICON_COUNT)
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
                    rows.iter().any(|row| row[0] != 0)
                        && rows.iter().any(|row| row[width - 1] != 0),
                    "{ch:?} at {font_size} px has an empty first or last column"
                );
            }
        }
    }

    // Catches a character missing from Inter that draws nothing or a stray glyph in place of the tofu
    #[test]
    fn a_character_missing_from_the_font_draws_the_notdef_box() {
        let mut glyphs = BakedGlyphs::new(GLYPH_PAGE_BYTES);
        let (hole, hole_bitmap) = glyphs.bake('\u{0378}', 16, 0).unwrap();
        let (missing, missing_bitmap) = glyphs.bake('\u{4E00}', 16, 0).unwrap();
        assert!(missing.width > 0 && missing.height > 0);
        assert_eq!(
            (
                missing.bearing_x,
                missing.bearing_y,
                missing.width,
                missing.height
            ),
            (hole.bearing_x, hole.bearing_y, hole.width, hole.height)
        );
        assert_eq!(missing_bitmap, hole_bitmap);
        let advance = glyphs
            .fonts
            .metrics
            .find_size(16)
            .measure_advance_26_6('\u{4E00}');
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
        let shift = calculate_ink_centroid_x(phase_3, &bitmap_3)
            - calculate_ink_centroid_x(phase_0, &bitmap_0);
        assert!(
            (0.6..=0.9).contains(&shift),
            "the H ink moved {shift} px from phase 0 to phase 3"
        );
    }

    // Catches an icon drawn off its one em box, which overlaps the label beside it or sits off the baseline
    #[test]
    fn the_icons_keep_their_ink_inside_the_one_em_icon_box() {
        let mut glyphs = BakedGlyphs::new(GLYPH_PAGE_BYTES);
        for icon in (ICON_FIRST..ICON_FIRST + ICON_COUNT).filter_map(char::from_u32) {
            assert_eq!(
                glyphs
                    .fonts
                    .metrics
                    .find_size(16)
                    .measure_advance_26_6(icon),
                16 * 64
            );
            for phase in 0..PHASE_COUNT as u8 {
                let (glyph, _) = glyphs.bake(icon, 16, phase).unwrap();
                assert!(glyph.width > 0 && glyph.height > 0, "{glyph:?}");
                assert!(
                    glyph.bearing_y <= 14
                        && i32::from(glyph.height) - i32::from(glyph.bearing_y) <= 2,
                    "{icon:?} phase {phase} {glyph:?} leaves the icon box vertically"
                );
                assert!(
                    glyph.bearing_x >= 0
                        && i32::from(glyph.bearing_x) + i32::from(glyph.width) <= 16,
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
        assert_eq!(
            [27, 28, 39, 40, 41].map(&mut count_offsets),
            [4, 2, 2, 1, 1]
        );
    }

    // Catches a block of advances filled from the wrong first codepoint, which gives every other character of the block
    // the width of a neighbour
    #[test]
    fn a_block_measured_through_one_character_gives_every_other_its_own_advance() {
        let pairs = [
            ('α', 'ω'),
            ('Ж', 'б'),
            ('€', '₂'),
            ('\u{E000}', '\u{E00B}'),
            ('x', 'é'),
        ];
        for (first, second) in pairs {
            let through_first = {
                let mut metrics = TextMetrics::new();
                let size = metrics.find_size(14);
                size.measure_advance_26_6(first);
                size.measure_advance_26_6(second)
            };
            let measured_first = TextMetrics::new()
                .find_size(14)
                .measure_advance_26_6(second);
            assert_eq!(
                through_first, measured_first,
                "{second:?} measured after {first:?}"
            );
        }
    }

    // Catches a flip that rewrites a page a frame in flight still reads, a glyph placed past the live page or outside its
    // cursor, and a flip that keeps a glyph of the old page
    #[test]
    fn many_flips_of_small_pages_place_every_glyph_in_the_live_page_with_the_bytes_of_a_fresh_cache()
     {
        let mut small = BakedGlyphs::new(SMALL_PAGE_BYTES);
        let mut fresh = BakedGlyphs::new(GLYPH_PAGE_BYTES);
        let chars: Vec<char> = ('A'..='Z').chain('a'..='z').collect();
        let mut flip_frames = Vec::new();
        let mut missing_frames = 0;
        for frame in 1..=SMALL_PAGE_FRAMES {
            small.fonts.glyphs.start_frame(frame);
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
                        && glyph.atlas_offset + len
                            <= page * SMALL_PAGE_BYTES + small.fonts.glyphs.cursor(),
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
                assert_eq!(
                    bitmap, fresh_bitmap,
                    "{ch:?} at {font_size} px phase {phase}"
                );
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
        glyphs.fonts.glyphs.start_frame(1);
        assert_eq!(fill_page(&mut glyphs), Some(true));
        assert_eq!(glyphs.fonts.glyphs.epoch(), 1);
        glyphs.fonts.glyphs.start_frame(2);
        assert_eq!(fill_page(&mut glyphs), Some(false));
        assert!(glyphs.fonts.glyphs.has_missing_glyphs());
        assert_eq!(glyphs.fonts.glyphs.epoch(), 1);
        glyphs.fonts.glyphs.start_frame(3);
        assert!(!glyphs.fonts.glyphs.has_missing_glyphs());
        assert_eq!(fill_page(&mut glyphs), Some(true));
        assert_eq!(glyphs.fonts.glyphs.epoch(), 2);
    }

    // Catches a glyph larger than a page that flips the pages on every frame, which drops every other glyph of the window
    #[test]
    fn a_glyph_larger_than_a_page_draws_nothing_and_flips_no_page() {
        let mut glyphs = BakedGlyphs::new(SMALL_PAGE_BYTES);
        glyphs.fonts.glyphs.start_frame(1);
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
            assert_eq!(
                i == w,
                face & FONT_MONO != 0,
                "face {face:#06x} gives i {i} and W {w}"
            );
        }
    }

    // Catches an underline above the baseline or a strikethrough below it, a decoration that rounds to no pixel at a small
    // size, and a strikethrough that misses the lowercase letters
    #[test]
    fn the_decorations_of_every_face_sit_below_and_across_the_baseline_and_are_at_least_one_pixel_thick()
     {
        let mut metrics = TextMetrics::new();
        for face in [0, FONT_BOLD, FONT_ITALIC, FONT_MONO, FONT_MONO | FONT_BOLD] {
            for px in [6, 16, 40] {
                let size = metrics.find_size(face | px);
                let [underline, strikethrough] = [size.underline(), size.strikethrough()];
                assert!(underline.top > 0 && underline.top <= size.line_height() - size.ascent());
                assert!(strikethrough.top < 0 && -strikethrough.top < size.ascent() / 2 + 1);
                assert!(underline.thickness >= 1 && strikethrough.thickness >= 1);
            }
        }
    }
}
