//! Integer layout solver shared by `.nak` guests and the host shell.
//! Validates the `parent_idx < i` tree order and copies guest slices out of shared memory, resolves intrinsic and final widths, wraps text, resolves heights, and emits culled `GpuPrimitive` records straight into the frame slot.
#![forbid(unsafe_code)]

use core::fmt::{self, Write};
use core::hint::cold_path;
use core::iter;
use core::mem;
use core::ops::{ControlFlow, Range};

use crate::sandbox::GuestArena;
use nak_abi::{
    ALIGN_CENTER_CROSS, ALIGN_CENTER_MAIN, ANCHOR_BOTTOM, ANCHOR_CENTER_X, ANCHOR_CENTER_Y,
    ANCHOR_RIGHT, EXT_ACTIVE_FIELDS_SHIFT, EXT_ACTIVE_PAINT, EXT_HOVER_FIELDS_SHIFT,
    EXT_HOVER_PAINT, EXT_IDX_SHIFT, EXT_MASK_BITS, EXT_PAINT_BG, EXT_PAINT_BLOCK_WORDS,
    EXT_PAINT_BORDER_COLOR, EXT_PAINT_BORDER_WIDTH, EXT_PAINT_RADIUS, EXT_PAINT_SHADOW,
    EXT_PAINT_TEXT_COLOR, FRAME_HOVER_IDS, FRAME_OUTPUT_BITS, FrameContext, GpuPrimitive,
    ICON_CLOSE, ICON_NEW_VIEW, LAYOUT_COL, LAYOUT_EXPAND_H, LAYOUT_EXPAND_W, LAYOUT_MASONRY,
    LAYOUT_NO_SELECT, LAYOUT_OVERLAY, LAYOUT_RGBA_BUFFER, LAYOUT_ROW, LAYOUT_TEXT_INPUT,
    LAYOUT_WIDTH_PERMILLE, LAYOUT_WRAP, MAX_EXT_WORDS, MAX_FRAME_ARENA_SIZE, PRIM_KIND_BOX,
    PRIM_KIND_GLYPH_GRAY, PRIM_KIND_ICON_RGBA, TEXT_INPUT_HEADER_BYTES, UiElement,
    count_ext_record_words,
};
use nak_ui::{ElementSink, HostSink, SELECTION_COLOR, TextPart, Ui, find_ext_idx};

const MASONRY_FLAGS: u32 = LAYOUT_ROW | LAYOUT_WRAP | LAYOUT_MASONRY;
const MAX_MASONRY_COLS: usize = 16;
const MAX_PERMILLE: u16 = 1000;
const MAX_PREF_W: i64 = 1 << 40;
const CARET_WIDTH_PX: i64 = 1;
const PREEDIT_UNDERLINE_PX: i64 = 1;
const NO_OWNER: u32 = u32::MAX;
const _: () = assert!(
    (MAX_FRAME_ARENA_SIZE as i64) * (i32::MAX as i64) < i64::MAX / 4,
    "the widest text a frame can hold stays far below i64::MAX in 26.6 units"
);
const _: () = assert!(
    (MAX_FRAME_ARENA_SIZE as i64 / size_of::<UiElement>() as i64) * MAX_PREF_W < i64::MAX / 4,
    "the preferred widths of all the elements a frame can hold add up far below i64::MAX"
);
const _: () = assert!(
    size_of::<IntrinsicNode>() == 40,
    "Passes 2 to 4 read the intrinsic node of an element in 40 bytes"
);
const _: () = assert!(
    size_of::<ChildWidthMaxima>() == 16,
    "the two maxima only Pass 1 reads stay out of the intrinsic node"
);

/// Signed integer clip rectangle in device pixels (min inclusive, max exclusive).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipRect {
    pub min_x: i32,
    pub min_y: i32,
    pub max_x: i32,
    pub max_y: i32,
}

impl ClipRect {
    #[inline]
    pub const fn from_viewport(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            min_x: x,
            min_y: y,
            max_x: if w > 0 { x + w } else { x },
            max_y: if h > 0 { y + h } else { y },
        }
    }

    // @INVARIANT: Contraction mapping on `[self.min, self.max]`. When `self` is rooted at a
    // viewport inside `[0 .. u16::MAX]`, `intersect` never produces negative or `> u16::MAX`
    // coordinates even if `other` has negative `scroll_y` coordinates or `800,000 px` column heights.
    #[inline]
    pub fn intersect(self, other: Self) -> Self {
        let min_x = self.min_x.max(other.min_x).min(self.max_x);
        let min_y = self.min_y.max(other.min_y).min(self.max_y);
        let max_x = self.max_x.min(other.max_x).max(min_x);
        let max_y = self.max_y.min(other.max_y).max(min_y);
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.min_x >= self.max_x || self.min_y >= self.max_y
    }

    #[inline]
    pub const fn contains(self, px: i32, py: i32) -> bool {
        px >= self.min_x && px < self.max_x && py >= self.min_y && py < self.max_y
    }

    #[inline]
    pub fn get_width(self) -> u16 {
        u16::try_from(self.max_x.saturating_sub(self.min_x).max(0)).unwrap_or(u16::MAX)
    }

    pub fn get_height(self) -> u16 {
        u16::try_from(self.max_y.saturating_sub(self.min_y).max(0)).unwrap_or(u16::MAX)
    }

    pub fn pack_min(self) -> u32 {
        GpuPrimitive::pack_xy(self.min_x as u16, self.min_y as u16)
    }

    #[inline]
    pub fn pack_max(self) -> u32 {
        GpuPrimitive::pack_xy(self.max_x as u16, self.max_y as u16)
    }

    /// Computes `x + w` and `y + h` in `i64` and clamps every edge into `i32`, the one place a layout value meets a clip.
    #[inline]
    const fn from_rect_i64(x: i64, y: i64, w: i64, h: i64) -> Self {
        Self {
            min_x: clamp_to_i32(x),
            min_y: clamp_to_i32(y),
            max_x: clamp_to_i32(if w > 0 { x + w } else { x }),
            max_y: clamp_to_i32(if h > 0 { y + h } else { y }),
        }
    }
}

/// Subpixel-hinted glyph metrics returned by the 1D Font Atlas.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct GlyphMetrics {
    pub advance_26_6: i32,
    pub bearing_x: i16,
    pub bearing_y: i16,
    pub width: u16,
    pub height: u16,
    pub atlas_offset: u32,
}

/// The baked glyph metrics of the 1D BDA atlas that the 5-Pass Layout Solver reads. A solve writes nothing into the atlas, and the pictures of a frame reach it through `LayoutSolver::place_images`.
pub trait FontAtlas {
    fn glyph_metrics(&self, ch: char, font_size: u16, subpixel_phase: u8) -> GlyphMetrics;
    fn line_height(&self, font_size: u16) -> i32;
    fn ascent(&self, font_size: u16) -> i32;
}

/// Errors raised when an untrusted `.nak` binary violates Pass 0 invariants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutError {
    FrameArenaOverlap {
        element_count: u32,
        frame_bytes_used: u32,
    },
    InvalidRootParent(u32),
    InvalidParentIdx {
        index: usize,
        parent_idx: u32,
    },
    ConflictingAxisFlags {
        index: usize,
        flags: u32,
    },
    TextSliceOutOfBounds {
        index: usize,
        offset: u32,
        len: u32,
    },
    InvalidUtf8 {
        index: usize,
    },
    TextScratchOverflow,
    InvalidRgbaBuffer {
        index: usize,
        src_w: u32,
        src_h: u32,
        offset: u32,
        len: u32,
    },
    RgbaScratchOverflow,
    InvalidTextInput {
        index: usize,
    },
    InvalidElementExt {
        index: usize,
    },
}

impl LayoutError {
    fn from_rgba_element(index: usize, elem: &UiElement) -> Self {
        Self::InvalidRgbaBuffer {
            index,
            src_w: elem.bg_color & 0xFFFF,
            src_h: elem.bg_color >> 16,
            offset: elem.text_offset,
            len: elem.text_len,
        }
    }
}

// @PERF A solve never zeroes the scratch, which grows only for a frame with more elements than any before it
// @INVARIANT Pass 2 resets the three sums that Pass 3 adds into. Measure writes every size field and place writes every position, cursor, line, clip and selection field before the same part reads it, so a part that a solve skips leaves what it wrote for the same inputs
#[derive(Copy, Clone, Debug, Default)]
struct LayoutNodeScratch {
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    inner_w: i64,
    inner_h: i64,
    used_child_h: i64,
    max_child_h: i64,
    remaining_free_w: i64,
    remaining_free_h: i64,
    remaining_expand_w_count: u32,
    remaining_expand_h_count: u32,
    cursor_x: i64,
    cursor_y: i64,
    line_max_h: i64,
    next_line_start: u32,
    clip_rect: ClipRect,
    no_select: bool,
}

/// Resolved output from a 5-Pass Layout solve.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct LayoutSolveResult {
    pub hot_id: u64,
    pub hot_index: Option<u32>,
    pub is_hot_pressable: bool,
    pub emitted_primitives: usize,
    pub dropped_primitives: usize,
    pub content_h: i32,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct NodeRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl NodeRect {
    fn calculate_distance_squared(self, x: i32, y: i32) -> u128 {
        let [x, y] = [x, y].map(i64::from);
        let [left, top, w, h] = [self.x, self.y, self.w, self.h].map(i64::from);
        let dx = u128::from((left - x).max(x + 1 - left - w).max(0).unsigned_abs());
        let dy = u128::from((top - y).max(y + 1 - top - h).max(0).unsigned_abs());
        dx * dx + dy * dy
    }
}

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextPos {
    pub element_index: usize,
    pub byte_offset: usize,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub struct TextSelection {
    pub anchor: TextPos,
    pub focus: TextPos,
    pub element_count: usize,
}

impl TextSelection {
    fn to_range(self, element_count: usize) -> Option<Range<TextPos>> {
        (self.element_count == element_count && self.anchor != self.focus)
            .then(|| self.anchor.min(self.focus)..self.anchor.max(self.focus))
    }
}

#[derive(Copy, Clone)]
pub struct TextHit {
    pub pos: TextPos,
    pub is_on_line: bool,
}

/// The text input with focus as the solver draws it, with the caret and the anchor as byte offsets into its text and its scroll in pixels, which keeps the caret in sight while `follows_caret` holds.
#[derive(Copy, Clone, PartialEq, Eq)]
pub struct FocusedField {
    pub id: u64,
    pub caret: usize,
    pub anchor: usize,
    pub scroll_x: i32,
    pub scroll_y: i32,
    pub follows_caret: bool,
}

impl FocusedField {
    fn to_range(self, text: &str) -> Option<Range<usize>> {
        let caret = text.floor_char_boundary(self.caret);
        let anchor = text.floor_char_boundary(self.anchor);
        (caret != anchor).then(|| caret.min(anchor)..caret.max(anchor))
    }
}

/// Where a move of the caret by lines lands, with the x inside the line that the next move keeps.
pub struct CaretTarget {
    pub byte: usize,
    pub x: i32,
}

/// A text input of the last Pass 0, with the guest address of its length header, its capacity in bytes, and whether it holds many lines.
#[derive(Copy, Clone)]
pub struct TextInput {
    pub id: u64,
    pub index: usize,
    pub address: u32,
    pub capacity: u32,
    pub is_multiline: bool,
}

#[derive(Default)]
pub struct CapturedFrame {
    elements: Vec<UiElement>,
    snap_text_offsets: Vec<u32>,
    text_scratch: String,
    rgba_scratch: Vec<u8>,
    text_inputs: Vec<TextInput>,
    ext_words: Vec<u32>,
    frame_bytes_used: u32,
    output_flags: u32,
    redraw_at_us: u64,
    requested_focus: u64,
}

impl CapturedFrame {
    /// Pass 0. Snapshots the frame, validates the DAG order, the axis flags, every slice and every ext record, and copies the UTF-8 text, the RGBA pixels and the ext table into Host memory.
    pub fn capture_and_validate_pass0(&mut self, arena: &GuestArena) -> Result<(), LayoutError> {
        let result = self.validate_pass0(arena);
        if result.is_err() {
            cold_path();
            // @INVARIANT A text input names its element by index, so a failed frame keeps no record and a swap moves the records together with their elements
            self.clear();
        }
        result
    }

    fn clear(&mut self) {
        self.elements.clear();
        self.snap_text_offsets.clear();
        self.text_scratch.clear();
        self.rgba_scratch.clear();
        self.text_inputs.clear();
        self.ext_words.clear();
        self.frame_bytes_used = 0;
        self.output_flags = 0;
        self.redraw_at_us = 0;
        self.requested_focus = 0;
    }

    fn validate_pass0(&mut self, arena: &GuestArena) -> Result<(), LayoutError> {
        self.text_inputs.clear();
        let ctx = arena.read_frame_context();
        let frame_bytes_used = ctx.frame_bytes_used;
        if !arena.read_elements(ctx.element_count, frame_bytes_used, &mut self.elements) {
            cold_path();
            return Err(LayoutError::FrameArenaOverlap {
                element_count: ctx.element_count,
                frame_bytes_used,
            });
        }
        self.frame_bytes_used = frame_bytes_used;
        // @SECURITY Pass 0 is the boundary against the guest, so an unknown bit reaches neither the solver nor the DevTools
        self.output_flags = ctx.output_flags & FRAME_OUTPUT_BITS;
        self.redraw_at_us = ctx.redraw_at_us;

        let n = self.elements.len();
        self.snap_text_offsets.clear();
        self.snap_text_offsets.resize(n, 0);
        self.text_scratch.clear();
        self.rgba_scratch.clear();
        self.ext_words.clear();
        // @SECURITY The ext table is copied once, so a guest sharing the Frame Arena cannot change a record between this check and the paint, and a table that is unaligned, too long or outside the readable tail counts as empty
        let ext_table = ((ctx.ext_offset & 3) == 0 && ctx.ext_count <= MAX_EXT_WORDS)
            .then(|| arena.slice(ctx.ext_offset, ctx.ext_count * 4, frame_bytes_used))
            .flatten();
        if let Some(bytes) = ext_table {
            let words = bytes.as_chunks::<4>().0.iter();
            self.ext_words
                .extend(words.map(|word| u32::from_le_bytes(*word)));
        }

        for i in 0..n {
            let elem = self.elements[i];

            // @INVARIANT Root (`i == 0`) must have `parent_idx == u32::MAX` and every node `i > 0` must satisfy `parent_idx < i`, so the tree is a topological DAG without cycles
            if i == 0 {
                if elem.parent_idx != u32::MAX {
                    cold_path();
                    return Err(LayoutError::InvalidRootParent(elem.parent_idx));
                }
            } else if (elem.parent_idx as usize) >= i {
                cold_path();
                return Err(LayoutError::InvalidParentIdx {
                    index: i,
                    parent_idx: elem.parent_idx,
                });
            }

            if (elem.layout_flags & (LAYOUT_ROW | LAYOUT_COL)) == (LAYOUT_ROW | LAYOUT_COL) {
                cold_path();
                return Err(LayoutError::ConflictingAxisFlags {
                    index: i,
                    flags: elem.layout_flags,
                });
            }

            let ext_idx = elem.layout_flags >> EXT_IDX_SHIFT;
            if ext_idx != 0 && !is_ext_record_valid(&self.ext_words, ext_idx as usize) {
                cold_path();
                return Err(LayoutError::InvalidElementExt { index: i });
            }

            let raw = if (elem.layout_flags & LAYOUT_TEXT_INPUT) != 0 {
                let Some(raw) = read_text_input(arena, &elem) else {
                    cold_path();
                    return Err(LayoutError::InvalidTextInput { index: i });
                };
                self.text_inputs.push(TextInput {
                    id: elem.id,
                    index: i,
                    address: elem.text_offset,
                    capacity: elem.text_len,
                    is_multiline: (elem.layout_flags & LAYOUT_WRAP) != 0,
                });
                raw
            } else if (elem.layout_flags & LAYOUT_RGBA_BUFFER) != 0 {
                // @SECURITY Require `src_w > 0 && src_h > 0`, 4-byte alignment, and exact byte length `src_w * src_h * 4 == text_len` so `uber_ui.slang` never reads out-of-bounds BDA memory when `p.bg_color == 0` or a dimension is zero
                let src_w = elem.bg_color & 0xFFFF;
                let src_h = elem.bg_color >> 16;
                let expected_bytes = (src_w as u64) * (src_h as u64) * 4;
                if src_w == 0
                    || src_h == 0
                    || (elem.text_offset & 3) != 0
                    || expected_bytes != (elem.text_len as u64)
                {
                    cold_path();
                    return Err(LayoutError::from_rgba_element(i, &elem));
                }
                let Some(pixels) = arena.slice(elem.text_offset, elem.text_len, frame_bytes_used)
                else {
                    cold_path();
                    return Err(LayoutError::from_rgba_element(i, &elem));
                };
                self.copy_rgba_pixels(i, pixels)?;
                continue;
            } else if elem.text_len > 0 {
                let Some(raw) = arena.slice(elem.text_offset, elem.text_len, frame_bytes_used)
                else {
                    cold_path();
                    return Err(LayoutError::TextSliceOutOfBounds {
                        index: i,
                        offset: elem.text_offset,
                        len: elem.text_len,
                    });
                };
                raw
            } else {
                continue;
            };

            // @SECURITY The snapshot of one frame holds at most `MAX_FRAME_ARENA_SIZE` bytes of text, so a `.nak` that aliases 10,000 elements onto one multi-MB string cannot turn Passes 1, 3 and 4 into gigabytes of glyph work
            if self.text_scratch.len() + raw.len() > (MAX_FRAME_ARENA_SIZE as usize) {
                cold_path();
                return Err(LayoutError::TextScratchOverflow);
            }
            let Ok(text) = core::str::from_utf8(raw) else {
                cold_path();
                return Err(LayoutError::InvalidUtf8 { index: i });
            };
            let start = self.text_scratch.len();
            self.snap_text_offsets[i] = start as u32;
            // A field of one line drops the line breaks its guest wrote, like an input of a browser, so its text and its copy stay on one line
            if (elem.layout_flags & (LAYOUT_TEXT_INPUT | LAYOUT_WRAP)) == LAYOUT_TEXT_INPUT {
                let one_line = text.chars().filter(|ch| !matches!(ch, '\n' | '\r'));
                self.text_scratch.extend(one_line);
            } else {
                self.text_scratch.push_str(text);
            }
            self.elements[i].text_len = (self.text_scratch.len() - start) as u32;
        }

        // @INVARIANT The Host finds the text input with focus by its id, so two fields of one frame never share an id
        self.text_inputs.sort_unstable_by_key(|input| input.id);
        if let Some(pair) = self
            .text_inputs
            .windows(2)
            .find(|pair| pair[0].id == pair[1].id)
        {
            cold_path();
            return Err(LayoutError::InvalidTextInput {
                index: pair[0].index.max(pair[1].index),
            });
        }
        self.text_inputs.sort_unstable_by_key(|input| input.index);
        // @SECURITY An id that names no text input of this frame never reaches the Host focus
        self.requested_focus = self
            .text_inputs
            .iter()
            .find(|input| input.id == ctx.requested_focus)
            .map_or(0, |input| input.id);
        Ok(())
    }

    // @PERF Stays out of line so the Pass 0 loop keeps its size for the elements that hold no pixels. Inlined, Pass 0 of 100,000 elements with no RGBA buffer measured 11 % slower
    #[inline(never)]
    fn copy_rgba_pixels(&mut self, index: usize, pixels: &[u8]) -> Result<(), LayoutError> {
        // @SECURITY The snapshot of one frame holds at most `MAX_FRAME_ARENA_SIZE` bytes of pixels, so a `.nak` that aliases 10,000 elements onto one 4 MB buffer cannot turn Pass 0 into gigabytes of memcpy
        if self.rgba_scratch.len() + pixels.len() > (MAX_FRAME_ARENA_SIZE as usize) {
            cold_path();
            return Err(LayoutError::RgbaScratchOverflow);
        }
        self.snap_text_offsets[index] = self.rgba_scratch.len() as u32;
        self.rgba_scratch.extend_from_slice(pixels);
        Ok(())
    }
}

/// Host-side 5-Pass Clay-style Layout Solver.
#[rustfmt::skip]
#[derive(Default)]
pub struct LayoutSolver {
    frame              : CapturedFrame,
    scratch            : Vec<LayoutNodeScratch>,
    solved_node_count  : usize,
    intrinsic          : Vec<IntrinsicNode>,
    child_width_maxima : Vec<ChildWidthMaxima>,
    min_widths         : Vec<MinWidthNode>,
    owners             : Vec<u32>,
    expand_h_indices   : Vec<u32>,
    measure_key        : Option<[i64; 2]>,
    content_h          : i32,
    place_key          : Option<PlaceKey>,
    visible_indices    : Vec<u32>,
    hover_chain        : Vec<u32>,
    is_hot_pressable   : bool,
    solved_field       : Option<SolvedField>,
    field_lines        : Vec<Range<usize>>,
    solved_caret       : Option<ClipRect>,
    preedit            : String,
    composed           : Option<ComposedField>,
    image_placements   : Vec<ImagePlacement>,
}

impl LayoutSolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn elements(&self) -> &[UiElement] {
        &self.frame.elements
    }

    pub fn get_output_flags(&self) -> u32 {
        self.frame.output_flags
    }

    pub fn get_redraw_at_us(&self) -> u64 {
        self.frame.redraw_at_us
    }

    pub fn get_requested_focus(&self) -> u64 {
        self.frame.requested_focus
    }

    pub fn get_frame_bytes_used(&self) -> u32 {
        self.frame.frame_bytes_used
    }

    pub fn find_text_input(&self, id: u64) -> Option<TextInput> {
        self.frame
            .text_inputs
            .iter()
            .copied()
            .find(|input| input.id == id)
    }

    pub fn find_next_text_input(&self, id: u64, is_backward: bool) -> Option<u64> {
        let text_inputs = &self.frame.text_inputs;
        let count = text_inputs.len();
        let position = text_inputs.iter().position(|input| input.id == id)?;
        let step = if is_backward { count - 1 } else { 1 };
        Some(text_inputs[(position + step) % count].id)
    }

    /// The composition of the IME for the text input with focus, drawn by the next `solve` and gone after it.
    pub fn set_preedit(&mut self, preedit: &str) {
        self.preedit.replace_range(.., preedit);
    }

    #[inline]
    pub fn get_element_text(&self, i: usize) -> &str {
        if let Some(composed) = &self.composed
            && composed.index == i
        {
            return &composed.text;
        }
        let elem = &self.frame.elements[i];
        if elem.text_len == 0 || (elem.layout_flags & LAYOUT_RGBA_BUFFER) != 0 {
            return "";
        }
        let start = self.frame.snap_text_offsets[i] as usize;
        &self.frame.text_scratch[start..start + (elem.text_len as usize)]
    }

    pub fn clear(&mut self) {
        self.frame.clear();
        self.forget_solve();
    }

    pub fn begin_host_frame(&mut self, hot_id: u64, clicked_id: u64) -> Ui<&mut LayoutSolver> {
        self.clear();
        let mut hover_ids = [0; FRAME_HOVER_IDS];
        hover_ids[0] = hot_id;
        let frame = FrameContext {
            hot_id,
            clicked_id,
            hover_ids,
            ..FrameContext::default()
        };
        Ui::new(self, &frame)
    }

    pub fn swap_frame(&mut self, frame: &mut CapturedFrame) {
        mem::swap(&mut self.frame, frame);
        self.forget_solve();
    }

    /// Leaves the frame unsolved, so the next `solve` runs every part again and no reader finds the nodes, the visible elements, the field or the caret of the solve before.
    pub(crate) fn forget_solve(&mut self) {
        self.solved_node_count = 0;
        self.intrinsic.clear();
        self.measure_key = None;
        self.place_key = None;
        self.visible_indices.clear();
        self.composed = None;
        self.image_placements.clear();
        // @INVARIANT The lines of a field cut the text of the frame they were solved in, so a frame left unsolved drops the solved field and its caret
        self.solved_field = None;
        self.solved_caret = None;
    }

    /// Lays out the validated snapshot and writes its visible `GpuPrimitive`s into `out_primitives` until it is full, with zero heap allocations once `scratch` is warm.
    /// A part runs only when its inputs changed since it last ran. Pass 1 runs for a new frame and when a preedit is composed now or was in the last solve, `measure_elements` for another size of the View, and `place_elements` for another rect or clamped scroll, so a solve that moves the pointer, the selection or the caret hit tests and emits over the visible elements.
    /// The text input named by `focused_field` gets its caret, its selection and a scroll that keeps the caret inside the field while `follows_caret` holds.
    /// A picture leaves a primitive that draws nothing, which `place_images` fills once the frame has atlas space for its pixels.
    pub fn solve(
        &mut self,
        view_rect: ClipRect,
        scroll_y: i32,
        mouse_x: i32,
        mouse_y: i32,
        pressed_id: u64,
        selection: Option<TextSelection>,
        focused_field: Option<FocusedField>,
        atlas: &impl FontAtlas,
        out_primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        let n = self.frame.elements.len();
        self.solved_field = None;
        self.field_lines.clear();
        self.solved_caret = None;
        self.is_hot_pressable = false;
        let was_composed = self.composed.take().is_some();
        self.image_placements.clear();
        let preedit = mem::take(&mut self.preedit);
        if n == 0 {
            return LayoutSolveResult::default();
        }
        let focused_field = focused_field.map(|focus| self.compose_preedit(focus, &preedit));

        let viewport_w = (view_rect.max_x as i64 - view_rect.min_x as i64).max(0);
        let viewport_h = (view_rect.max_y as i64 - view_rect.min_y as i64).max(0);

        if self.scratch.len() < n {
            self.scratch.resize(n, LayoutNodeScratch::default());
        }
        self.solved_node_count = n;

        // @INVARIANT Pass 1 reads only the elements, their texts with the composed preedit and the baked glyph metrics, so the View's rect, the scroll, the pointer, the selection and a focus with no preedit leave its results as they are. A preedit changes the text of its field, so a solve that composes one and the solve after it run Pass 1 again
        if self.intrinsic.len() != n || was_composed || self.composed.is_some() {
            self.measure_intrinsic_nodes(atlas);
            self.measure_key = None;
        }
        let measure_key = [viewport_w, viewport_h];
        if self.measure_key != Some(measure_key) {
            self.measure_elements(viewport_w, viewport_h, atlas);
            self.measure_key = Some(measure_key);
            self.place_key = None;
        }
        // @INVARIANT Place runs at a scroll inside the content, so a View whose content lost height draws its end in this frame and the hit test lands on what is drawn
        let scroll_y = scroll_y.clamp(0, (self.content_h - clamp_to_i32(viewport_h)).max(0));
        let place_key = PlaceKey {
            view_rect,
            scroll_y,
        };
        if self.place_key != Some(place_key) {
            self.place_elements(place_key);
            self.place_key = Some(place_key);
        }
        if let Some(focus) = focused_field
            && let Some(index) = self.find_field_index(focus.id)
        {
            self.solved_field = Some(self.solve_field_scroll(index, focus, atlas));
        }
        let hot_index = self.find_hot_index(mouse_x, mouse_y);
        let hot_id = hot_index.map_or(0, |index| self.frame.elements[index].id);
        let is_pressed = pressed_id != 0 && hot_id == pressed_id;
        let emitted = if out_primitives.is_empty() {
            LayoutSolveResult::default()
        } else {
            self.emit_primitives(
                view_rect,
                selection,
                focused_field,
                hot_index,
                is_pressed,
                atlas,
                out_primitives,
            )
        };
        LayoutSolveResult {
            hot_id,
            hot_index: hot_index.map(|index| index as u32),
            is_hot_pressable: self.is_hot_pressable,
            content_h: self.content_h,
            ..emitted
        }
    }

    /// Writes the pictures of the last solve into the primitives it left for them in `out_primitives`, at the atlas offsets that `alloc_rgba` hands back for their pixels, and returns how many found no atlas space. A picture with no space keeps the primitive that draws nothing.
    pub fn place_images(
        &self,
        out_primitives: &mut [GpuPrimitive],
        mut alloc_rgba: impl FnMut(&[u8]) -> Option<u32>,
    ) -> usize {
        let mut dropped = 0;
        for placement in &self.image_placements {
            let Some(atlas_offset) = alloc_rgba(&self.frame.rgba_scratch[placement.pixels.clone()])
            else {
                dropped += 1;
                continue;
            };
            out_primitives[placement.primitive_index] = GpuPrimitive {
                kind_and_offset: GpuPrimitive::pack_kind_and_offset(
                    PRIM_KIND_ICON_RGBA,
                    atlas_offset,
                ),
                ..placement.primitive
            };
        }
        dropped
    }

    pub fn find_hot_index(&self, mouse_x: i32, mouse_y: i32) -> Option<usize> {
        self.find_topmost_visible(|index, node| {
            self.frame.elements[index].id != 0 && node.clip_rect.contains(mouse_x, mouse_y)
        })
    }

    pub fn hit_test(&self, mouse_x: i32, mouse_y: i32) -> u64 {
        self.find_hot_index(mouse_x, mouse_y)
            .map_or(0, |index| self.frame.elements[index].id)
    }

    /// The id under the pointer and then the ids of its ancestors that have one, nearest first, with 0 in the slots left.
    pub fn find_hover_ids(&self, mouse_x: i32, mouse_y: i32) -> [u64; FRAME_HOVER_IDS] {
        let mut hover_ids = [0; FRAME_HOVER_IDS];
        let Some(mut index) = self.find_hot_index(mouse_x, mouse_y) else {
            return hover_ids;
        };
        let mut count = 0;
        loop {
            let elem = &self.frame.elements[index];
            if elem.id != 0 {
                hover_ids[count] = elem.id;
                count += 1;
            }
            if index == 0 || count == FRAME_HOVER_IDS {
                return hover_ids;
            }
            index = elem.parent_idx as usize;
        }
    }

    pub fn hit_test_index(&self, mouse_x: i32, mouse_y: i32) -> Option<usize> {
        self.find_topmost_visible(|_, node| node.clip_rect.contains(mouse_x, mouse_y))
    }

    pub fn is_text_input_at(&self, mouse_x: i32, mouse_y: i32) -> bool {
        self.find_hot_index(mouse_x, mouse_y)
            .is_some_and(|index| (self.frame.elements[index].layout_flags & LAYOUT_TEXT_INPUT) != 0)
    }

    pub fn hit_test_text_pos(
        &self,
        mouse_x: i32,
        mouse_y: i32,
        extends_selection: bool,
        picks_glyph_cell: bool,
        atlas: &impl FontAtlas,
    ) -> Option<TextHit> {
        if !extends_selection && self.is_no_select_at(mouse_x, mouse_y) {
            return None;
        }
        let index = self.find_selectable_text_at(mouse_x, mouse_y, atlas)?;
        let mouse_x = i64::from(mouse_x);
        let mouse_y = i64::from(mouse_y);
        let mut hit_on_line = None;
        let mut last_line_end = None;
        let mut first_line_start = None;
        self.for_each_visible_element_line(index, atlas, |line| {
            first_line_start.get_or_insert(line.byte_offset);
            let bottom_y = line.top_y + line.line_h;
            if mouse_y >= line.top_y && mouse_y < bottom_y {
                let line_x = clamp_to_i32(mouse_x - line.start_x);
                let offset = find_nearest_char_boundary(
                    atlas,
                    line.text,
                    line.font_size,
                    line_x,
                    picks_glyph_cell,
                );
                hit_on_line = Some(line.byte_offset + offset);
            } else if mouse_y >= bottom_y {
                last_line_end = Some(line.byte_offset + line.text.len());
            }
        });
        let byte_offset = if extends_selection {
            hit_on_line.or(last_line_end).or(first_line_start)
        } else {
            hit_on_line
        };
        Some(TextHit {
            pos: TextPos {
                element_index: index,
                byte_offset: byte_offset?,
            },
            is_on_line: hit_on_line.is_some(),
        })
    }

    /// The byte of the text input `field_id` nearest to the pointer, or the start of the glyph under it while `picks_glyph_cell` holds, on the last line that starts above it, with the scroll of the last solve.
    pub fn hit_test_input_byte(
        &self,
        field_id: u64,
        mouse_x: i32,
        mouse_y: i32,
        picks_glyph_cell: bool,
        atlas: &impl FontAtlas,
    ) -> Option<usize> {
        let index = self
            .find_field_index(field_id)
            .filter(|&index| index < self.count_solved_nodes())?;
        let mut byte = None;
        self.for_each_visible_element_line(index, atlas, |line| {
            if byte.is_none() || line.top_y <= i64::from(mouse_y) {
                let line_x = clamp_to_i32(i64::from(mouse_x) - line.start_x);
                let offset = find_nearest_char_boundary(
                    atlas,
                    line.text,
                    line.font_size,
                    line_x,
                    picks_glyph_cell,
                );
                byte = Some(line.byte_offset + offset);
            }
        });
        byte
    }

    pub fn collect_selected_text(&self, selection: TextSelection) -> Option<String> {
        let range = selection.to_range(self.count_solved_nodes())?;
        let mut selected = String::new();
        let mut previous_rect: Option<NodeRect> = None;
        for i in range.start.element_index..=range.end.element_index {
            let Some(bytes) = self.find_selected_bytes(i, &range) else {
                continue;
            };
            let rect = self.get_node_rect(i);
            if let Some(previous) = previous_rect {
                let shares_line = previous.y < rect.y + rect.h && rect.y < previous.y + previous.h;
                selected.push(if shares_line { ' ' } else { '\n' });
            }
            selected.push_str(&self.get_element_text(i)[bytes]);
            previous_rect = Some(rect);
        }
        (!selected.is_empty()).then_some(selected)
    }

    pub fn count_solved_nodes(&self) -> usize {
        self.solved_node_count
    }

    pub fn get_node_clip(&self, index: usize) -> ClipRect {
        self.get_solved_nodes()[index].clip_rect
    }

    pub fn get_node_rect(&self, index: usize) -> NodeRect {
        let scratch = &self.get_solved_nodes()[index];
        NodeRect {
            x: clamp_to_i32(scratch.x),
            y: clamp_to_i32(scratch.y),
            w: clamp_to_i32(scratch.w),
            h: clamp_to_i32(scratch.h),
        }
    }

    /// The scroll in pixels the last solve gave the text input with focus, which the Host keeps for the next one.
    pub fn get_field_scroll(&self) -> [i32; 2] {
        self.solved_field.map_or([0, 0], |field| {
            [field.scroll_x, field.scroll_y].map(clamp_to_i32)
        })
    }

    /// How far the text input with focus can scroll on each axis, in pixels. A field of one line scrolls sideways and a wrapping field scrolls its lines, so one of the two is 0.
    pub fn get_field_max_scroll(&self) -> [i32; 2] {
        self.solved_field.map_or([0, 0], |field| {
            [field.max_scroll_x, field.max_scroll_y].map(clamp_to_i32)
        })
    }

    /// Where the caret of the text input `field_id` lands `step` lines from the line of `caret`, at `x` inside the line or at the x of `caret` inside its line, in the layout of the last solve.
    pub fn find_field_byte(
        &self,
        field_id: u64,
        caret: usize,
        step: isize,
        x: Option<i32>,
        atlas: &impl FontAtlas,
    ) -> Option<CaretTarget> {
        let field = self.solved_field?;
        let elem = self.frame.elements[field.index];
        if elem.id != field_id {
            return None;
        }
        let text = self.get_element_text(field.index);
        let font_size = elem.font_size.max(1);
        let lines = &self.field_lines;
        let caret_line = lines.iter().rposition(|line| line.start <= caret)?;
        let line = lines.get(caret_line.checked_add_signed(step)?)?;
        let x = x.unwrap_or_else(|| {
            let own = &lines[caret_line];
            let caret = text.floor_char_boundary(caret).clamp(own.start, own.end);
            measure_text_width(atlas, &text[own.start..caret], font_size)
        });
        let nearest = find_nearest_char_boundary(atlas, &text[line.clone()], font_size, x, false);
        Some(CaretTarget {
            byte: line.start + nearest,
            x,
        })
    }

    pub fn get_caret_rect(&self) -> Option<ClipRect> {
        self.solved_caret
    }

    // @INVARIANT A new frame zeroes the count of solved nodes and the scratch keeps the geometry of earlier frames, so every reader outside a solve indexes the scratch through this slice and an index on a frame that was not solved fails
    fn get_solved_nodes(&self) -> &[LayoutNodeScratch] {
        &self.scratch[..self.solved_node_count]
    }

    fn is_element_selectable(&self, index: usize) -> bool {
        let text = self.get_element_text(index);
        !text.is_empty()
            && !self.get_solved_nodes()[index].no_select
            && !text.starts_with(|ch| (ICON_CLOSE..=ICON_NEW_VIEW).contains(&ch))
    }

    fn is_no_select_at(&self, mouse_x: i32, mouse_y: i32) -> bool {
        self.find_topmost_visible(|index, node| {
            (self.frame.elements[index].id != 0 || node.no_select)
                && node.clip_rect.contains(mouse_x, mouse_y)
        })
        .is_some_and(|index| self.get_solved_nodes()[index].no_select)
    }

    fn find_topmost_visible(
        &self,
        is_hit: impl Fn(usize, &LayoutNodeScratch) -> bool,
    ) -> Option<usize> {
        let solved_nodes = self.get_solved_nodes();
        self.visible_indices
            .iter()
            .rev()
            .map(|&index| index as usize)
            .find(|&index| is_hit(index, &solved_nodes[index]))
    }

    fn find_selectable_text_at(
        &self,
        mouse_x: i32,
        mouse_y: i32,
        atlas: &impl FontAtlas,
    ) -> Option<usize> {
        let visible = &self.visible_indices;
        let empty = HitTreeNode {
            is_text: false,
            first_child: None,
            next_sibling: None,
            nearest_text_distance: u128::MAX,
        };
        let mut nodes = vec![empty; visible.len()];
        for position in (0..visible.len()).rev() {
            let index = visible[position] as usize;
            if self.is_element_selectable(index) && self.has_visible_line(index, atlas) {
                nodes[position].is_text = true;
                nodes[position].nearest_text_distance = self
                    .get_node_rect(index)
                    .calculate_distance_squared(mouse_x, mouse_y);
            }
            let node = nodes[position];
            if !node.holds_text() {
                continue;
            }
            let Some(parent) = self.find_parent_position(position) else {
                continue;
            };
            nodes[position].next_sibling = nodes[parent].first_child;
            nodes[parent].first_child = Some(position as u32);
            nodes[parent].nearest_text_distance = nodes[parent]
                .nearest_text_distance
                .min(node.nearest_text_distance);
        }
        let start = self.find_topmost_visible(|index, node| {
            let elem = &self.frame.elements[index];
            let is_filled =
                (elem.layout_flags & LAYOUT_RGBA_BUFFER) != 0 || (elem.bg_color & 0xFF) != 0;
            (elem.id != 0 || elem.text_len > 0 || is_filled)
                && node.clip_rect.contains(mouse_x, mouse_y)
        });
        let mut position = start
            .and_then(|index| visible.binary_search(&(index as u32)).ok())
            .unwrap_or(0);
        while !nodes.get(position)?.holds_text() {
            position = self.find_parent_position(position)?;
        }
        while !nodes[position].is_text {
            position = self.find_child_for_pointer(&nodes, position, mouse_x, mouse_y)?;
        }
        Some(visible[position] as usize)
    }

    fn find_child_for_pointer(
        &self,
        nodes: &[HitTreeNode],
        parent: usize,
        mouse_x: i32,
        mouse_y: i32,
    ) -> Option<usize> {
        let children = || {
            iter::successors(nodes[parent].first_child, |&child| {
                nodes[child as usize].next_sibling
            })
            .map(|child| child as usize)
        };
        let element_of = |position: usize| self.visible_indices[position] as usize;
        let node_of = |position: usize| &self.get_solved_nodes()[element_of(position)];
        let flags_of = |position: usize| self.frame.elements[element_of(position)].layout_flags;
        let in_flow = || children().filter(|&child| (flags_of(child) & LAYOUT_OVERLAY) == 0);
        let top = |child: usize| node_of(child).y;
        let Some(line) = in_flow()
            .filter(|&child| top(child) <= i64::from(mouse_y))
            .max_by_key(|&child| top(child))
            .or_else(|| in_flow().min_by_key(|&child| top(child)))
        else {
            return children().min_by_key(|&child| nodes[child].nearest_text_distance);
        };
        let flags = flags_of(parent);
        if (flags & LAYOUT_ROW) == 0 {
            return Some(line);
        }
        let is_masonry = (flags & MASONRY_FLAGS) == MASONRY_FLAGS;
        let line_node = node_of(line);
        let distance = |child: usize| {
            self.get_node_rect(element_of(child))
                .calculate_distance_squared(mouse_x, mouse_y)
        };
        in_flow()
            .filter(|&child| {
                let node = node_of(child);
                is_masonry || (node.y < line_node.y + line_node.h && line_node.y < node.y + node.h)
            })
            .min_by_key(|&child| distance(child))
    }

    fn find_parent_position(&self, position: usize) -> Option<usize> {
        let parent = self.frame.elements[self.visible_indices[position] as usize].parent_idx;
        self.visible_indices[..position].binary_search(&parent).ok()
    }

    fn has_visible_line(&self, index: usize, atlas: &impl FontAtlas) -> bool {
        let mut has_line = false;
        self.for_each_visible_element_line(index, atlas, |_| has_line = true);
        has_line
    }

    fn find_field_index(&self, id: u64) -> Option<usize> {
        self.find_text_input(id)
            .map(|input| input.index)
            .or_else(|| {
                self.frame
                    .elements
                    .iter()
                    .position(|elem| elem.id == id && (elem.layout_flags & LAYOUT_TEXT_INPUT) != 0)
            })
    }

    fn find_selected_bytes(&self, index: usize, range: &Range<TextPos>) -> Option<Range<usize>> {
        let is_inside = (range.start.element_index..=range.end.element_index).contains(&index);
        if !is_inside || !self.is_element_selectable(index) {
            return None;
        }
        let text = self.get_element_text(index);
        let start = if index == range.start.element_index {
            text.floor_char_boundary(range.start.byte_offset)
        } else {
            0
        };
        let end = if index == range.end.element_index {
            text.floor_char_boundary(range.end.byte_offset)
        } else {
            text.len()
        };
        (start < end).then_some(start..end)
    }

    // @PERF Stays out of line, so `solve` carries only the code that runs on every call
    #[inline(never)]
    fn measure_intrinsic_nodes(&mut self, atlas: &impl FontAtlas) {
        let n = self.frame.elements.len();
        self.intrinsic.clear();
        self.intrinsic.resize(n, IntrinsicNode::default());
        self.child_width_maxima.clear();
        self.child_width_maxima
            .resize(n, ChildWidthMaxima::default());
        self.expand_h_indices.clear();
        // @INVARIANT The minimum widths follow the elements and their texts, so every run of Pass 1 drops them and the next row in deficit measures them again
        self.min_widths.clear();
        // @INVARIANT The owners follow the ids and the parents of the elements, so every run of Pass 1 drops them and the next paint finds them again
        self.owners.clear();
        for i in (0..n).rev() {
            let elem = self.frame.elements[i];
            let flags = elem.layout_flags;
            if i > 0 && (flags & LAYOUT_EXPAND_H) != 0 {
                self.expand_h_indices.push(i as u32);
            }
            // @INVARIANT A wrapping text or a text input that expands takes its width from the parent, so a long text never widens the row it sits in
            let fills_width =
                (flags & LAYOUT_EXPAND_W) != 0 && (flags & (LAYOUT_WRAP | LAYOUT_TEXT_INPUT)) != 0;
            let has_text = elem.text_len > 0 || (flags & LAYOUT_TEXT_INPUT) != 0;
            let measures_width =
                elem.width == 0 && has_text && !fills_width && (flags & LAYOUT_RGBA_BUFFER) == 0;
            let counts_lines =
                elem.height == 0 && has_text && (flags & (LAYOUT_RGBA_BUFFER | LAYOUT_WRAP)) == 0;
            let text = if measures_width || counts_lines {
                let text = self.get_element_text(i);
                measure_unwrapped_text(atlas, text, elem.font_size, measures_width)
            } else {
                UnwrappedText::default()
            };

            let pref = if (flags & LAYOUT_WIDTH_PERMILLE) != 0 {
                0
            } else if elem.width > 0 {
                elem.width as i64
            } else {
                let node = self.intrinsic[i];
                let maxima = self.child_width_maxima[i];
                let is_row = (flags & LAYOUT_ROW) != 0;
                let is_wrap = (flags & LAYOUT_WRAP) != 0;
                let pad_h = (elem.padding[1] as i64) + (elem.padding[3] as i64);
                let gaps = i64::from(node.child_count.saturating_sub(1)) * (elem.gap as i64);
                let child_content_w = if is_row && !is_wrap {
                    // @INVARIANT Pass 2 gives every expanding child its basis plus an equal share, so a row with no width holds the widest expanding content in each share
                    let expand_extra = i64::from(node.expand_w_count) * maxima.max_expand_extra;
                    node.used_child_w + expand_extra + gaps
                } else if is_row {
                    node.used_child_w + gaps
                } else {
                    maxima.max_child_w
                };
                let text_w = if (flags & LAYOUT_RGBA_BUFFER) != 0 {
                    (elem.bg_color & 0xFFFF) as i64
                } else {
                    i64::from(text.w)
                };
                let is_sized_field = (flags & LAYOUT_TEXT_INPUT) != 0 && !fills_width;
                let caret_w = if is_sized_field { CARET_WIDTH_PX } else { 0 };
                // @INVARIANT A row with no width doubles the widest expanding content of its children at every level of nesting, so every preferred width is cut at `MAX_PREF_W` and the sums and the product of the widths of a frame stay inside `i64` in Passes 1 to 4
                (child_content_w.max(text_w + caret_w) + pad_h).min(MAX_PREF_W)
            };
            self.intrinsic[i].pref_w = pref;
            self.intrinsic[i].text_lines = text.line_count;

            if i > 0 && (flags & LAYOUT_OVERLAY) == 0 {
                let p = elem.parent_idx as usize;
                let is_expand_w =
                    (flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == LAYOUT_EXPAND_W;
                // @INVARIANT Iterating in reverse from `N - 1` down to `1` and prepending `i` to the `first_child` of its parent builds the sibling list in forward order
                self.intrinsic[i].next_sibling = self.intrinsic[p].first_child;
                self.intrinsic[p].first_child = i as u32;
                self.intrinsic[p].child_count += 1;
                let maxima = &mut self.child_width_maxima[p];
                maxima.max_child_w = maxima.max_child_w.max(pref);
                // @PERF The parent flags are read for an expanding or a permille child only. Reading them for every child cost 40 µs per solve of the 100,000 dashboard elements
                if is_expand_w
                    && (self.frame.elements[p].layout_flags & (LAYOUT_ROW | LAYOUT_WRAP))
                        == LAYOUT_ROW
                {
                    let basis = elem.width as i64;
                    maxima.max_expand_extra = maxima.max_expand_extra.max(pref - basis);
                    self.intrinsic[p].used_child_w += basis;
                } else {
                    self.intrinsic[p].used_child_w += pref;
                }
                if is_expand_w {
                    self.intrinsic[p].expand_w_count += 1;
                }
                if (flags & LAYOUT_WIDTH_PERMILLE) != 0
                    && (self.frame.elements[p].layout_flags & (LAYOUT_ROW | LAYOUT_WRAP))
                        == LAYOUT_ROW
                {
                    self.intrinsic[p].permille_child_count += 1;
                }
            }
        }
    }

    // @PERF Stays out of line, so `solve` carries only the decisions
    #[inline(never)]
    fn measure_elements(&mut self, viewport_w: i64, viewport_h: i64, atlas: &impl FontAtlas) {
        let n = self.frame.elements.len();

        // =========================================================================
        // PASS 2 Final Widths, Parent Bound & `LAYOUT_EXPAND_W` Shares (Forward 0 .. N)
        // =========================================================================
        for i in 0..n {
            let elem = self.frame.elements[i];
            let flags = elem.layout_flags;
            let is_permille = (flags & LAYOUT_WIDTH_PERMILLE) != 0;
            let is_expand_w =
                (flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == LAYOUT_EXPAND_W;
            let intrinsic = self.intrinsic[i];
            self.scratch[i].w = intrinsic.pref_w;
            self.scratch[i].remaining_expand_w_count = intrinsic.expand_w_count;
            self.scratch[i].used_child_h = 0;
            self.scratch[i].max_child_h = 0;
            self.scratch[i].remaining_expand_h_count = 0;

            if i == 0 {
                if is_permille {
                    self.scratch[0].w = calculate_permille_width(viewport_w, elem.width);
                } else if elem.width == 0 || is_expand_w {
                    self.scratch[0].w = viewport_w;
                }
            } else {
                let p = elem.parent_idx as usize;
                let p_flags = self.frame.elements[p].layout_flags;
                let p_inner_w = self.scratch[p].inner_w;
                let width = elem.width as i64;
                if (flags & LAYOUT_OVERLAY) == 0
                    && (p_flags & LAYOUT_ROW) != 0
                    && (p_flags & LAYOUT_WRAP) == 0
                {
                    let count = self.scratch[p].remaining_expand_w_count;
                    if is_expand_w && count > 0 {
                        // @INVARIANT Pass 1 counted the basis of this child in the used width of the row, so the basis plus the share keeps the sum exact to the pixel. In a row in deficit the share is 0 and the free width stays negative for the fit children after it
                        let share = self.scratch[p].remaining_free_w.max(0) / i64::from(count);
                        self.scratch[i].w = width + share;
                        self.scratch[p].remaining_free_w -= share;
                        self.scratch[p].remaining_expand_w_count -= 1;
                    } else if is_permille || self.scratch[p].remaining_free_w < 0 {
                        // @INVARIANT The row wrote the width of every permille child, and in deficit the width of every child with neither flag, into the `inner_w` of the child in its own visit, which comes first. No visit reads the `inner_w` of a node before the visit of that node writes it below, and the count of the row sends every expanding child to the share above
                        self.scratch[i].w = self.scratch[i].inner_w;
                    }
                } else if is_permille {
                    self.scratch[i].w = calculate_permille_width(p_inner_w, elem.width);
                } else if is_expand_w {
                    if (flags & LAYOUT_OVERLAY) == 0
                        && width > 0
                        && (p_flags & MASONRY_FLAGS) == MASONRY_FLAGS
                    {
                        let gap = self.frame.elements[p].gap as i64;
                        self.scratch[i].w = calculate_masonry_column_width(p_inner_w, gap, width);
                    } else {
                        self.scratch[i].w = width.max(p_inner_w);
                    }
                } else if elem.width == 0 && (flags & LAYOUT_RGBA_BUFFER) == 0 {
                    // @INVARIANT The shader stretches a pixel buffer over its box, so a buffer keeps the width of its pixels past the parent
                    self.scratch[i].w = self.scratch[i].w.min(p_inner_w);
                }
            }

            let pad_h = (elem.padding[1] as i64) + (elem.padding[3] as i64);
            let inner_w = (self.scratch[i].w - pad_h).max(0);
            self.scratch[i].inner_w = inner_w;
            let total_gaps_w =
                i64::from(intrinsic.child_count.saturating_sub(1)) * (elem.gap as i64);
            let mut free_w = inner_w - intrinsic.used_child_w - total_gaps_w;
            if intrinsic.permille_child_count > 0 {
                free_w -= self.hand_out_permille_widths(i, inner_w);
            }
            if free_w < 0 && (flags & (LAYOUT_ROW | LAYOUT_WRAP)) == LAYOUT_ROW {
                self.hand_out_shrunk_widths(i, -free_w);
            }
            // @INVARIANT The free width keeps its sign, so the fit children of a row in deficit find it negative, and the share and the centering of a row read it through `.max(0)`. A column and a wrap row store a value with no meaning for them, which no visit reads
            self.scratch[i].remaining_free_w = free_w;
        }

        // =========================================================================
        // PASS 3 Wrap & Intrinsic Heights (Reverse N - 1 ..= 0)
        // =========================================================================
        for i in (0..n).rev() {
            let elem = self.frame.elements[i];
            let flags = elem.layout_flags;
            let is_row = (flags & LAYOUT_ROW) != 0;
            let is_wrap = (flags & LAYOUT_WRAP) != 0;
            let is_masonry = is_row && is_wrap && (flags & LAYOUT_MASONRY) != 0;

            let h = if elem.height > 0 {
                elem.height as i64
            } else {
                let pad_v = (elem.padding[0] as i64) + (elem.padding[2] as i64);
                let gap = elem.gap as i64;
                let inner_w = self.scratch[i].inner_w;
                let child_content_h = if is_masonry {
                    self.place_masonry_children(i, 0, 0)
                } else if is_row && is_wrap {
                    let mut wrapped_h = 0;
                    let mut line_start = self.intrinsic[i].first_child;
                    while line_start != 0 {
                        let line = self.measure_wrap_line(line_start, inner_w, gap);
                        wrapped_h += line.h + gap;
                        line_start = line.next_line_start;
                    }
                    (wrapped_h - gap).max(0)
                } else if is_row {
                    self.scratch[i].max_child_h
                } else {
                    let child_count = self.intrinsic[i].child_count;
                    self.scratch[i].used_child_h + i64::from(child_count.saturating_sub(1)) * gap
                };
                let text_h = if (flags & LAYOUT_RGBA_BUFFER) != 0 {
                    (elem.bg_color >> 16) as i64
                } else if elem.text_len > 0 || (flags & LAYOUT_TEXT_INPUT) != 0 {
                    let font_size = elem.font_size.max(1);
                    let lines = if is_wrap {
                        count_text_lines(self.get_element_text(i), font_size, Some(inner_w), atlas)
                    } else {
                        i64::from(self.intrinsic[i].text_lines)
                    };
                    lines * (atlas.line_height(font_size) as i64)
                } else {
                    0
                };
                child_content_h.max(text_h) + pad_v
            };
            self.scratch[i].h = h;
            self.calculate_inner_height(i);

            if i > 0 && (flags & LAYOUT_OVERLAY) == 0 {
                let p = elem.parent_idx as usize;
                self.scratch[p].used_child_h += h;
                self.scratch[p].max_child_h = self.scratch[p].max_child_h.max(h);
                if (flags & LAYOUT_EXPAND_H) != 0 {
                    self.scratch[p].remaining_expand_h_count += 1;
                }
            }
        }

        // @INVARIANT The content height is the root as Pass 3 measured it, because the root then stretches to the viewport and that height would allow no scroll
        self.content_h = clamp_to_i32(self.scratch[0].h);
        let root = self.frame.elements[0];
        if root.height == 0 || (root.layout_flags & LAYOUT_EXPAND_H) != 0 {
            self.scratch[0].h = viewport_h;
            self.calculate_inner_height(0);
        }
        // @INVARIANT Pass 1 lists every node with `LAYOUT_EXPAND_H` in descending order, so this walk from the end of the list reaches a parent before its expanding children, and a parent without the flag keeps the height Pass 3 gave it
        for position in (0..self.expand_h_indices.len()).rev() {
            let i = self.expand_h_indices[position] as usize;
            let elem = self.frame.elements[i];
            let flags = elem.layout_flags;
            let p = elem.parent_idx as usize;
            let p_flags = self.frame.elements[p].layout_flags;
            if (flags & LAYOUT_OVERLAY) == 0 && (p_flags & LAYOUT_ROW) == 0 {
                let count = self.scratch[p].remaining_expand_h_count;
                if count > 0 {
                    let share = self.scratch[p].remaining_free_h / i64::from(count);
                    self.scratch[i].h += share;
                    self.scratch[p].remaining_free_h -= share;
                    self.scratch[p].remaining_expand_h_count -= 1;
                }
            } else if (flags & LAYOUT_OVERLAY) != 0 || (p_flags & LAYOUT_WRAP) == 0 {
                self.scratch[i].h = self.scratch[i].h.max(self.scratch[p].inner_h);
            }
            self.calculate_inner_height(i);
        }
    }

    #[inline(always)]
    fn calculate_inner_height(&mut self, index: usize) {
        let elem = &self.frame.elements[index];
        let pad_v = (elem.padding[0] as i64) + (elem.padding[2] as i64);
        let inner_h = (self.scratch[index].h - pad_v).max(0);
        self.scratch[index].inner_h = inner_h;
        let child_count = self.intrinsic[index].child_count;
        let total_gaps_h = i64::from(child_count.saturating_sub(1)) * (elem.gap as i64);
        self.scratch[index].remaining_free_h =
            (inner_h - self.scratch[index].used_child_h - total_gaps_h).max(0);
    }

    // @PERF Stays cold and out of line, so the Pass 2 loop keeps its registers and its stack frame for the rows with no permille child, the lesson of `record_image_placement` in Pass 4
    #[cold]
    #[inline(never)]
    fn hand_out_permille_widths(&mut self, row: usize, inner_w: i64) -> i64 {
        let mut permille_before = 0;
        let mut width_before = 0;
        let mut child = self.intrinsic[row].first_child as usize;
        while child != 0 {
            let elem = self.frame.elements[child];
            if (elem.layout_flags & LAYOUT_WIDTH_PERMILLE) != 0 {
                let permille_after = permille_before + i128::from(elem.width.min(MAX_PERMILLE));
                let width_after = i128::from(inner_w) * permille_after / i128::from(MAX_PERMILLE);
                let width_after = i64::try_from(width_after).unwrap_or(i64::MAX);
                self.scratch[child].inner_w = width_after - width_before;
                permille_before = permille_after;
                width_before = width_after;
            }
            child = self.intrinsic[child].next_sibling as usize;
        }
        width_before
    }

    // @PERF Stays cold and out of line like `hand_out_permille_widths`, so the Pass 2 loop pays one check for a node whose children fit
    // @INVARIANT Every minimum width lies between 0 and the preferred width, and an expanding child counts its basis on both sides, so the rooms of the children with neither flag add up to `room_w`, the running sum hands out exactly `loss_w`, which is 0 when `room_w` is 0, and no loss passes the room of its child
    #[cold]
    #[inline(never)]
    fn hand_out_shrunk_widths(&mut self, row: usize, deficit: i64) {
        if self.min_widths.is_empty() {
            self.measure_min_widths();
        }
        let room_w = self.intrinsic[row].used_child_w - self.min_widths[row].child_min_w;
        let loss_w = i128::from(deficit.min(room_w));
        let mut room_before = 0;
        let mut loss_before = 0;
        let mut child = self.intrinsic[row].first_child as usize;
        while child != 0 {
            let flags = self.frame.elements[child].layout_flags;
            if (flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == 0 {
                let pref_w = self.intrinsic[child].pref_w;
                let room_after = room_before + i128::from(pref_w - self.min_widths[child].min_w);
                let loss_after = loss_w * room_after / i128::from(room_w.max(1));
                self.scratch[child].inner_w = pref_w - (loss_after - loss_before) as i64;
                room_before = room_after;
                loss_before = loss_after;
            }
            child = self.intrinsic[child].next_sibling as usize;
        }
    }

    // @PERF Runs for the first row in deficit after a Pass 1, so a frame whose rows all fit pays nothing for the minimum widths. Written into Pass 1 they left a fresh frame of the 100,006 element dashboard 8 to 10 % slower
    // @INVARIANT The reverse order hands every node the minimum of its children before its own visit. A node with a text that does not wrap or with a pixel buffer keeps its preferred width, which for a leaf is its text, its caret and its padding
    #[cold]
    #[inline(never)]
    fn measure_min_widths(&mut self) {
        let n = self.frame.elements.len();
        self.min_widths.resize(n, MinWidthNode::default());
        for i in (0..n).rev() {
            let elem = self.frame.elements[i];
            let flags = elem.layout_flags;
            let pref_w = self.intrinsic[i].pref_w;
            let has_text = elem.text_len > 0 || (flags & LAYOUT_TEXT_INPUT) != 0;
            let keeps_pref_w =
                (flags & LAYOUT_RGBA_BUFFER) != 0 || (has_text && (flags & LAYOUT_WRAP) == 0);
            let min_w = if (flags & LAYOUT_WIDTH_PERMILLE) != 0 {
                0
            } else if elem.width > 0 {
                elem.width as i64
            } else if keeps_pref_w {
                pref_w
            } else {
                let pad_h = (elem.padding[1] as i64) + (elem.padding[3] as i64);
                let gaps = if (flags & (LAYOUT_ROW | LAYOUT_WRAP)) == LAYOUT_ROW {
                    i64::from(self.intrinsic[i].child_count.saturating_sub(1)) * (elem.gap as i64)
                } else {
                    0
                };
                (self.min_widths[i].child_min_w + gaps + pad_h).min(pref_w)
            };
            self.min_widths[i].min_w = min_w;
            if i > 0 && (flags & LAYOUT_OVERLAY) == 0 {
                let p = elem.parent_idx as usize;
                let p_flags = self.frame.elements[p].layout_flags;
                let child_min_w = &mut self.min_widths[p].child_min_w;
                if (p_flags & (LAYOUT_ROW | LAYOUT_WRAP)) != LAYOUT_ROW {
                    *child_min_w = (*child_min_w).max(min_w);
                } else if (flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == LAYOUT_EXPAND_W {
                    *child_min_w += elem.width as i64;
                } else {
                    *child_min_w += min_w;
                }
            }
        }
    }

    // @PERF Stays out of line, so `solve` carries only the decisions
    #[inline(never)]
    fn place_elements(&mut self, placed: PlaceKey) {
        let PlaceKey {
            view_rect,
            scroll_y,
        } = placed;
        let n = self.frame.elements.len();
        self.visible_indices.clear();
        for i in 0..n {
            let elem = self.frame.elements[i];
            let flags = elem.layout_flags;
            let parent_no_select = i > 0 && self.scratch[elem.parent_idx as usize].no_select;
            // @INVARIANT A text input and everything inside it stay out of the page selection, because the field has a separate caret and selection
            self.scratch[i].no_select =
                (flags & (LAYOUT_NO_SELECT | LAYOUT_TEXT_INPUT)) != 0 || parent_no_select;

            let parent_clip = if i == 0 {
                self.scratch[0].x = view_rect.min_x as i64;
                self.scratch[0].y = view_rect.min_y as i64;
                view_rect
            } else {
                let p = elem.parent_idx as usize;
                let p_elem = self.frame.elements[p];
                let p_flags = p_elem.layout_flags;
                let p_gap = p_elem.gap as i64;
                let p_is_row = (p_flags & LAYOUT_ROW) != 0;
                let p_is_wrap = (p_flags & LAYOUT_WRAP) != 0;
                let p_align_cross = (p_flags & ALIGN_CENTER_CROSS) != 0;

                let cw = self.scratch[i].w;
                let ch = self.scratch[i].h;

                if (flags & LAYOUT_OVERLAY) != 0 {
                    let p_inner_x = self.scratch[p].x + (p_elem.padding[3] as i64);
                    let p_inner_y = self.scratch[p].y + (p_elem.padding[0] as i64);
                    let free_w = (self.scratch[p].inner_w - cw).max(0);
                    let free_h = (self.scratch[p].inner_h - ch).max(0);
                    let anchor_x = if (flags & ANCHOR_CENTER_X) != 0 {
                        free_w / 2
                    } else if (flags & ANCHOR_RIGHT) != 0 {
                        free_w
                    } else {
                        0
                    };
                    let anchor_y = if (flags & ANCHOR_CENTER_Y) != 0 {
                        free_h / 2
                    } else if (flags & ANCHOR_BOTTOM) != 0 {
                        free_h
                    } else {
                        0
                    };
                    self.scratch[i].x = p_inner_x + anchor_x;
                    self.scratch[i].y = p_inner_y + anchor_y;
                } else if p_is_row && p_is_wrap && (p_flags & LAYOUT_MASONRY) != 0 {
                    // @INVARIANT The cursor step of the masonry parent placed this child, because the parent comes first in index order
                } else if p_is_row && p_is_wrap {
                    let child = i as u32;
                    let is_first_line = child == self.intrinsic[p].first_child;
                    if is_first_line || child == self.scratch[p].next_line_start {
                        let p_inner_w = self.scratch[p].inner_w;
                        let line = self.measure_wrap_line(child, p_inner_w, p_gap);
                        if !is_first_line {
                            self.scratch[p].cursor_y += self.scratch[p].line_max_h + p_gap;
                        }
                        let center_x = if (p_flags & ALIGN_CENTER_MAIN) != 0 {
                            (p_inner_w - line.w).max(0) / 2
                        } else {
                            0
                        };
                        self.scratch[p].cursor_x =
                            self.scratch[p].x + (p_elem.padding[3] as i64) + center_x;
                        self.scratch[p].line_max_h = line.h;
                        self.scratch[p].next_line_start = line.next_line_start;
                    } else {
                        self.scratch[p].cursor_x += p_gap;
                    }
                    let cross_off = if p_align_cross {
                        (self.scratch[p].line_max_h - ch).max(0) / 2
                    } else {
                        0
                    };
                    self.scratch[i].x = self.scratch[p].cursor_x;
                    self.scratch[i].y = self.scratch[p].cursor_y + cross_off;
                    self.scratch[p].cursor_x += cw;
                } else if p_is_row {
                    let cross_off = if p_align_cross {
                        (self.scratch[p].inner_h - ch).max(0) / 2
                    } else {
                        0
                    };
                    self.scratch[i].x = self.scratch[p].cursor_x;
                    self.scratch[i].y = self.scratch[p].cursor_y + cross_off;
                    self.scratch[p].cursor_x += cw + p_gap;
                } else {
                    let cross_off = if p_align_cross {
                        (self.scratch[p].inner_w - cw).max(0) / 2
                    } else {
                        0
                    };
                    self.scratch[i].x = self.scratch[p].cursor_x + cross_off;
                    self.scratch[i].y = self.scratch[p].cursor_y;
                    self.scratch[p].cursor_y += ch + p_gap;
                }

                self.calculate_content_clip(p)
            };

            let mut start_x = self.scratch[i].x + (elem.padding[3] as i64);
            let mut start_y = self.scratch[i].y + (elem.padding[0] as i64);
            if i == 0 {
                start_y -= scroll_y as i64;
            }

            let is_row = (flags & LAYOUT_ROW) != 0;
            let is_wrap = (flags & LAYOUT_WRAP) != 0;
            // @INVARIANT Measure leaves the expand counts and the free space after the expanding children took their shares, and the last share takes all that is left, so a line with expanding children centers by 0
            if (flags & ALIGN_CENTER_MAIN) != 0 {
                if is_row && !is_wrap && self.scratch[i].remaining_expand_w_count == 0 {
                    start_x += self.scratch[i].remaining_free_w.max(0) / 2;
                } else if !is_row && self.scratch[i].remaining_expand_h_count == 0 {
                    start_y += self.scratch[i].remaining_free_h / 2;
                }
            }
            self.scratch[i].cursor_x = start_x;
            self.scratch[i].cursor_y = start_y;
            if is_row && is_wrap && (flags & LAYOUT_MASONRY) != 0 {
                self.place_masonry_children(i, start_x, start_y);
            }

            let LayoutNodeScratch { x, y, w, h, .. } = self.scratch[i];
            // @INVARIANT The box of an element clips against the clip of its parent, so a drop shadow reaches past the box, while the glyphs, the children and the hit test of the element clip against its `clip_rect`
            let self_clip = parent_clip.intersect(ClipRect::from_rect_i64(x, y, w, h));
            self.scratch[i].clip_rect = self_clip;

            // @INVARIANT The visible list holds every element whose box grown by its shadow meets the parent clip, which includes every element with a clip that is not empty, so emit and the hit tests find in it all they draw or hit
            if !self_clip.is_empty() || (elem.shadow_blur > 0 && w > 0 && h > 0) {
                let shadow_pad = (elem.shadow_blur as i64) * 2;
                let shadow_box = ClipRect::from_rect_i64(
                    x - shadow_pad,
                    y - shadow_pad,
                    w + shadow_pad * 2,
                    h + shadow_pad * 2,
                );
                if !parent_clip.intersect(shadow_box).is_empty() {
                    self.visible_indices.push(i as u32);
                }
            }
        }
    }

    // @PERF Stays out of line, so `solve` carries only the decisions
    // @PERF The primitives are written straight into the mapped ring slot. Five points keep it fast.
    // (1) The slot is write-combining memory behind PCIe. One read from it costs 1 to 2 µs at Gen1, so
    //     the solver never reads the slot back. It only writes and keeps the `written` cursor in a local.
    // (2) The writes happen one primitive at a time inside this loop, so the transfer over the link runs
    //     while the solver computes the next primitive. A `Vec` with one memcpy at the end measured
    //     12 % slower at 17,074 primitives (880 µs against 775 µs on the RTX 3070).
    // (3) The store kind makes no difference. memcpy, SSE2 aligned stores, SSE2 and AVX2 non-temporal
    //     stores all measured 23 GB/s into the BAR and 31 GB/s into system memory from 512 KB to 4 MB.
    // (4) The bandwidth is the link's. The GPU idles at PCIe Gen1 and P8 with about 3 GB/s into the
    //     BAR and reaches Gen4 with 23 GB/s only under GPU load. No host code changes that.
    // (5) The slots are zeroed once at creation, so the `&mut [GpuPrimitive]` over the ring slot and the
    //     `&mut [u8]` over the atlas slot stay valid for the whole run.
    // A change that buffers the primitives before the slot or reads the slot back brings the cost back.
    #[inline(never)]
    fn emit_primitives(
        &mut self,
        view_rect: ClipRect,
        selection: Option<TextSelection>,
        focused_field: Option<FocusedField>,
        hot_index: Option<usize>,
        is_pressed: bool,
        atlas: &impl FontAtlas,
        out_primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        let mut written = 0usize;
        let mut dropped = 0usize;
        let n = self.frame.elements.len();
        let selected_range = selection.and_then(|selection| selection.to_range(n));
        if let Some(hot_index) = hot_index {
            self.collect_hover_chain(hot_index);
        }

        for position in 0..self.visible_indices.len() {
            let i = self.visible_indices[position] as usize;
            let mut elem = self.frame.elements[i];
            if (elem.layout_flags >> EXT_IDX_SHIFT) != 0 && hot_index.is_some() {
                self.apply_paint(i, is_pressed, &mut elem);
            }
            let flags = elem.layout_flags;
            let LayoutNodeScratch {
                x,
                y,
                w,
                h,
                clip_rect: self_clip,
                ..
            } = self.scratch[i];
            let parent_clip = if i == 0 {
                view_rect
            } else {
                self.calculate_content_clip(elem.parent_idx as usize)
            };
            let is_text_input = (flags & LAYOUT_TEXT_INPUT) != 0;
            let focus = focused_field.filter(|field| is_text_input && field.id == elem.id);

            let is_rgba_buf = (flags & LAYOUT_RGBA_BUFFER) != 0;
            let has_visible_box = is_rgba_buf
                || (elem.bg_color & 0xFF) != 0
                || (elem.border_width > 0 && (elem.border_color & 0xFF) != 0)
                || elem.shadow_blur > 0;
            // @INVARIANT Place lists an element only when its box grown by its shadow meets the parent clip, so every listed box is visible
            if has_visible_box && written == out_primitives.len() {
                dropped += 1;
            } else if has_visible_box {
                if is_rgba_buf {
                    if !self.record_image_placement(i, &elem, written, parent_clip) {
                        dropped += 1;
                        continue;
                    }
                    out_primitives[written] = GpuPrimitive::default();
                } else {
                    out_primitives[written] =
                        build_box_primitive(elem, x, y, w, h, parent_clip, PRIM_KIND_BOX);
                }
                written += 1;
            }

            if (elem.text_len > 0 || focus.is_some())
                && (flags & LAYOUT_RGBA_BUFFER) == 0
                && (elem.text_color & 0xFF) != 0
                && !self_clip.is_empty()
            {
                let text = self.get_element_text(i);
                let selected_bytes = match focus {
                    Some(focus) => focus.to_range(text),
                    None => selected_range
                        .as_ref()
                        .and_then(|range| self.find_selected_bytes(i, range)),
                };
                let caret = focus.map(|focus| text.floor_char_boundary(focus.caret));
                let caret_line_start = self.solved_field.map_or(0, |field| field.caret_line_start);
                let preedit = (self.composed.as_ref())
                    .filter(|composed| composed.index == i)
                    .map(|composed| composed.preedit.clone());
                let mut caret_rect = None;
                let text_clip = self.calculate_content_clip(i);
                let text_color = elem.text_color;
                let box_kind = GpuPrimitive::pack_kind_and_offset(PRIM_KIND_BOX, 0);

                self.for_each_visible_element_line(i, atlas, |line| {
                    let mut write = |rect, color, kind_and_offset| {
                        write_flat_primitive(
                            out_primitives,
                            &mut written,
                            &mut dropped,
                            text_clip,
                            rect,
                            color,
                            kind_and_offset,
                        );
                    };
                    let line_end = line.byte_offset + line.text.len();
                    let measure_to = |byte: usize| {
                        let prefix = &line.text[..byte - line.byte_offset];
                        i64::from(measure_text_width(atlas, prefix, line.font_size))
                    };
                    let measure_span = |bytes: &Range<usize>| {
                        let start = bytes.start.max(line.byte_offset);
                        let end = bytes.end.min(line_end);
                        (start < end).then(|| {
                            let box_x = line.start_x + measure_to(start);
                            (box_x, line.start_x + measure_to(end) - box_x)
                        })
                    };
                    if let Some((box_x, box_w)) = selected_bytes.as_ref().and_then(&measure_span) {
                        let selection_box =
                            ClipRect::from_rect_i64(box_x, line.top_y, box_w, line.line_h);
                        write(selection_box, SELECTION_COLOR, box_kind);
                    }

                    let baseline_y = line.top_y + line.ascent;
                    let mut pen_x_26_6 = 0i64;
                    for ch in line.text.chars() {
                        let phase = ((pen_x_26_6 >> 4) & 3) as u8;
                        let m = atlas.glyph_metrics(ch, line.font_size, phase);
                        let gx = line.start_x + (pen_x_26_6 >> 6) + (m.bearing_x as i64);
                        let gy = baseline_y - (m.bearing_y as i64);
                        pen_x_26_6 += m.advance_26_6 as i64;

                        if m.width > 0 && m.height > 0 {
                            let glyph_box =
                                ClipRect::from_rect_i64(gx, gy, m.width.into(), m.height.into());
                            let glyph_kind = GpuPrimitive::pack_kind_and_offset(
                                PRIM_KIND_GLYPH_GRAY,
                                m.atlas_offset,
                            );
                            write(glyph_box, text_color, glyph_kind);
                        }
                    }

                    if let Some((box_x, box_w)) = preedit.as_ref().and_then(&measure_span) {
                        let underline_y = line.top_y + line.line_h - PREEDIT_UNDERLINE_PX;
                        let underline = ClipRect::from_rect_i64(
                            box_x,
                            underline_y,
                            box_w,
                            PREEDIT_UNDERLINE_PX,
                        );
                        write(underline, text_color, box_kind);
                    }

                    if let Some(byte) = caret
                        && line.byte_offset == caret_line_start
                    {
                        let caret_x = line.start_x + measure_to(byte.min(line_end));
                        let caret_box = ClipRect::from_rect_i64(
                            caret_x,
                            line.top_y,
                            CARET_WIDTH_PX,
                            line.line_h,
                        );
                        write(caret_box, text_color, box_kind);
                        caret_rect = Some(caret_box);
                    }
                });
                if focus.is_some() {
                    self.solved_caret = caret_rect;
                }
            }
        }

        LayoutSolveResult {
            emitted_primitives: written,
            dropped_primitives: dropped,
            ..LayoutSolveResult::default()
        }
    }

    fn place_masonry_children(&mut self, parent: usize, origin_x: i64, origin_y: i64) -> i64 {
        let first = self.intrinsic[parent].first_child as usize;
        if first == 0 {
            return 0;
        }
        let gap = self.frame.elements[parent].gap as i64;
        let inner_w = self.scratch[parent].inner_w;
        let stride = (self.scratch[first].w + gap).max(1);
        let columns = ((inner_w + gap) / stride).clamp(1, MAX_MASONRY_COLS as i64);
        let offset_x = if (self.frame.elements[parent].layout_flags & ALIGN_CENTER_MAIN) != 0 {
            let used_columns = columns.min(i64::from(self.intrinsic[parent].child_count));
            (inner_w + gap - used_columns * stride).max(0) / 2
        } else {
            0
        };
        let mut heights = [0i64; MAX_MASONRY_COLS];
        let mut child = first;
        while child != 0 {
            let column = (0..columns as usize)
                .min_by_key(|&column| heights[column])
                .unwrap_or(0);
            self.scratch[child].x = origin_x + offset_x + column as i64 * stride;
            self.scratch[child].y = origin_y + heights[column];
            heights[column] += self.scratch[child].h + gap;
            child = self.intrinsic[child].next_sibling as usize;
        }
        heights.into_iter().max().unwrap_or(0) - gap
    }

    fn measure_wrap_line(&self, line_start: u32, inner_w: i64, gap: i64) -> WrapLine {
        let first = &self.scratch[line_start as usize];
        let mut line = WrapLine {
            w: first.w,
            h: first.h,
            next_line_start: self.intrinsic[line_start as usize].next_sibling,
        };
        while line.next_line_start != 0 {
            let child_index = line.next_line_start as usize;
            let child = &self.scratch[child_index];
            if line.w + gap + child.w > inner_w {
                break;
            }
            line.w += gap + child.w;
            line.h = line.h.max(child.h);
            line.next_line_start = self.intrinsic[child_index].next_sibling;
        }
        line
    }

    // @INVARIANT The preedit goes into a copy of the field text at the caret, so Passes 1 to 4 lay it out while the guest buffer and the snapshot keep their text
    fn compose_preedit(&mut self, focus: FocusedField, preedit: &str) -> FocusedField {
        if preedit.is_empty() {
            return focus;
        }
        let Some(index) = self.find_field_index(focus.id) else {
            return focus;
        };
        let text = self.get_element_text(index);
        let caret = text.floor_char_boundary(focus.caret);
        let end = caret + preedit.len();
        let text = format!("{}{preedit}{}", &text[..caret], &text[caret..]);
        self.composed = Some(ComposedField {
            index,
            text,
            preedit: caret..end,
        });
        FocusedField {
            caret: end,
            anchor: end,
            ..focus
        }
    }

    // @PERF Stays cold and out of line, so the Pass 4 loop keeps its registers and its stack frame for the elements that hold no pixels. Written inside the loop, the same lines left the solve of the 100,006 element dashboard 1.7 to 2.6 % slower on screen
    #[cold]
    #[inline(never)]
    fn record_image_placement(
        &mut self,
        index: usize,
        elem: &UiElement,
        primitive_index: usize,
        parent_clip: ClipRect,
    ) -> bool {
        let LayoutNodeScratch { x, y, w, h, .. } = self.get_solved_nodes()[index];
        let start = self.frame.snap_text_offsets[index] as usize;
        let pixels = start..start + elem.text_len as usize;
        // @SECURITY A host frame copies no pixels, so its RGBA element finds no bytes here and stays out of the atlas
        if self
            .frame
            .rgba_scratch
            .get(pixels.clone())
            .is_none_or(<[u8]>::is_empty)
        {
            return false;
        }
        self.image_placements.push(ImagePlacement {
            primitive_index,
            primitive: build_box_primitive(*elem, x, y, w, h, parent_clip, PRIM_KIND_ICON_RGBA),
            pixels,
        });
        true
    }

    // @PERF Stays cold and out of line like `record_image_placement`, so the emit loop keeps its registers for the elements with no paint
    #[cold]
    #[inline(never)]
    fn apply_paint(&mut self, index: usize, is_pressed: bool, elem: &mut UiElement) {
        if self.owners.is_empty() {
            self.collect_owners();
        }
        let owner = self.owners[index];
        if self
            .hover_chain
            .binary_search_by(|probe| owner.cmp(probe))
            .is_err()
        {
            return;
        }
        let record = &self.frame.ext_words[(elem.layout_flags >> EXT_IDX_SHIFT) as usize - 1..];
        if (record[0] & EXT_ACTIVE_PAINT) != 0 && self.hover_chain[0] == owner {
            self.is_hot_pressable = true;
        }
        let has_hover = (record[0] & EXT_HOVER_PAINT) != 0;
        if has_hover {
            paint_fields(elem, record[0] >> EXT_HOVER_FIELDS_SHIFT, &record[1..]);
        }
        if is_pressed && (record[0] & EXT_ACTIVE_PAINT) != 0 {
            let start = if has_hover {
                1 + EXT_PAINT_BLOCK_WORDS
            } else {
                1
            };
            paint_fields(elem, record[0] >> EXT_ACTIVE_FIELDS_SHIFT, &record[start..]);
        }
    }

    // @INVARIANT Pass 0 keeps every parent before its children, so one forward loop hands each element without an id the owner of its parent
    #[cold]
    #[inline(never)]
    fn collect_owners(&mut self) {
        for (i, elem) in self.frame.elements.iter().enumerate() {
            let owner = if elem.id != 0 {
                i as u32
            } else if i == 0 {
                NO_OWNER
            } else {
                self.owners[elem.parent_idx as usize]
            };
            self.owners.push(owner);
        }
    }

    // @INVARIANT The walk climbs to lower indices, so the chain falls and the paint finds an owner on it by a binary search
    fn collect_hover_chain(&mut self, hot_index: usize) {
        self.hover_chain.clear();
        let mut index = hot_index;
        loop {
            let elem = &self.frame.elements[index];
            if elem.id != 0 {
                self.hover_chain.push(index as u32);
            }
            if index == 0 {
                return;
            }
            index = elem.parent_idx as usize;
        }
    }

    // @INVARIANT The box inside the padding clips the text, the caret and the children of a field, while its clip_rect stays the outer box, so a press on the padding still finds the field
    fn calculate_content_clip(&self, index: usize) -> ClipRect {
        let elem = &self.frame.elements[index];
        let scratch = &self.scratch[index];
        if (elem.layout_flags & LAYOUT_TEXT_INPUT) == 0 {
            return scratch.clip_rect;
        }
        let inner_box = ClipRect::from_rect_i64(
            scratch.x + i64::from(elem.padding[3]),
            scratch.y + i64::from(elem.padding[0]),
            scratch.inner_w,
            scratch.inner_h,
        );
        scratch.clip_rect.intersect(inner_box)
    }

    // @INVARIANT While `follows_caret` holds the scroll keeps the caret inside the field, no scroll leaves empty space after the end of the text, and the glyphs are laid out from byte 0 of the line, so their subpixel phases stay the same at every scroll
    fn solve_field_scroll(
        &mut self,
        index: usize,
        focus: FocusedField,
        atlas: &impl FontAtlas,
    ) -> SolvedField {
        let elem = self.frame.elements[index];
        let scratch = self.scratch[index];
        let mut lines = mem::take(&mut self.field_lines);
        let text = self.get_element_text(index);
        let font_size = elem.font_size.max(1);
        let caret = text.floor_char_boundary(focus.caret);
        let mut solved = SolvedField {
            index,
            ..SolvedField::default()
        };
        if (elem.layout_flags & LAYOUT_WRAP) == 0 {
            let caret_x = i64::from(measure_text_width(atlas, &text[..caret], font_size));
            let text_w = i64::from(measure_text_width(atlas, text, font_size));
            let visible_w = (scratch.inner_w - CARET_WIDTH_PX).max(0);
            let mut scroll_x = i64::from(focus.scroll_x);
            if focus.follows_caret {
                scroll_x = scroll_x.clamp(caret_x - visible_w, caret_x);
            }
            solved.max_scroll_x = (text_w - visible_w).max(0);
            solved.scroll_x = scroll_x.clamp(0, solved.max_scroll_x);
            return solved;
        }
        for_each_text_line(
            text,
            font_size,
            Some(scratch.inner_w),
            false,
            atlas,
            |line, _, offset| {
                lines.push(offset..offset + line.len());
                ControlFlow::Continue(())
            },
        );
        let caret_line = lines
            .iter()
            .rposition(|line| line.start <= caret)
            .unwrap_or(0);
        solved.caret_line_start = lines.get(caret_line).map_or(0, |line| line.start);
        let line_h = i64::from(atlas.line_height(font_size));
        let caret_y = caret_line as i64 * line_h;
        let mut scroll_y = i64::from(focus.scroll_y);
        if focus.follows_caret {
            scroll_y = scroll_y
                .max(caret_y + line_h - scratch.inner_h)
                .min(caret_y);
        }
        solved.max_scroll_y = (lines.len() as i64 * line_h - scratch.inner_h).max(0);
        solved.scroll_y = scroll_y.clamp(0, solved.max_scroll_y);
        self.field_lines = lines;
        solved
    }

    fn for_each_visible_element_line(
        &self,
        index: usize,
        atlas: &impl FontAtlas,
        mut on_line: impl FnMut(ElementLine<'_>),
    ) {
        let elem = self.frame.elements[index];
        let flags = elem.layout_flags;
        let scratch = self.get_solved_nodes()[index];
        let clip = self.calculate_content_clip(index);
        if clip.is_empty() {
            return;
        }
        let font_size = elem.font_size.max(1);
        let line_h = atlas.line_height(font_size) as i64;
        let ascent = atlas.ascent(font_size) as i64;
        let inner_w = scratch.inner_w;
        let inner_h = scratch.inner_h;
        let wrap_limit = ((flags & LAYOUT_WRAP) != 0).then_some(inner_w);
        let is_row = (flags & LAYOUT_ROW) != 0;
        let center_h = if is_row {
            (flags & ALIGN_CENTER_MAIN) != 0
        } else {
            (flags & ALIGN_CENTER_CROSS) != 0
        };
        let center_v = if is_row {
            (flags & ALIGN_CENTER_CROSS) != 0
        } else {
            (flags & ALIGN_CENTER_MAIN) != 0
        };

        let text = self.get_element_text(index);
        let base_y_offset = if center_v {
            let total_lines = count_text_lines(text, font_size, wrap_limit, atlas);
            (inner_h - total_lines * line_h).max(0) / 2
        } else {
            0
        };
        let field = self.solved_field.filter(|field| field.index == index);
        let scroll_x = field.map_or(0, |field| field.scroll_x);
        let root_scroll_y = match self.place_key {
            Some(placed) if index == 0 => placed.scroll_y,
            _ => 0,
        };
        let scroll_y = i64::from(root_scroll_y) + field.map_or(0, |field| field.scroll_y);
        let text_origin_x = scratch.x + (elem.padding[3] as i64) - scroll_x;
        let text_origin_y = scratch.y + (elem.padding[0] as i64) - scroll_y + base_y_offset;

        let mut line_idx = 0i64;
        for_each_text_line(
            text,
            font_size,
            wrap_limit,
            center_h,
            atlas,
            |line_str, line_w_px, byte_offset| {
                let top_y = text_origin_y + line_idx * line_h;
                let bottom_y = top_y + line_h;
                line_idx += 1;

                if top_y >= clip.max_y as i64 {
                    return ControlFlow::Break(());
                }
                if bottom_y <= clip.min_y as i64 {
                    return ControlFlow::Continue(());
                }

                let start_x = if center_h {
                    text_origin_x + (inner_w - line_w_px).max(0) / 2
                } else {
                    text_origin_x
                };
                on_line(ElementLine {
                    text: line_str,
                    byte_offset,
                    start_x,
                    top_y,
                    line_h,
                    ascent,
                    font_size,
                });
                ControlFlow::Continue(())
            },
        );
    }
}

impl ElementSink for &mut LayoutSolver {
    fn write_element(&mut self, element: UiElement) -> bool {
        self.frame.elements.push(element);
        self.frame.snap_text_offsets.push(element.text_offset);
        true
    }

    fn write_text(&mut self, element: &mut UiElement, text: &str) -> bool {
        element.text_offset = self.frame.text_scratch.len() as u32;
        element.text_len = text.len() as u32;
        self.frame.text_scratch.push_str(text);
        true
    }

    fn write_text_fmt(&mut self, element: &mut UiElement, args: fmt::Arguments<'_>) -> bool {
        let start = self.frame.text_scratch.len();
        let written = fmt::write(&mut self.frame.text_scratch, args).is_ok();
        element.text_offset = start as u32;
        element.text_len = (self.frame.text_scratch.len() - start) as u32;
        written
    }

    fn write_text_parts(&mut self, element: &mut UiElement, parts: &[TextPart<'_>]) -> bool {
        let start = self.frame.text_scratch.len();
        for part in parts {
            match *part {
                TextPart::Str(text) => self.frame.text_scratch.push_str(text),
                TextPart::U32(value) => {
                    let _ = write!(self.frame.text_scratch, "{value}");
                }
            }
        }
        element.text_offset = start as u32;
        element.text_len = (self.frame.text_scratch.len() - start) as u32;
        true
    }

    fn write_pixels(&mut self, _element: &mut UiElement, _pixels: &[u32]) -> bool {
        true
    }

    fn find_ext(&self, record: &[u32]) -> u32 {
        find_ext_idx(&self.frame.ext_words, record)
    }

    fn write_ext(&mut self, record: &[u32]) -> u32 {
        let ext_idx = self.find_ext(record);
        if ext_idx != 0 {
            return ext_idx;
        }
        let table = &mut self.frame.ext_words;
        if table.len() + record.len() > MAX_EXT_WORDS as usize {
            return 0;
        }
        table.extend_from_slice(record);
        (table.len() - record.len()) as u32 + 1
    }
}

impl HostSink for &mut LayoutSolver {}

pub fn measure_text_width(atlas: &impl FontAtlas, text: &str, font_size: u16) -> i32 {
    measure_unwrapped_text(atlas, text, font_size, true).w
}

fn find_nearest_char_boundary(
    atlas: &impl FontAtlas,
    text: &str,
    font_size: u16,
    x: i32,
    picks_glyph_cell: bool,
) -> usize {
    let target_26_6 = i64::from(x) * 64;
    let mut pen_x_26_6 = 0i64;
    for (index, ch) in text.char_indices() {
        let next_pen = pen_x_26_6 + atlas.glyph_metrics(ch, font_size, 0).advance_26_6 as i64;
        let is_before = if picks_glyph_cell {
            target_26_6 < next_pen
        } else {
            2 * target_26_6 < pen_x_26_6 + next_pen
        };
        if is_before {
            return index;
        }
        pen_x_26_6 = next_pen;
    }
    if picks_glyph_cell {
        return text
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
    }
    text.len()
}

struct ElementLine<'a> {
    text: &'a str,
    byte_offset: usize,
    start_x: i64,
    top_y: i64,
    line_h: i64,
    ascent: i64,
    font_size: u16,
}

#[derive(Copy, Clone)]
struct HitTreeNode {
    is_text: bool,
    first_child: Option<u32>,
    next_sibling: Option<u32>,
    nearest_text_distance: u128,
}

impl HitTreeNode {
    fn holds_text(self) -> bool {
        self.is_text || self.first_child.is_some()
    }
}

#[derive(Copy, Clone, Default)]
struct SolvedField {
    index: usize,
    scroll_x: i64,
    scroll_y: i64,
    max_scroll_x: i64,
    max_scroll_y: i64,
    caret_line_start: usize,
}

struct ComposedField {
    index: usize,
    text: String,
    preedit: Range<usize>,
}

struct ImagePlacement {
    primitive_index: usize,
    primitive: GpuPrimitive,
    pixels: Range<usize>,
}

struct WrapLine {
    w: i64,
    h: i64,
    next_line_start: u32,
}

#[derive(Copy, Clone, PartialEq, Eq)]
struct PlaceKey {
    view_rect: ClipRect,
    scroll_y: i32,
}

// @INVARIANT Pass 0 keeps the elements and the text of a frame inside the frame arena, so a count of children, an index and a count of lines all fit a `u32`. Root `0` has no parent and every child has an index above `0`, so `0` ends a list of children
#[derive(Copy, Clone, Default)]
struct IntrinsicNode {
    pref_w: i64,
    used_child_w: i64,
    child_count: u32,
    expand_w_count: u32,
    text_lines: u32,
    first_child: u32,
    next_sibling: u32,
    permille_child_count: u32,
}

#[derive(Copy, Clone, Default)]
struct ChildWidthMaxima {
    max_child_w: i64,
    max_expand_extra: i64,
}

#[derive(Copy, Clone, Default)]
struct MinWidthNode {
    min_w: i64,
    child_min_w: i64,
}

#[derive(Default)]
struct UnwrappedText {
    w: i32,
    line_count: u32,
}

// @SECURITY A record lies whole inside the table and its mask names a component and no unknown bit, so the paint reads every block it names inside the copy
fn is_ext_record_valid(ext_words: &[u32], ext_idx: usize) -> bool {
    let Some(&mask) = ext_words.get(ext_idx - 1) else {
        return false;
    };
    let has_component = (mask & (EXT_HOVER_PAINT | EXT_ACTIVE_PAINT)) != 0;
    let end = ext_idx - 1 + count_ext_record_words(mask);
    (mask & !EXT_MASK_BITS) == 0 && has_component && end <= ext_words.len()
}

// @SECURITY The header sits 4-byte aligned in .data + .bss or the heap, the sections that outlive the frame, a capacity near u32::MAX fails the checked sum, and only the first len bytes are returned
fn read_text_input<'a>(arena: &GuestArena<'a>, elem: &UiElement) -> Option<&'a [u8]> {
    let capacity = elem.text_len;
    let is_rgba = (elem.layout_flags & LAYOUT_RGBA_BUFFER) != 0;
    if elem.id == 0 || is_rgba || capacity == 0 || (elem.text_offset & 3) != 0 {
        return None;
    }
    let field_bytes = capacity.checked_add(TEXT_INPUT_HEADER_BYTES as u32)?;
    let field = arena.slice_persistent(elem.text_offset, field_bytes)?;
    let (header, bytes) = field.split_first_chunk::<TEXT_INPUT_HEADER_BYTES>()?;
    bytes.get(..u32::from_le_bytes(*header) as usize)
}

// @INVARIANT A picture keeps its bg_color, which holds the size of its pixels
fn paint_fields(elem: &mut UiElement, fields: u32, block: &[u32]) {
    let [radius_low, radius_high, border_width, shadow_blur] = block[3].to_le_bytes();
    if (fields & EXT_PAINT_BG) != 0 && (elem.layout_flags & LAYOUT_RGBA_BUFFER) == 0 {
        elem.bg_color = block[0];
    }
    if (fields & EXT_PAINT_BORDER_COLOR) != 0 {
        elem.border_color = block[1];
    }
    if (fields & EXT_PAINT_TEXT_COLOR) != 0 {
        elem.text_color = block[2];
    }
    if (fields & EXT_PAINT_RADIUS) != 0 {
        elem.corner_radius = u16::from_le_bytes([radius_low, radius_high]);
    }
    if (fields & EXT_PAINT_BORDER_WIDTH) != 0 {
        elem.border_width = border_width;
    }
    if (fields & EXT_PAINT_SHADOW) != 0 {
        elem.shadow_blur = shadow_blur;
    }
}

#[inline(always)]
fn build_box_primitive(
    elem: UiElement,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    parent_clip: ClipRect,
    kind: u32,
) -> GpuPrimitive {
    GpuPrimitive {
        pos: [x as f32, y as f32],
        size: [w as f32, h as f32],
        bg_color: elem.bg_color,
        border_color: elem.border_color,
        radius: elem.corner_radius as f32,
        shadow_blur: elem.shadow_blur as f32,
        clip_min_xy: parent_clip.pack_min(),
        clip_max_xy: parent_clip.pack_max(),
        kind_and_offset: GpuPrimitive::pack_kind_and_offset(kind, 0),
        border_width: elem.border_width as f32,
    }
}

#[inline]
fn write_flat_primitive(
    out_primitives: &mut [GpuPrimitive],
    written: &mut usize,
    dropped: &mut usize,
    clip: ClipRect,
    rect: ClipRect,
    color: u32,
    kind_and_offset: u32,
) {
    if clip.intersect(rect).is_empty() {
        return;
    }
    if *written == out_primitives.len() {
        *dropped += 1;
        return;
    }
    out_primitives[*written] = GpuPrimitive {
        pos: [rect.min_x as f32, rect.min_y as f32],
        size: [
            (rect.max_x - rect.min_x) as f32,
            (rect.max_y - rect.min_y) as f32,
        ],
        bg_color: color,
        border_color: 0,
        radius: 0.0,
        shadow_blur: 0.0,
        clip_min_xy: clip.pack_min(),
        clip_max_xy: clip.pack_max(),
        kind_and_offset,
        border_width: 0.0,
    };
    *written += 1;
}

fn measure_unwrapped_text(
    atlas: &impl FontAtlas,
    text: &str,
    font_size: u16,
    needs_width: bool,
) -> UnwrappedText {
    let mut width = 0i64;
    let mut line_count = 0;
    for_each_text_line(
        text,
        font_size.max(1),
        None,
        needs_width,
        atlas,
        |_, line_w, _| {
            width = width.max(line_w);
            line_count += 1;
            ControlFlow::Continue(())
        },
    );
    UnwrappedText {
        w: clamp_to_i32(width),
        line_count,
    }
}

fn count_text_lines(
    text: &str,
    font_size: u16,
    wrap_limit: Option<i64>,
    atlas: &impl FontAtlas,
) -> i64 {
    if wrap_limit.is_none() {
        return 1 + text.bytes().filter(|&byte| byte == b'\n').count() as i64;
    }
    let mut lines = 0i64;
    for_each_text_line(text, font_size, wrap_limit, false, atlas, |_, _, _| {
        lines += 1;
        ControlFlow::Continue(())
    });
    lines
}

// @INVARIANT Passes 1, 3 and 4 all measure text through `for_each_text_line` with one `26.6` fixed point pen
// rounded up by `(pen + 63) >> 6`, so subpixel advances never move a Pass 4 glyph off the widths and line breaks
// of Passes 1 and 3. The four subpixel phases of a glyph share one advance, so every walk reads the advance of phase 0
fn for_each_text_line<'a>(
    text: &'a str,
    font_size: u16,
    max_width_px: Option<i64>,
    need_width: bool,
    atlas: &impl FontAtlas,
    mut on_line: impl FnMut(&'a str, i64, usize) -> ControlFlow<()>,
) {
    let advance_26_6 = |ch: char| atlas.glyph_metrics(ch, font_size, 0).advance_26_6 as i64;
    let mut para_offset = 0usize;
    for para in text.split('\n') {
        let para_start = para_offset;
        para_offset += para.len() + 1;
        let Some(limit_px) = max_width_px else {
            let pen_26_6 = if need_width {
                para.chars().map(advance_26_6).sum()
            } else {
                0
            };
            if on_line(para, (pen_26_6 + 63) >> 6, para_start).is_break() {
                return;
            }
            continue;
        };

        if para.is_empty() {
            if on_line("", 0, para_start).is_break() {
                return;
            }
            continue;
        }

        let limit_26_6 = limit_px.max(1).saturating_mul(64);
        let bytes = para.as_bytes();
        let mut cur = 0usize;
        let mut line_start = 0usize;
        let mut pen_26_6 = 0i64;
        let mut word_start = 0usize;
        let mut word_start_pen_26_6 = 0i64;
        let mut last_break: Option<(usize, i64)> = None;
        while cur < bytes.len() {
            let byte = bytes[cur];
            if byte.is_ascii_graphic() {
                let adv = advance_26_6(char::from(byte));
                if pen_26_6 + adv <= limit_26_6 {
                    pen_26_6 += adv;
                    cur += 1;
                    continue;
                }
            }
            let ch = if byte.is_ascii() {
                char::from(byte)
            } else {
                para[cur..].chars().next().unwrap_or_default()
            };
            let adv = advance_26_6(ch);
            if cur > line_start && pen_26_6 + adv > limit_26_6 {
                if let Some((trim_end, trim_pen)) = last_break.take() {
                    let line = &para[line_start..trim_end];
                    if on_line(line, (trim_pen + 63) >> 6, para_start + line_start).is_break() {
                        return;
                    }
                    line_start = word_start;
                    pen_26_6 -= word_start_pen_26_6;
                }
                if cur > line_start && pen_26_6 + adv > limit_26_6 {
                    let line = &para[line_start..cur];
                    if on_line(line, (pen_26_6 + 63) >> 6, para_start + line_start).is_break() {
                        return;
                    }
                    line_start = cur;
                    pen_26_6 = 0;
                }
            }
            if ch == ' ' {
                if last_break.is_none() || cur > word_start {
                    last_break = Some((cur, pen_26_6));
                }
                word_start = cur + 1;
                word_start_pen_26_6 = pen_26_6 + adv;
            }
            pen_26_6 += adv;
            cur += ch.len_utf8();
        }
        let line = &para[line_start..];
        if on_line(line, (pen_26_6 + 63) >> 6, para_start + line_start).is_break() {
            return;
        }
    }
}

fn calculate_permille_width(inner_w: i64, permille: u16) -> i64 {
    inner_w * i64::from(permille.min(MAX_PERMILLE)) / i64::from(MAX_PERMILLE)
}

// @PERF Stays cold and out of line like `hand_out_permille_widths`, so the Pass 2 loop keeps its registers for the elements that are no fluid masonry card
// @INVARIANT For the first card of a masonry `place_masonry_children` finds this count of columns from the stride of this width, so the columns fill the inner width up to a remainder below their count
#[cold]
#[inline(never)]
fn calculate_masonry_column_width(inner_w: i64, gap: i64, min_w: i64) -> i64 {
    let columns = ((inner_w + gap) / (min_w + gap)).clamp(1, MAX_MASONRY_COLS as i64);
    ((inner_w - (columns - 1) * gap) / columns).max(min_w)
}

const fn clamp_to_i32(value: i64) -> i32 {
    if value < i32::MIN as i64 {
        i32::MIN
    } else if value > i32::MAX as i64 {
        i32::MAX
    } else {
        value as i32
    }
}

#[cfg(test)]
impl LayoutSolver {
    pub(crate) fn capture_and_validate_pass0(
        &mut self,
        arena: &GuestArena,
    ) -> Result<(), LayoutError> {
        let mut frame = mem::take(&mut self.frame);
        let result = frame.capture_and_validate_pass0(arena);
        self.swap_frame(&mut frame);
        result
    }

    pub(crate) fn raise_output_flags(&mut self, output_flags: u32) {
        self.frame.output_flags |= output_flags;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::array;
    use std::borrow::Cow;

    use bytemuck::{Pod, Zeroable};

    use super::*;
    use crate::atlas::{Atlas, PIXELS};
    use crate::measure::measure;
    use crate::sandbox::test_support::test_header;
    use nak_abi::{FRAME_ELEMENTS_OFFSET, NakHeader, SectionLayout};
    use nak_ui::{Paint, Style, Theme, Tone, Variant, id, id_idx};

    const MEASURED_FRAMES: u64 = 100;
    const MEASURED_TEXT_LINE: &str = "the quick brown fox jumps over the lazy dog 0123456789";
    const HOST_BUTTON: u64 = id("go");
    const HOST_ROOT_BG: u32 = 0x1E1E_2EFF;
    const HOST_TEXT_COLOR: u32 = 0xCDD6_F4FF;
    const HOST_U32_VALUES: [u32; 4] = [0, 9, 10, u32::MAX];
    const FIELD: u64 = id("field");
    const OTHER_FIELD: u64 = id("other_field");
    const CARD: u64 = id("card");
    const CARD_BUTTON: u64 = id("card_button");
    const ROW: u64 = id("row");
    const OTHER_ROW: u64 = id("other_row");
    const PRESS_ONLY: u64 = id("press_only");
    const PICTURE: u64 = id("picture");
    const TAB: u64 = id("tab");
    const TAB_CLOSE: u64 = id("tab_close");
    const OTHER_TAB: u64 = id("other_tab");
    const OTHER_TAB_CLOSE: u64 = id("other_tab_close");
    const PRIMARY_BUTTON: u64 = id("primary_button");
    const OTHER_PRIMARY_BUTTON: u64 = id("other_primary_button");
    const TOGGLE_ON: u64 = id("toggle_on");
    const TOGGLE_OFF: u64 = id("toggle_off");
    const PAINT_REST_BG: u32 = 0x3132_44FF;
    const PAINT_HOVER_BG: u32 = 0x4547_5AFF;
    const PAINT_ACTIVE_BG: u32 = 0x585B_70FF;
    const PAINT_BORDER: u32 = 0x89B4_FAFF;
    const NO_POINTER: [i32; 2] = [-1, -1];
    const OTHER_THEME: Theme = Theme {
        primary_hover: PAINT_BORDER,
        ..Theme::MOCHA
    };
    pub(crate) const PRIMITIVE_CAPACITY: usize = 1024;

    #[derive(Clone, Debug)]
    pub(crate) struct DeterministicAtlas;

    impl FontAtlas for DeterministicAtlas {
        fn glyph_metrics(&self, ch: char, font_size: u16, subpixel_phase: u8) -> GlyphMetrics {
            let fs = font_size.max(1) as i32;
            let is_space = ch.is_whitespace();
            GlyphMetrics {
                advance_26_6: fs * 38,
                bearing_x: 0,
                bearing_y: ((fs * 4) / 5) as i16,
                width: if is_space {
                    0
                } else {
                    ((fs * 6 + 9) / 10) as u16
                },
                height: if is_space { 0 } else { fs as u16 },
                atlas_offset: 64 + ((subpixel_phase as u32) & 3) * 16,
            }
        }

        fn line_height(&self, font_size: u16) -> i32 {
            (font_size.max(1) as i32 * 5 + 3) / 4
        }

        fn ascent(&self, font_size: u16) -> i32 {
            (font_size.max(1) as i32 * 4) / 5
        }
    }

    #[repr(C, align(64))]
    #[derive(Copy, Clone, Pod, Zeroable)]
    struct Line([u8; 64]);

    struct TestArena {
        lines: Vec<Line>,
        header: NakHeader,
        layout: SectionLayout,
        ext: [u32; 2],
    }

    impl TestArena {
        fn new() -> Self {
            let mut header = test_header(4, 4096, 64);
            header.frame_arena_size = 8 * 1024 * 1024;
            header.heap_size = 16 * 1024;
            let layout = SectionLayout::from_header(&header).unwrap();
            let len = (layout.heap_offset + layout.heap_size) as usize;
            Self {
                lines: vec![Line([0; 64]); len.div_ceil(64)],
                header,
                layout,
                ext: [0, 0],
            }
        }

        fn as_bytes_mut(&mut self) -> &mut [u8] {
            bytemuck::cast_slice_mut(&mut self.lines)
        }

        fn view(&self) -> GuestArena<'_> {
            GuestArena::from_slice(bytemuck::cast_slice(&self.lines), &self.header)
        }

        fn write_frame_header(&mut self, element_count: u32, frame_bytes_used: u32) {
            let [ext_offset, ext_count] = self.ext;
            let ctx = FrameContext {
                element_count,
                frame_bytes_used,
                ext_offset,
                ext_count,
                ..Default::default()
            };
            let start = self.layout.frame_arena_offset as usize;
            let end = start + FRAME_ELEMENTS_OFFSET as usize;
            self.as_bytes_mut()[start..end].copy_from_slice(bytemuck::bytes_of(&ctx));
        }

        fn capture(
            &mut self,
            solver: &mut LayoutSolver,
            elements: &[UiElement],
            frame_bytes_used: u32,
        ) -> Result<(), LayoutError> {
            self.write_frame_header(elements.len() as u32, frame_bytes_used);
            let start = (self.layout.frame_arena_offset + FRAME_ELEMENTS_OFFSET) as usize;
            let bytes: &[u8] = bytemuck::cast_slice(elements);
            self.as_bytes_mut()[start..start + bytes.len()].copy_from_slice(bytes);
            solver.capture_and_validate_pass0(&self.view())
        }

        fn write_words(&mut self, offset: u32, words: &[u32]) {
            let start = offset as usize;
            let bytes: &[u8] = bytemuck::cast_slice(words);
            self.as_bytes_mut()[start..start + bytes.len()].copy_from_slice(bytes);
        }

        fn write_text_input(&mut self, offset: u32, len: u32, bytes: &[u8]) {
            let start = offset as usize;
            let header_end = start + TEXT_INPUT_HEADER_BYTES;
            let memory = self.as_bytes_mut();
            memory[start..header_end].copy_from_slice(&len.to_le_bytes());
            memory[header_end..header_end + bytes.len()].copy_from_slice(bytes);
        }
    }

    fn measure_text_lines(name: &str, is_selected: bool) {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            for _ in 0..3_000 {
                let style = Style::new().font(16).text_color(HOST_TEXT_COLOR);
                ui.text(style, MEASURED_TEXT_LINE);
            }
        });
        let count = solver.elements().len();
        let selection = is_selected.then_some(TextSelection {
            anchor: TextPos {
                element_index: 1,
                byte_offset: 0,
            },
            focus: TextPos {
                element_index: count - 1,
                byte_offset: MEASURED_TEXT_LINE.len(),
            },
            element_count: count,
        });
        let viewport = ClipRect::from_viewport(0, 0, 1000, 60_000);
        let atlas = DeterministicAtlas;
        let mut prims = vec![GpuPrimitive::default(); 200_000];
        measure(name, "primitive", || {
            let mut emitted = 0;
            for _ in 0..MEASURED_FRAMES {
                solver.forget_solve();
                emitted += solver
                    .solve(viewport, 0, -1, -1, 0, selection, None, &atlas, &mut prims)
                    .emitted_primitives as u64;
            }
            emitted
        });
    }

    fn build_card_list(cards: usize) -> Vec<UiElement> {
        let mut elements = Vec::with_capacity(cards + 1);
        elements.push(UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_COL,
            bg_color: 0x11111BFF,
            ..Default::default()
        });
        for idx in 1..=cards {
            elements.push(UiElement {
                id: idx as u64,
                parent_idx: 0,
                layout_flags: LAYOUT_EXPAND_W,
                height: 80,
                bg_color: 0x1E1E2EFF,
                shadow_blur: 4,
                ..Default::default()
            });
        }
        elements
    }

    fn build_layout_tour(solver: &mut LayoutSolver) {
        let words = "word ".repeat(12);
        let text = Style::new().font(14).text_color(HOST_TEXT_COLOR);
        let mut ui = solver.begin_host_frame(0, 0);
        let field = ui.style_text_field(FIELD);
        let area = ui.style_text_area(OTHER_FIELD).h(32);
        ui.container(Style::new().col().pad(8).gap(8).bg(HOST_ROOT_BG), |ui| {
            ui.container(Style::new().row().expand_w().gap(8), |ui| {
                ui.node(Style::new().w(16).h(16).bg(HOST_ROOT_BG));
                ui.text(text.wrap().expand_w(), &words);
                let card = Style::new().row().pad(4).bg(HOST_ROOT_BG).id(CARD);
                ui.container(
                    card.hover(Paint::new().border(PAINT_BORDER, 2).shadow(6)),
                    |ui| {
                        ui.button(CARD_BUTTON, "go", Variant::Primary);
                    },
                );
            });
            let wrap_row = Style::new().row().wrap().center_main().expand_w().gap(8);
            ui.container(wrap_row, |ui| {
                for width in [120, 90, 150, 60] {
                    ui.node(Style::new().w(width).h(width / 3).bg(HOST_ROOT_BG));
                }
            });
            ui.container(Style::new().masonry().expand_w().gap(8), |ui| {
                for height in [40, 20, 30, 50] {
                    ui.node(Style::new().w(100).expand_w().h(height).bg(HOST_ROOT_BG));
                }
            });
            ui.container(Style::new().col().center_cross().h(120).gap(4), |ui| {
                ui.node(Style::new().expand_h().w(50).bg(HOST_ROOT_BG));
                ui.text(text, "between");
                ui.node(Style::new().expand_h().w(30).bg(HOST_ROOT_BG));
            });
            ui.container(Style::new().row().center_cross().expand_w().gap(8), |ui| {
                ui.text(text, "name");
                ui.text_field_copy(field, "a field of one line");
            });
            ui.text_field_copy(area, &words);
            ui.rgba_buffer(Style::new(), &[], 64, 32);
            ui.container(Style::new().row().expand_w().gap(8), |ui| {
                for permille in [333, 250] {
                    ui.node(Style::new().w_permille(permille).h(12).bg(HOST_ROOT_BG));
                }
                ui.node(Style::new().expand_w().h(12).bg(HOST_ROOT_BG));
            });
            let corner = Style::new().overlay().anchor_right().w(30).h(30);
            ui.node(corner.bg(HOST_ROOT_BG));
            let band = Style::new().overlay().anchor_center_y().expand_w().h(20);
            ui.node(band.bg(HOST_ROOT_BG));
            ui.container(Style::new().row().gap(8), |ui| {
                ui.text(text.wrap(), &words);
                ui.text(text, "end");
            });
        });
    }

    fn solve_painted(
        solver: &mut LayoutSolver,
        [mouse_x, mouse_y]: [i32; 2],
        pressed_id: u64,
    ) -> Vec<GpuPrimitive> {
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let viewport = ClipRect::from_viewport(0, 0, 400, 300);
        let solved = solver.solve(
            viewport,
            0,
            mouse_x,
            mouse_y,
            pressed_id,
            None,
            None,
            &DeterministicAtlas,
            &mut prims,
        );
        prims.truncate(solved.emitted_primitives);
        prims
    }

    fn collect_boxes(prims: &[GpuPrimitive]) -> Vec<GpuPrimitive> {
        let is_box = |prim: &&GpuPrimitive| prim.kind_and_offset >> 24 == PRIM_KIND_BOX;
        prims.iter().filter(is_box).copied().collect()
    }

    fn find_box(prims: &[GpuPrimitive], rect: NodeRect) -> GpuPrimitive {
        *prims
            .iter()
            .find(|prim| {
                prim.kind_and_offset >> 24 == PRIM_KIND_BOX
                    && prim.pos == [rect.x as f32, rect.y as f32]
                    && prim.size == [rect.w as f32, rect.h as f32]
            })
            .expect("the element draws a box")
    }

    fn calculate_center(solver: &LayoutSolver, index: usize) -> [i32; 2] {
        let rect = solver.get_node_rect(index);
        [rect.x + rect.w / 2, rect.y + rect.h / 2]
    }

    fn find_element(solver: &LayoutSolver, id: u64) -> usize {
        let elements = solver.elements();
        elements.iter().position(|elem| elem.id == id).unwrap()
    }

    fn find_text_hit(
        solver: &LayoutSolver,
        [mouse_x, mouse_y]: [i32; 2],
        extends_selection: bool,
    ) -> Option<(&str, usize)> {
        let hit = solver.hit_test_text_pos(
            mouse_x,
            mouse_y,
            extends_selection,
            false,
            &DeterministicAtlas,
        )?;
        let text = solver.get_element_text(hit.pos.element_index);
        Some((text, hit.pos.byte_offset))
    }

    fn assert_solves_like_a_new_solver(
        kept: &mut LayoutSolver,
        mut capture: impl FnMut(&mut LayoutSolver),
        capacity: usize,
        pointer: [i32; 2],
        solve: impl Fn(&mut LayoutSolver, [i32; 2], &mut [GpuPrimitive]) -> LayoutSolveResult,
    ) {
        let mut fresh = LayoutSolver::new();
        capture(&mut fresh);
        let mut kept_prims = vec![GpuPrimitive::default(); capacity];
        let mut fresh_prims = vec![GpuPrimitive::default(); capacity];
        assert_eq!(
            solve(kept, pointer, &mut kept_prims),
            solve(&mut fresh, pointer, &mut fresh_prims)
        );
        assert_eq!(kept_prims, fresh_prims);
        let [mouse_x, mouse_y] = pointer;
        let collect_state = |solver: &LayoutSolver| {
            let nodes = (0..solver.count_solved_nodes())
                .map(|index| (solver.get_node_rect(index), solver.get_node_clip(index)))
                .collect::<Vec<_>>();
            let field = (
                solver.get_field_scroll(),
                solver.get_field_max_scroll(),
                solver.get_caret_rect(),
            );
            let hit = (
                solver.hit_test(mouse_x, mouse_y),
                solver.hit_test_index(mouse_x, mouse_y),
            );
            (nodes, field, hit)
        };
        assert_eq!(collect_state(kept), collect_state(&fresh));
    }

    // Catches Pass 0 security boundary bypasses: cycle-forming `parent_idx >= i`, conflicting
    // row/col flags, double-ended frame arena overlap, `u32` addition overflow on `text_offset`,
    // and zero-dimension `LAYOUT_RGBA_BUFFER` attacks.
    #[test]
    fn pass0_rejects_malformed_dag_arena_overlap_and_rgba_bypasses() {
        let mut arena = TestArena::new();
        let layout = arena.layout;
        let mut solver = LayoutSolver::new();

        // 1. Root with `parent_idx != u32::MAX` must fail.
        assert_eq!(
            arena.capture(&mut solver, &[UiElement::default()], 0),
            Err(LayoutError::InvalidRootParent(0))
        );

        // 2. Child with `parent_idx >= i` (forward reference / self-cycle) must fail.
        let cycle = [
            UiElement {
                parent_idx: u32::MAX,
                ..Default::default()
            },
            UiElement {
                parent_idx: 1,
                ..Default::default()
            },
        ];
        assert_eq!(
            arena.capture(&mut solver, &cycle, 0),
            Err(LayoutError::InvalidParentIdx {
                index: 1,
                parent_idx: 1
            })
        );

        // 3. Simultaneous `LAYOUT_ROW | LAYOUT_COL` must fail.
        let bad_axis = [UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_ROW | LAYOUT_COL,
            ..Default::default()
        }];
        assert_eq!(
            arena.capture(&mut solver, &bad_axis, 0),
            Err(LayoutError::ConflictingAxisFlags {
                index: 0,
                flags: LAYOUT_ROW | LAYOUT_COL
            })
        );

        // 4. Double-ended Frame Arena overlap (`64 + element_count * 56 + frame_bytes_used > size`).
        let root_only = [UiElement {
            parent_idx: u32::MAX,
            ..Default::default()
        }];
        assert_eq!(
            arena.capture(&mut solver, &root_only, layout.frame_arena_size),
            Err(LayoutError::FrameArenaOverlap {
                element_count: 1,
                frame_bytes_used: layout.frame_arena_size,
            })
        );

        // 5. `u32` wrap-around on `text_offset + text_len` (`0xFFFF_FFF0 + 0x20`) must fail.
        let overflow_text = [UiElement {
            parent_idx: u32::MAX,
            text_offset: 0xFFFF_FFF0,
            text_len: 0x20,
            ..Default::default()
        }];
        assert_eq!(
            arena.capture(&mut solver, &overflow_text, 0),
            Err(LayoutError::TextSliceOutOfBounds {
                index: 0,
                offset: 0xFFFF_FFF0,
                len: 0x20
            })
        );

        // 6. `LAYOUT_RGBA_BUFFER` with `bg_color == 0` (`src_w = 0, src_h = 0, text_len = 0`)
        // must fail so `uber_ui.slang` never falls back to reading `p.size` words from `pc.atlas`.
        let zero_rgba = [UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_RGBA_BUFFER,
            text_offset: layout.rodata_offset,
            width: 320,
            height: 200,
            ..Default::default()
        }];
        assert_eq!(
            arena.capture(&mut solver, &zero_rgba, 0),
            Err(LayoutError::InvalidRgbaBuffer {
                index: 0,
                src_w: 0,
                src_h: 0,
                offset: layout.rodata_offset,
                len: 0,
            })
        );

        // 7. Valid `LAYOUT_RGBA_BUFFER` (`4x2` pixels = 32 bytes, 4B-aligned in `.rodata`) leaves a primitive
        // that draws nothing, and placing it writes `PRIM_KIND_ICON_RGBA` over its pixels at a 4-byte-aligned `atlas_offset`.
        let rodata = layout.rodata_offset as usize;
        arena.as_bytes_mut()[rodata..rodata + 32].fill(0xFF);
        let valid_rgba = [UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_RGBA_BUFFER,
            bg_color: 4 | (2 << 16),
            border_color: 0xCBA6F7FF,
            border_width: 2,
            corner_radius: 8,
            text_offset: layout.rodata_offset,
            text_len: 32,
            width: 320,
            height: 200,
            ..Default::default()
        }];
        arena.capture(&mut solver, &valid_rgba, 0).unwrap();
        let atlas = DeterministicAtlas;
        let stale = GpuPrimitive {
            size: [1.0, 1.0],
            ..GpuPrimitive::default()
        };
        let mut prims = vec![stale; PRIMITIVE_CAPACITY];
        let solved = solver.solve(
            ClipRect::from_viewport(0, 0, 800, 600),
            0,
            0,
            0,
            0,
            None,
            None,
            &atlas,
            &mut prims,
        );
        assert_eq!(solved.emitted_primitives, 1);
        assert_eq!(prims[0], GpuPrimitive::default());
        let base = PIXELS.len() as u32;
        let mut dynamic = [0u8; 64];
        let mut slot = Atlas::new(&mut dynamic, base);
        let dropped = solver.place_images(&mut prims, |pixels| slot.alloc_rgba_aligned(pixels));
        assert_eq!(dropped, 0);
        assert_eq!(prims[0].kind_and_offset >> 24, PRIM_KIND_ICON_RGBA);
        let offset = prims[0].kind_and_offset & 0x00FF_FFFF;
        assert_eq!(offset & 3, 0);
        assert_eq!(dynamic[(offset - base) as usize..][..32], [0xFF; 32]);
        assert_eq!(prims[0].bg_color, 4 | (2 << 16));
        assert_eq!(prims[0].border_color, 0xCBA6F7FF);

        let text = |text_offset: u32, text_len: u32| UiElement {
            parent_idx: u32::MAX,
            text_offset,
            text_len,
            ..Default::default()
        };
        let rgba = |text_offset: u32, text_len: u32, src_w: u32, src_h: u32| UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_RGBA_BUFFER,
            bg_color: src_w | (src_h << 16),
            text_offset,
            text_len,
            ..Default::default()
        };
        let out_of_bounds = |offset: u32, len: u32| {
            Err(LayoutError::TextSliceOutOfBounds {
                index: 0,
                offset,
                len,
            })
        };
        let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
        let bad_utf8 = layout.rodata_offset + 64;
        arena.as_bytes_mut()[bad_utf8 as usize..bad_utf8 as usize + 4].fill(0xFF);
        let slices = [
            (
                "text in the Call Stack",
                vec![text(layout.stack_offset, 4)],
                0,
                out_of_bounds(layout.stack_offset, 4),
            ),
            (
                "text in the guard page below .data",
                vec![text(layout.data_offset - 4, 4)],
                0,
                out_of_bounds(layout.data_offset - 4, 4),
            ),
            (
                "text one byte past the exact .rodata size",
                vec![text(layout.rodata_offset, 4097)],
                0,
                out_of_bounds(layout.rodata_offset, 4097),
            ),
            (
                "text one byte below the frame tail",
                vec![text(frame_end - 17, 16)],
                16,
                out_of_bounds(frame_end - 17, 16),
            ),
            (
                "text in the frame tail",
                vec![text(frame_end - 16, 16)],
                16,
                Ok(()),
            ),
            (
                "text in .data + .bss",
                vec![text(layout.data_offset, 64)],
                0,
                Ok(()),
            ),
            (
                "text in the heap",
                vec![text(layout.heap_offset, 8)],
                0,
                Ok(()),
            ),
            (
                "invalid UTF-8",
                vec![text(bad_utf8, 4)],
                0,
                Err(LayoutError::InvalidUtf8 { index: 0 }),
            ),
            (
                "misaligned RGBA buffer",
                vec![rgba(layout.rodata_offset + 2, 4, 1, 1)],
                0,
                Err(LayoutError::InvalidRgbaBuffer {
                    index: 0,
                    src_w: 1,
                    src_h: 1,
                    offset: layout.rodata_offset + 2,
                    len: 4,
                }),
            ),
            (
                "RGBA length mismatch",
                vec![rgba(layout.rodata_offset, 8, 2, 2)],
                0,
                Err(LayoutError::InvalidRgbaBuffer {
                    index: 0,
                    src_w: 2,
                    src_h: 2,
                    offset: layout.rodata_offset,
                    len: 8,
                }),
            ),
        ];
        for (name, elements, frame_bytes_used, expected) in slices {
            assert_eq!(
                arena.capture(&mut solver, &elements, frame_bytes_used),
                expected,
                "{name}"
            );
        }

        let tail =
            layout.frame_arena_size - FRAME_ELEMENTS_OFFSET - 17 * size_of::<UiElement>() as u32;
        let mut aliased = vec![text(frame_end - tail, tail)];
        aliased.extend((1..17).map(|_| UiElement {
            parent_idx: 0,
            ..text(frame_end - tail, tail)
        }));
        assert_eq!(
            arena.capture(&mut solver, &aliased, tail),
            Err(LayoutError::TextScratchOverflow),
            "17 elements aliasing the whole frame tail"
        );

        let pixel_bytes = 32 * 32 * 4;
        let picture = rgba(layout.rodata_offset, pixel_bytes, 32, 32);
        let mut pictures = vec![picture; (MAX_FRAME_ARENA_SIZE / pixel_bytes) as usize];
        pictures[1..]
            .iter_mut()
            .for_each(|element| element.parent_idx = 0);
        assert_eq!(
            arena.capture(&mut solver, &pictures, 0),
            Ok(()),
            "elements aliasing one buffer up to the pixel limit"
        );
        pictures.push(pictures[1]);
        assert_eq!(
            arena.capture(&mut solver, &pictures, 0),
            Err(LayoutError::RgbaScratchOverflow),
            "one element past the pixel limit"
        );

        let overlap = |element_count: u32, frame_bytes_used: u32| {
            Err(LayoutError::FrameArenaOverlap {
                element_count,
                frame_bytes_used,
            })
        };
        let count_fill = layout.frame_arena_size / size_of::<UiElement>() as u32;
        arena.write_frame_header(count_fill, 0);
        assert_eq!(
            solver.capture_and_validate_pass0(&arena.view()),
            overlap(count_fill, 0),
            "elements alone overflow the Frame Arena"
        );
        arena.write_frame_header(0x0492_4925, 0);
        assert_eq!(
            solver.capture_and_validate_pass0(&arena.view()),
            overlap(0x0492_4925, 0),
            "element_count * 56 wraps u32"
        );

        assert_eq!(
            arena.capture(&mut solver, &[text(layout.stack_offset, 5)], 0),
            out_of_bounds(layout.stack_offset, 5)
        );
        let solved = solver.solve(
            ClipRect::from_viewport(0, 0, 800, 600),
            0,
            0,
            0,
            0,
            None,
            None,
            &atlas,
            &mut prims,
        );
        assert_eq!(
            solved.emitted_primitives, 0,
            "a failed Pass 0 leaves nothing to solve"
        );
    }

    // Catches a text input header that Pass 0 accepts outside .data + .bss and the heap, with a length past its capacity, or with a capacity past its section or one that wraps u32, a valid field whose text in the snapshot keeps its capacity, and a field of one line that keeps the line breaks its guest wrote or a field of many lines that loses them.
    #[test]
    fn pass0_rejects_a_text_input_header_outside_its_contract() {
        let mut arena = TestArena::new();
        let layout = arena.layout;
        let data = layout.data_offset;
        arena.write_text_input(data, 5, b"hello");
        arena.write_text_input(data + 16, 9, b"abcdefgh");
        arena.write_text_input(layout.heap_offset, 3, b"abc");
        arena.write_text_input(layout.heap_offset + 16, 4, b"a\nb\r");
        let field = |text_offset: u32, capacity: u32| UiElement {
            id: FIELD,
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_TEXT_INPUT,
            text_offset,
            text_len: capacity,
            ..Default::default()
        };
        let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
        let mut solver = LayoutSolver::new();
        for (element, frame_bytes_used) in [
            (field(layout.rodata_offset, 8), 0),
            (field(frame_end - 16, 8), 16),
            (field(data + 16, 8), 0),
            (field(data + 48, 16), 0),
            (field(data, u32::MAX - 3), 0),
        ] {
            assert_eq!(
                arena.capture(&mut solver, &[element], frame_bytes_used),
                Err(LayoutError::InvalidTextInput { index: 0 }),
                "{element:?}"
            );
        }

        let root = UiElement {
            parent_idx: u32::MAX,
            ..Default::default()
        };
        let in_data = UiElement {
            parent_idx: 0,
            ..field(data, 8)
        };
        let in_heap = UiElement {
            id: OTHER_FIELD,
            parent_idx: 0,
            ..field(layout.heap_offset, 8)
        };
        let with_breaks = |id, flags| UiElement {
            id,
            parent_idx: 0,
            layout_flags: LAYOUT_TEXT_INPUT | flags,
            ..field(layout.heap_offset + 16, 8)
        };
        let one_line = with_breaks(id("one_line"), 0);
        let lines = with_breaks(id("lines"), LAYOUT_WRAP);
        let elements = [root, in_data, in_heap, one_line, lines];
        assert_eq!(arena.capture(&mut solver, &elements, 0), Ok(()));
        let texts = [1, 2, 3, 4].map(|index| solver.get_element_text(index));
        assert_eq!(texts, ["hello", "abc", "ab", "a\nb\r"]);
    }

    // Catches a Tab that follows the order of the ids after the duplicate check sorts them, a Shift+Tab that steps forward, and a requested focus that names no text input of the frame.
    #[test]
    fn pass0_keeps_the_fields_in_tree_order_and_drops_a_focus_request_for_anything_else() {
        let mut arena = TestArena::new();
        let mut elements = [1, 3, 2].map(|id| UiElement {
            id,
            parent_idx: 0,
            layout_flags: LAYOUT_TEXT_INPUT,
            text_offset: arena.layout.data_offset,
            text_len: 4,
            ..Default::default()
        });
        elements[0].parent_idx = u32::MAX;
        let mut solver = LayoutSolver::new();
        arena.capture(&mut solver, &elements, 0).unwrap();
        let steps = [false, true].map(|is_backward| solver.find_next_text_input(1, is_backward));
        assert_eq!(steps, [Some(3), Some(2)]);

        let request_focus = |arena: &mut TestArena, solver: &mut LayoutSolver, id: u64| {
            let start = arena.layout.frame_arena_offset as usize
                + core::mem::offset_of!(FrameContext, requested_focus);
            arena.as_bytes_mut()[start..start + 8].copy_from_slice(&id.to_le_bytes());
            solver.capture_and_validate_pass0(&arena.view()).unwrap();
            solver.get_requested_focus()
        };
        let kept = [3, 7].map(|id| request_focus(&mut arena, &mut solver, id));
        assert_eq!(kept, [3, 0]);
    }

    // Catches `i32` overflow in Passes 1..4 from guest-controlled `u16` fields, nested rows of expanding children whose preferred width doubles per level past `i64`, the losses of a row of 100,000 shrinking children past `i64` (a panic in debug builds), and the column of a fluid masonry card at the widest width and gap.
    #[test]
    fn passes_1_to_4_survive_u16_extremes_without_overflow() {
        let mut arena = TestArena::new();
        let layout = arena.layout;
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let viewport = ClipRect::from_viewport(0, 0, 1000, 600);

        let chars = 863u32;
        let rodata = layout.rodata_offset as usize;
        arena.as_bytes_mut()[rodata..rodata + chars as usize].fill(b'a');
        let wide_text = [
            UiElement {
                parent_idx: u32::MAX,
                layout_flags: LAYOUT_ROW,
                bg_color: 0x1111_1BFF,
                ..Default::default()
            },
            UiElement {
                parent_idx: 0,
                text_offset: layout.rodata_offset,
                text_len: chars,
                font_size: u16::MAX,
                bg_color: 0x3132_44FF,
                ..Default::default()
            },
        ];
        arena.capture(&mut solver, &wide_text, 0).unwrap();
        solver.solve(viewport, 0, 0, 0, 0, None, None, &atlas, &mut prims);
        let advance_26_6 = (u16::MAX as i64) * 38;
        let expected_w = ((chars as i64) * advance_26_6 + 63) >> 6;
        assert_eq!(prims[1].size[0] as i64, expected_w);

        let mut wide_row = vec![UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_ROW,
            bg_color: 0x1111_1BFF,
            ..Default::default()
        }];
        wide_row.extend((0..32_769).map(|_| UiElement {
            parent_idx: 0,
            width: u16::MAX,
            height: 10,
            bg_color: 0x3132_44FF,
            ..Default::default()
        }));
        arena.capture(&mut solver, &wide_row, 0).unwrap();
        let solved = solver.solve(viewport, 0, 0, 0, 0, None, None, &atlas, &mut prims);
        assert_eq!(
            solved.emitted_primitives, 2,
            "root and first child visible, the rest culled"
        );

        let mut nested_rows = vec![UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_ROW,
            ..Default::default()
        }];
        for row in (0..120).step_by(2) {
            for layout_flags in [LAYOUT_EXPAND_W, LAYOUT_ROW | LAYOUT_EXPAND_W] {
                nested_rows.push(UiElement {
                    parent_idx: row,
                    layout_flags,
                    ..Default::default()
                });
            }
        }
        nested_rows.push(UiElement {
            parent_idx: 120,
            width: u16::MAX,
            height: 10,
            ..Default::default()
        });
        arena.capture(&mut solver, &nested_rows, 0).unwrap();
        solver.solve(viewport, 0, 0, 0, 0, None, None, &atlas, &mut prims);
        assert_eq!(solver.get_node_rect(0).w, 1000);

        let mut shrinking_row = vec![UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_ROW,
            gap: u16::MAX,
            ..Default::default()
        }];
        shrinking_row.extend((0..100_000).map(|_| UiElement {
            parent_idx: 0,
            layout_flags: LAYOUT_WRAP,
            text_offset: layout.rodata_offset,
            text_len: 8,
            font_size: u16::MAX,
            padding: [0, u16::MAX, 0, u16::MAX],
            ..Default::default()
        }));
        arena.capture(&mut solver, &shrinking_row, 0).unwrap();
        solver.solve(viewport, 0, 0, 0, 0, None, None, &atlas, &mut prims);
        let min_w = 2 * i32::from(u16::MAX);
        assert!((1..=100_000).all(|index| solver.get_node_rect(index).w == min_w));

        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().masonry().gap(u16::MAX), |ui| {
            ui.node(Style::new().w(u16::MAX).expand_w().h(10));
        });
        solver.solve(viewport, 0, 0, 0, 0, None, None, &atlas, &mut prims);
        assert_eq!(solver.get_node_rect(1).w, i32::from(u16::MAX));
    }

    // Catches pixel loss in `LAYOUT_EXPAND_W` / `LAYOUT_EXPAND_H` when integer division has a
    // non-zero remainder (`100 / 3`) or an expanding child whose content takes more than an equal
    // share, and verifies cross-axis expand (`LAYOUT_EXPAND_W` in `LAYOUT_COL`).
    #[test]
    fn pass2_and_pass4_conserve_exact_pixels_across_main_and_cross_axes() {
        let mut arena = TestArena::new();
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];

        let elements = [
            UiElement {
                parent_idx: u32::MAX,
                layout_flags: LAYOUT_ROW,
                padding: [10, 13, 10, 13],
                gap: 7,
                bg_color: 0x11111BFF,
                ..Default::default()
            },
            UiElement {
                parent_idx: 0,
                width: 100,
                layout_flags: LAYOUT_EXPAND_H,
                bg_color: 0x313244FF,
                ..Default::default()
            },
            UiElement {
                parent_idx: 0,
                layout_flags: LAYOUT_COL | LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
                bg_color: 0x45475AFF,
                ..Default::default()
            },
            UiElement {
                parent_idx: 2,
                width: 80,
                height: 30,
                bg_color: 0x585B70FF,
                ..Default::default()
            },
            UiElement {
                parent_idx: 0,
                layout_flags: LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
                bg_color: 0x313244FF,
                ..Default::default()
            },
            UiElement {
                parent_idx: 0,
                layout_flags: LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
                bg_color: 0x313244FF,
                ..Default::default()
            },
        ];

        arena.capture(&mut solver, &elements, 0).unwrap();
        solver.solve(
            ClipRect::from_viewport(0, 0, 1000, 600),
            0,
            0,
            0,
            0,
            None,
            None,
            &atlas,
            &mut prims,
        );

        // Conservation law: sum of the 4 row children's widths + horizontal padding (26) + 3 gaps (21) == 1000.
        let (w1, w2, w4, w5) = (
            prims[1].size[0] as i32,
            prims[2].size[0] as i32,
            prims[4].size[0] as i32,
            prims[5].size[0] as i32,
        );
        assert_eq!(w1 + w2 + w4 + w5 + 26 + 3 * 7, 1000);
        let shares = [w2, w4, w5];
        assert!(shares.iter().max().unwrap() - shares.iter().min().unwrap() <= 1);

        // Cross-axis expand law: all `LAYOUT_EXPAND_H` children take `inner_h = 600 - 20 = 580`.
        for idx in [1, 2, 4, 5] {
            assert_eq!(prims[idx].size[1] as i32, 580);
        }
    }

    // Catches Pass 3 vs Pass 4 line-break divergence and a short child off the middle of its line, and
    // verifies 0-guest-cycle resize reflow (`1000x600` -> `500x600` -> `300x600`) on one snapshot.
    #[test]
    fn zero_guest_cycle_resize_reflows_wrapped_rows_and_text() {
        let mut arena = TestArena::new();
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];

        let elements = [
            UiElement {
                parent_idx: u32::MAX,
                layout_flags: LAYOUT_COL,
                bg_color: 0x11111BFF,
                ..Default::default()
            },
            UiElement {
                parent_idx: 0,
                layout_flags: LAYOUT_ROW | LAYOUT_WRAP | LAYOUT_EXPAND_W | ALIGN_CENTER_CROSS,
                bg_color: 0x1E1E2EFF,
                ..Default::default()
            },
            UiElement {
                parent_idx: 1,
                width: 300,
                height: 20,
                bg_color: 0x313244FF,
                ..Default::default()
            },
            UiElement {
                parent_idx: 1,
                width: 200,
                height: 100,
                bg_color: 0x45475AFF,
                ..Default::default()
            },
            UiElement {
                parent_idx: 1,
                width: 300,
                height: 100,
                bg_color: 0x585B70FF,
                ..Default::default()
            },
            UiElement {
                parent_idx: 0,
                layout_flags: LAYOUT_EXPAND_W,
                height: 40,
                bg_color: 0xCBA6F7FF,
                ..Default::default()
            },
        ];

        // Capture once (simulating 1 guest `render()`), then pass `arena: None` across all resizes.
        arena.capture(&mut solver, &elements, 0).unwrap();

        // 1. Wide viewport (`1000x600`): 1 row of height `100 px`; footer at `y = 100`, `width = 1000`.
        solver.solve(
            ClipRect::from_viewport(0, 0, 1000, 600),
            0,
            0,
            0,
            0,
            None,
            None,
            &atlas,
            &mut prims,
        );
        assert_eq!(
            (prims[1].size, prims[4].pos, prims[5].pos, prims[5].size[0]),
            ([1000.0, 100.0], [500.0, 0.0], [0.0, 100.0], 1000.0)
        );
        assert_eq!(prims[2].pos, [0.0, 40.0]);

        // 2. Medium resize (`500x600`): forward order packs (`300x20` + `200x100` -> row 1 height 100)
        // and wraps `300x100` onto row 2 (`y = 100`), growing height to `200 px` and pushing footer to `y = 200`.
        solver.solve(
            ClipRect::from_viewport(0, 0, 500, 600),
            0,
            0,
            0,
            0,
            None,
            None,
            &atlas,
            &mut prims,
        );
        assert_eq!(
            (prims[1].size, prims[4].pos, prims[5].pos, prims[5].size[0]),
            ([500.0, 200.0], [0.0, 100.0], [0.0, 200.0], 500.0)
        );
        assert_eq!(prims[2].pos, [0.0, 40.0]);

        // 3. Narrow resize (`300x600`): all 3 children stack onto 3 rows (`20 + 100 + 100 = 220 px`),
        // pushing the footer down to `y = 220`, `width = 300`.
        solver.solve(
            ClipRect::from_viewport(0, 0, 300, 600),
            0,
            0,
            0,
            0,
            None,
            None,
            &atlas,
            &mut prims,
        );
        assert_eq!(prims[1].size, [300.0, 220.0]);
        assert_eq!(
            (prims[3].pos, prims[4].pos, prims[5].pos, prims[5].size[0]),
            ([0.0, 20.0], [0.0, 120.0], [0.0, 220.0], 300.0)
        );

        // Multi-space text wrapping preserves intermediate words ("a b") and re-measures from phase 0,
        // falling back to character-boundary wrapping when a single word exceeds `limit_px`.
        let mut lines = Vec::new();
        for_each_text_line("a b cdefg", 10, Some(32), true, &atlas, |s, w, off| {
            lines.push((s, w, off));
            ControlFlow::Continue(())
        });
        assert_eq!(lines, vec![("a b", 18, 0), ("cdefg", 30, 4)]);

        lines.clear();
        for_each_text_line("a b cdefg", 10, Some(28), true, &atlas, |s, w, off| {
            lines.push((s, w, off));
            ControlFlow::Continue(())
        });
        assert_eq!(lines, vec![("a b", 18, 0), ("cdef", 24, 4), ("g", 6, 8)]);
    }

    // Catches a solve at a scroll past the end of the content, which drew the cards above the viewport and hit tested the pointer where nothing was drawn.
    #[test]
    fn a_scroll_past_the_end_solves_at_the_end() {
        let mut arena = TestArena::new();
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        arena
            .capture(&mut solver, &build_card_list(100), 0)
            .unwrap();
        let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
        let mut at_end = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let mut past_end = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let content_h = solver
            .solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut at_end)
            .content_h;
        assert_eq!(content_h, 8_000);
        let end = solver.solve(
            viewport,
            content_h - 800,
            500,
            790,
            0,
            None,
            None,
            &atlas,
            &mut at_end,
        );
        let past = solver.solve(
            viewport,
            content_h + 5_000,
            500,
            790,
            0,
            None,
            None,
            &atlas,
            &mut past_end,
        );
        assert_eq!(end.hot_id, 100);
        assert_eq!(past.hot_id, end.hot_id);
        assert_eq!(past.emitted_primitives, end.emitted_primitives);
        assert_eq!(
            past_end[..past.emitted_primitives],
            at_end[..end.emitted_primitives]
        );
    }

    // Catches `u16` coordinate overflow (`800,000 px > 65,535`), negative `scroll_y` underflow,
    // viewport culling leaks, and click-through hit-testing on clipped elements across 10,000 cards.
    #[test]
    fn ten_thousand_cards_scroll_culling_and_clipped_hit_testing() {
        let mut arena = TestArena::new();
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let elements = build_card_list(10_000);

        arena.capture(&mut solver, &elements, 0).unwrap();

        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        // Scroll down to `scroll_y = 400_000 px` (card #5001 at `y = 0`, well beyond `u16::MAX = 65,535`).
        let res = solver.solve(
            ClipRect::from_viewport(0, 0, 1000, 800),
            400_000,
            500,
            10,
            0,
            None,
            None,
            &atlas,
            &mut prims,
        );

        // Root + 12 visible/shadow-touching cards = 13 primitives (9,988 off-screen cards culled!).
        assert_eq!(res.emitted_primitives, 13);
        // Mouse at `(500, 10)` hits card #5001 (`y = 0..80`), NOT card #5000 (`y = -80..0`).
        assert_eq!(res.hot_id, 5001);

        // A five-slot slice catches a write cursor that advances without writing or writes without advancing.
        let mut capped = [GpuPrimitive::default(); 5];
        let capped_res = solver.solve(
            ClipRect::from_viewport(0, 0, 1000, 800),
            400_000,
            500,
            10,
            0,
            None,
            None,
            &atlas,
            &mut capped,
        );
        assert_eq!(
            capped_res,
            LayoutSolveResult {
                hot_id: 5001,
                hot_index: Some(5001),
                is_hot_pressable: false,
                emitted_primitives: 5,
                dropped_primitives: 8,
                content_h: 800_000,
            }
        );
        assert_eq!(capped[..], prims[..5]);
    }

    // Catches an index hit test that skips id 0 elements or finds an element of a solve that was forgotten, swapped out or cleared, and a node rect or clip that misses the scroll offset.
    #[test]
    fn the_index_hit_test_finds_the_scrolled_card_and_an_element_without_an_id() {
        let mut arena = TestArena::new();
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
        arena
            .capture(&mut solver, &build_card_list(10_000), 0)
            .unwrap();
        solver.solve(viewport, 400_000, 500, 10, 0, None, None, &atlas, &mut []);
        assert_eq!(solver.hit_test_index(500, 10), Some(5001));
        let card = solver.get_node_rect(5001);
        assert_eq!([card.y, card.h], [0, 80]);
        assert_eq!(
            solver.get_node_clip(5001),
            ClipRect::from_viewport(0, 0, 1000, 80)
        );
        solver.forget_solve();
        assert_eq!(solver.hit_test_index(500, 10), None);
        solver.solve(viewport, 400_000, 500, 10, 0, None, None, &atlas, &mut []);
        solver.swap_frame(&mut CapturedFrame::default());
        assert_eq!(solver.hit_test_index(500, 10), None);

        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col().pad(10), |ui| {
            ui.node(Style::new().w(100).h(50));
        });
        assert_eq!(solver.hit_test_index(50, 30), None);
        solver.solve(viewport, 0, 50, 30, 0, None, None, &atlas, &mut []);
        assert_eq!(solver.hit_test(50, 30), 0);
        assert_eq!(solver.hit_test_index(50, 30), Some(1));
    }

    // Catches a short tree that reports the viewport as its content height after Pass 4A stretches the root, while the 10,000-card test pins the tall case at 800,000.
    #[test]
    fn a_short_tree_reports_its_own_height_while_its_root_stretches_to_the_viewport() {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col().pad(10).gap(4), |ui| {
            ui.node(Style::new().w(100).h(50));
            ui.node(Style::new().w(100).h(50));
        });
        let short = solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        assert_eq!(short.content_h, 124);
        assert_eq!(solver.get_node_rect(0).h, 800);
    }

    // Catches an expanding child that takes its share of the parent height before the parent took its share, a share that loses the odd pixel, a root with a fixed height stretched to the viewport, a column that centers children that took all its free height, and a list of expanding nodes kept from the frame before.
    #[test]
    fn expanding_children_share_the_final_height_of_their_parent_down_the_tree() {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let viewport = ClipRect::from_viewport(0, 0, 400, 500);
        let node = |height| Style::new().w(10).h(height);
        for _ in 0..2 {
            let mut ui = solver.begin_host_frame(0, 0);
            ui.container(Style::new().col().h(300), |ui| {
                ui.node(node(40));
                let column = Style::new().col().center_main().expand_h().w(100);
                ui.container(column, |ui| {
                    ui.node(node(10).expand_h());
                    ui.node(node(10).expand_h());
                    ui.node(node(3));
                });
                ui.node(node(10).expand_h());
                ui.container(Style::new().col().center_main().h(60), |ui| {
                    ui.node(node(20));
                });
            });
            solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
            let spans: Vec<[i32; 2]> = (1..9)
                .map(|index| {
                    let rect = solver.get_node_rect(index);
                    [rect.y, rect.h]
                })
                .collect();
            assert_eq!(
                spans,
                [
                    [0, 40],
                    [40, 106],
                    [40, 51],
                    [91, 52],
                    [143, 3],
                    [146, 94],
                    [240, 60],
                    [260, 20]
                ]
            );
        }
    }

    #[test]
    fn an_expanding_wrap_text_and_wrap_row_share_the_free_width_of_a_row_and_break_into_lines() {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let message = "word ".repeat(40);
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().row().w(400).pad(8).gap(8), |ui| {
            ui.node(Style::new().w(16).h(16));
            ui.text(Style::new().wrap().expand_w().font(14), &message);
            ui.container(Style::new().row().wrap().expand_w().gap(8), |ui| {
                for _ in 0..4 {
                    ui.node(Style::new().w(60).h(10));
                }
            });
            ui.node(Style::new().w(80).h(24));
        });
        let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
        solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        let row = solver.get_node_rect(0);
        let [icon, text, cards, button] = [1, 2, 3, 8].map(|index| solver.get_node_rect(index));
        assert_eq!(icon.w + text.w + cards.w + button.w + 3 * 8 + 2 * 8, row.w);
        assert!(text.h > atlas.line_height(14));
        assert!(cards.h > 10);
        assert!(button.x + button.w <= row.x + row.w - 8);
    }

    #[test]
    fn a_child_wider_than_its_parent_stops_at_the_parent_unless_it_sets_a_width_or_holds_pixels() {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let paragraph = "word ".repeat(200);
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().col().expand_w(), |ui| {
                ui.node(Style::new().w(800).h(20));
                ui.text(Style::new().wrap().expand_w().font(14), &paragraph);
                ui.text(Style::new().wrap().font(14), &paragraph);
            });
            ui.container(Style::new().col().w(200), |ui| {
                ui.node(Style::new().w(300).expand_w().h(10));
            });
            ui.container(Style::new().col().w(100), |ui| {
                ui.container(Style::new().col(), |ui| {
                    ui.rgba_buffer(Style::new(), &[], 160, 10);
                });
            });
        });
        let viewport = ClipRect::from_viewport(0, 0, 500, 800);
        solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        let [section, filling, hugging, sized, frame, pixels] =
            [1, 3, 4, 6, 8, 9].map(|index| solver.get_node_rect(index));
        assert_eq!([section.w, filling.w, hugging.w], [500, 500, 500]);
        assert!(filling.h > atlas.line_height(14) && hugging.h > atlas.line_height(14));
        assert_eq!([sized.w, frame.w, pixels.w], [300, 100, 160]);
    }

    #[test]
    fn a_row_without_a_width_gives_each_expanding_child_room_for_the_widest_one() {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().row().pad(4).gap(8), |ui| {
                for width in [120, 40] {
                    ui.container(Style::new().col().expand_w(), |ui| {
                        ui.node(Style::new().w(width).h(10));
                    });
                }
            });
        });
        let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
        solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        let [row, wide, wide_content, narrow, narrow_content] =
            [1, 2, 3, 4, 5].map(|index| solver.get_node_rect(index));
        assert_eq!(wide.w + narrow.w + 8 + 2 * 4, row.w);
        assert!(wide.w >= wide_content.w && narrow.w >= narrow_content.w);
    }

    // Catches a row that leaves the widths of its permille children in the free width of its expanding children, a share computed per child that loses the odd pixel, a permille child that drops the width its row wrote, and a permille above 1000 that is not cut to the whole row.
    #[test]
    fn a_row_hands_its_permille_children_their_shares_before_its_expanding_children_take_the_rest()
    {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let row = Style::new().row().w(1003 + 2 * 4).pad(4);
        let share = |permille| Style::new().w_permille(permille).h(10);
        let expanding = Style::new().expand_w().h(10);
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.container(row.gap(7), |ui| {
                ui.node(share(300));
                ui.node(expanding);
            });
            ui.container(row.gap(7), |ui| {
                ui.node(share(333));
                ui.node(share(333));
                ui.node(expanding);
            });
            ui.container(row, |ui| {
                for permille in [333, 333, 334] {
                    ui.node(share(permille));
                }
            });
            ui.container(row, |ui| {
                ui.node(share(1500));
            });
        });
        let viewport = ClipRect::from_viewport(0, 0, 1200, 800);
        solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        let widths = [2, 3, 5, 6, 7, 9, 10, 11, 13].map(|index| solver.get_node_rect(index).w);
        assert_eq!(widths, [300, 696, 333, 334, 322, 333, 334, 336, 1003]);
    }

    // Catches a permille child of a column, a wrap row or an overlay that takes the width of the row walk or counts in the free width of its row, an overlay above 1000 that is not cut to its parent, a root that ignores the flag, and a parent with no width that counts a permille child in its own width.
    #[test]
    fn a_permille_child_takes_its_share_of_the_inner_width_of_any_other_parent_and_the_root_of_the_viewport()
     {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let share = |permille| Style::new().w_permille(permille).h(10);
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col().w_permille(750), |ui| {
            ui.container(Style::new().col().w(403), |ui| {
                ui.node(share(250));
            });
            ui.container(Style::new().row().wrap().w(403), |ui| {
                ui.node(share(500));
            });
            ui.container(Style::new().row().w(403), |ui| {
                ui.node(Style::new().expand_w().h(10));
                ui.node(share(1500).overlay());
            });
            ui.container(Style::new().col(), |ui| {
                ui.node(Style::new().w(400).h(10));
                ui.node(share(500));
            });
        });
        let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
        solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        let widths = [0, 2, 4, 6, 7, 10].map(|index| solver.get_node_rect(index).w);
        assert_eq!(widths, [750, 100, 201, 403, 403, 200]);
    }

    // Catches a row walk that skips a permille child of 0, which then keeps the width it got in an earlier solve because the scratch is never zeroed, and a permille child that keeps the width of an earlier size of its row.
    #[test]
    fn a_permille_child_of_a_row_follows_its_row_and_keeps_no_width_of_an_earlier_solve() {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let build_row = |solver: &mut LayoutSolver, permille| {
            let mut ui = solver.begin_host_frame(0, 0);
            ui.container(Style::new().row(), |ui| {
                ui.node(Style::new().w_permille(permille).h(10));
                ui.node(Style::new().expand_w().h(10));
            });
        };
        let solve_share = |solver: &mut LayoutSolver, view_w| {
            let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
            solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
            solver.get_node_rect(1).w
        };
        build_row(&mut solver, 500);
        assert_eq!(solve_share(&mut solver, 1000), 500);
        assert_eq!(solve_share(&mut solver, 600), 300);
        build_row(&mut solver, 0);
        assert_eq!(solve_share(&mut solver, 600), 0);
    }

    // Catches an element with both the permille and the expand flag that counts as an expanding child of its row, so the real expanding child loses its width or a centered row stops centering.
    #[test]
    fn an_element_with_the_permille_and_the_expand_flag_is_a_permille_child_of_its_row() {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let fit = Style::new().w(100).h(10);
        let both = Style::new().w_permille(250).expand_w().h(10);
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().row().w(400).gap(10), |ui| {
                ui.node(fit);
                ui.node(both);
                ui.node(Style::new().expand_w().h(10));
            });
            ui.container(Style::new().row().center_main().w(400).gap(10), |ui| {
                ui.node(fit);
                ui.node(both);
            });
        });
        let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
        solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        let spans = [2, 3, 4, 6, 7].map(|index| {
            let rect = solver.get_node_rect(index);
            [rect.x, rect.w]
        });
        assert_eq!(
            spans,
            [[0, 100], [110, 100], [220, 180], [95, 100], [205, 100]]
        );
    }

    // Catches a row too narrow for a paragraph and a button that pushes the button past its edge, a button that gives up width to the paragraph, and a paragraph that keeps its shrunk width once its row fits again.
    #[test]
    fn a_paragraph_beside_a_button_in_a_narrow_row_wraps_and_leaves_the_button_whole() {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().row().gap(8), |ui| {
                ui.text(Style::new().wrap().font(10), &"word ".repeat(10));
                ui.button(HOST_BUTTON, "Go", Variant::Secondary);
            });
        });
        let mut solve_row = |view_w| {
            let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
            solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
            [1, 2, 3].map(|index| solver.get_node_rect(index))
        };
        let wide = solve_row(1000);
        let [row, text, button] = solve_row(200);
        assert_eq!(button.w, wide[2].w);
        assert_eq!(button.x + button.w, row.x + row.w);
        assert!(text.h > wide[1].h);
        assert_eq!(solve_row(1000), wide);
    }

    // Catches a running sum replaced by a product per child that loses the odd pixel, a column that sums the minimums of its children or counts its gaps, a row that shrinks below its summed minimum, a text with no wrap or a picture that shrinks, a deficit past the room that pushes a child below its minimum, a centered row in deficit that shifts its children or counts an overlay in its room, an expanding child that takes a negative share or counts in the room, and a permille child that loses its share.
    #[test]
    fn a_row_in_deficit_shrinks_each_fit_child_in_proportion_to_its_room_above_its_minimum() {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let wrap = Style::new().wrap().font(10);
        let long = "word ".repeat(10);
        let short = "word ".repeat(4);
        let node = |width| Style::new().w(width).h(10);
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().row().w(306).pad(3).gap(7), |ui| {
                ui.container(Style::new().col().pad(5).gap(6), |ui| {
                    ui.text(wrap, &long);
                    ui.node(node(40));
                    ui.node(node(20));
                });
                ui.container(Style::new().row().pad(5).gap(4), |ui| {
                    ui.text(wrap, &short);
                    ui.node(node(20));
                });
            });
            ui.container(Style::new().row().center_main().w(200).gap(8), |ui| {
                ui.text(Style::new().font(10), "label");
                ui.text(wrap, &long);
                ui.node(Style::new().overlay().w(40).h(10));
            });
            ui.container(Style::new().row().w(50).gap(8), |ui| {
                ui.text(wrap.pad(2), &long);
                ui.node(node(60));
            });
            ui.container(Style::new().row().w(330).gap(8), |ui| {
                ui.container(Style::new().col().expand_w(), |ui| {
                    ui.text(wrap, &long);
                    ui.node(node(30));
                });
                ui.text(wrap, &long);
                ui.text(wrap, &short);
            });
            ui.container(Style::new().row().w(200).gap(8), |ui| {
                ui.node(Style::new().w_permille(500).h(10));
                ui.text(wrap, &long);
                ui.rgba_buffer(Style::new(), &[], 30, 10);
            });
        });
        let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
        solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        let widths = [2, 6, 7, 10, 11, 14, 15, 17, 20, 21, 23, 24, 25]
            .map(|index| solver.get_node_rect(index).w);
        assert_eq!(
            widths,
            [193, 100, 66, 30, 162, 4, 60, 0, 225, 89, 100, 54, 30]
        );
        assert_eq!(solver.get_node_rect(10).x, 0);
    }

    // Catches a row walk that skips a row in deficit where no child has room, which leaves its children the widths of an earlier frame because the scratch is never zeroed, and a Pass 1 that keeps the minimum widths measured for the frame before.
    #[test]
    fn a_row_in_deficit_keeps_no_width_and_no_minimum_of_an_earlier_frame() {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
        let wrapping = ([Style::new().wrap(); 2], [46, 46]);
        let fixed = ([Style::new().w(70), Style::new().w(50)], [70, 50]);
        for (children, widths) in [wrapping, fixed, wrapping] {
            let mut ui = solver.begin_host_frame(0, 0);
            ui.container(Style::new().col(), |ui| {
                ui.container(Style::new().row().w(100).gap(8), |ui| {
                    for child in children {
                        ui.text(child.font(10), "word word word");
                    }
                });
            });
            solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
            assert_eq!([2, 3].map(|index| solver.get_node_rect(index).w), widths);
        }
    }

    // Catches parts joined out of order, a number in the middle that loses its digits, and an empty part that moves the offset of the next text.
    #[test]
    fn a_host_text_of_three_parts_with_a_number_in_the_middle_and_an_empty_part_lands_as_one_text()
    {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0, 0);
        let text_style = Style::new().font(16).text_color(HOST_TEXT_COLOR);
        ui.container(Style::new().col(), |ui| {
            ui.text(text_style, ("cards: ", 10_000, ""));
            ui.text(text_style, "after");
        });
        let texts: Vec<&str> = (0..3).map(|index| solver.get_element_text(index)).collect();
        assert_eq!(texts, ["", "cards: 10000", "after"]);
    }

    // Catches a wrong offset into text_scratch, a wrong current_parent after a container closes, and a button that turns into a container plus a text.
    #[test]
    fn a_host_frame_built_with_nak_ui_lands_in_the_solver_with_its_parents_texts_and_one_element_per_button()
     {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0, 0);
        let text_style = Style::new().font(16).text_color(HOST_TEXT_COLOR);
        ui.container(Style::new().col().pad(8).gap(4).bg(HOST_ROOT_BG), |ui| {
            ui.container(Style::new().col().gap(4), |ui| {
                ui.text(text_style, "first");
                ui.text(text_style, "second");
            });
            ui.text(text_style, format_args!("count {}", 42));
            ui.button(HOST_BUTTON, "Go", Variant::Secondary);
        });
        assert_eq!(ui.get_element_count(), 6);

        let parents: Vec<u32> = solver
            .elements()
            .iter()
            .map(|element| element.parent_idx)
            .collect();
        assert_eq!(parents, [u32::MAX, 0, 1, 1, 0, 0]);
        let texts: Vec<&str> = (0..6).map(|index| solver.get_element_text(index)).collect();
        assert_eq!(texts, ["", "", "first", "second", "count 42", "Go"]);
        assert_eq!(solver.elements()[5].id, HOST_BUTTON);
        let glyphs: usize = texts
            .iter()
            .map(|text| text.chars().filter(|ch| !ch.is_whitespace()).count())
            .sum();

        let atlas = DeterministicAtlas;
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let solved = solver.solve(
            ClipRect::from_viewport(0, 0, 400, 300),
            0,
            0,
            0,
            0,
            None,
            None,
            &atlas,
            &mut prims,
        );
        assert_eq!(solved.emitted_primitives, 2 + glyphs);
    }

    // Catches an overlay that still takes space in its parent's flow, moves an in-flow sibling, or lands away from its anchored corner.
    #[test]
    fn overlays_leave_the_flow_untouched_and_land_at_the_inner_origin_the_center_and_the_bottom_right_corner()
     {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0, 0);
        let root = Style::new()
            .row()
            .center_main()
            .w(400)
            .h(300)
            .pad(10)
            .gap(8)
            .bg(HOST_ROOT_BG);
        ui.container(root, |ui| {
            ui.node(Style::new().overlay().expand_w().h(20).bg(HOST_ROOT_BG));
            ui.node(Style::new().w(100).h(50).bg(HOST_ROOT_BG));
            let centered = Style::new()
                .col()
                .center_main()
                .gap(4)
                .overlay()
                .anchor_center()
                .w(100)
                .h(60)
                .bg(HOST_ROOT_BG);
            ui.container(centered, |ui| {
                ui.node(Style::new().w(40).h(20).bg(HOST_ROOT_BG));
                ui.node(Style::new().overlay().expand_h().w(20).bg(HOST_ROOT_BG));
            });
            ui.node(
                Style::new()
                    .overlay()
                    .anchor_right()
                    .anchor_bottom()
                    .w(40)
                    .h(30)
                    .bg(HOST_ROOT_BG),
            );
        });

        let atlas = DeterministicAtlas;
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let solved = solver.solve(
            ClipRect::from_viewport(0, 0, 400, 300),
            0,
            0,
            0,
            0,
            None,
            None,
            &atlas,
            &mut prims,
        );
        assert_eq!(solved.emitted_primitives, 7);
        let boxes: Vec<[[f32; 2]; 2]> = prims[..7]
            .iter()
            .map(|prim| [prim.pos, prim.size])
            .collect();
        assert_eq!(
            boxes,
            [
                [[0.0, 0.0], [400.0, 300.0]],
                [[10.0, 10.0], [380.0, 20.0]],
                [[150.0, 10.0], [100.0, 50.0]],
                [[150.0, 120.0], [100.0, 60.0]],
                [[150.0, 140.0], [40.0, 20.0]],
                [[150.0, 120.0], [20.0, 60.0]],
                [[350.0, 260.0], [40.0, 30.0]],
            ]
        );
    }

    // Catches a masonry card placed under a taller column, a card placed without the container's content origin, a container height measured by the row wrap rule, and a block of columns off the middle.
    #[test]
    fn masonry_packs_cards_into_the_shortest_column_reflows_on_resize_and_centers_its_columns() {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().masonry().center_main().pad(5).gap(10), |ui| {
            for height in [100, 60, 80, 50] {
                ui.node(Style::new().w(100).h(height));
            }
        });
        let atlas = DeterministicAtlas;
        let viewport = |width| ClipRect::from_viewport(0, 0, width, 400);
        let read_positions = |solver: &LayoutSolver| {
            [1, 2, 3, 4].map(|index| {
                let rect = solver.get_node_rect(index);
                [rect.x, rect.y]
            })
        };

        let solved = solver.solve(viewport(220), 0, -1, -1, 0, None, None, &atlas, &mut []);
        assert_eq!(solved.content_h, 170);
        assert_eq!(
            read_positions(&solver),
            [[5, 5], [115, 5], [115, 75], [5, 115]]
        );
        let solved = solver.solve(viewport(330), 0, -1, -1, 0, None, None, &atlas, &mut []);
        assert_eq!(solved.content_h, 130);
        assert_eq!(
            read_positions(&solver),
            [[5, 5], [115, 5], [225, 5], [115, 75]]
        );
        let wide = viewport(600);
        solver.solve(wide, 0, -1, -1, 0, None, None, &atlas, &mut []);
        let [first, .., last] = [1, 2, 3, 4].map(|index| solver.get_node_rect(index));
        assert!(read_positions(&solver).iter().all(|&[_, y]| y == 5));
        assert!((first.x - 5).abs_diff(600 - 5 - (last.x + last.w)) <= 1);
    }

    // Catches a fluid card that keeps its own width or takes the whole masonry, a column width that counts one gap too many, a count of columns that wants a gap after the last column, a card below its width in a masonry narrower than one column, a card text that keeps its lines on a resize, and an overlay of a masonry that takes a column width.
    #[test]
    fn fluid_masonry_cards_share_the_inner_width_in_as_many_columns_as_fit_and_wrap_their_text_again()
     {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let card = Style::new().col().w(100).expand_w();
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().masonry().expand_w().pad(5).gap(10), |ui| {
                ui.container(card, |ui| {
                    ui.text(Style::new().wrap().expand_w().font(10), &"word ".repeat(8));
                });
                for height in [60, 80, 50] {
                    ui.node(card.h(height));
                }
                ui.node(Style::new().overlay().w(50).expand_w().h(4));
            });
        });
        let mut solve_at = |view_w| {
            let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
            let solved = solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
            let cards = [2, 4, 5, 6].map(|index| {
                let rect = solver.get_node_rect(index);
                [rect.x, rect.w]
            });
            let [text_card, overlay] = [2, 7].map(|index| solver.get_node_rect(index));
            (cards, text_card.h, solved.content_h, overlay.w)
        };
        let three_columns = [[5, 101], [116, 101], [227, 101], [5, 101]];
        assert_eq!(solve_at(335), (three_columns, 39, 109, 325));
        let two_columns = [[5, 125], [140, 125], [5, 125], [140, 125]];
        assert_eq!(solve_at(270), (two_columns, 26, 130, 260));
        assert_eq!(solve_at(90), ([[5, 100]; 4], 39, 269, 80));
    }

    // Catches more than 16 columns, a division by zero for an expanding child with no width in a masonry with no gap, and a column width given to a child of a column with a stray masonry bit or of a wrap row with no masonry flag.
    #[test]
    fn a_fluid_masonry_stops_at_sixteen_columns_and_only_a_masonry_child_with_a_width_takes_a_column()
     {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let fluid = Style::new().w(20).expand_w().h(10);
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().masonry().w(1000).gap(4), |ui| {
                for _ in 0..17 {
                    ui.node(fluid);
                }
            });
            ui.container(Style::new().masonry().w(300), |ui| {
                ui.node(Style::new().expand_w().h(10));
                ui.node(Style::new().expand_w().h(10));
            });
            for parent in [Style::new().masonry().col(), Style::new().row().wrap()] {
                ui.container(parent.w(300).gap(10), |ui| {
                    ui.node(fluid);
                });
            }
        });
        let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
        solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        let rect = |index| solver.get_node_rect(index);
        assert!((2..19).all(|index| rect(index).w == 58));
        assert_eq!([rect(17).x, rect(18).x, rect(18).y], [930, 0, 14]);
        assert_eq!([20, 21, 23, 25].map(|index| rect(index).w), [300; 4]);
        assert_eq!(rect(21).y - rect(20).y, 10);
    }

    // Catches a text hit on the wrong byte of a wrapped line, a press on a button under a transparent overlay that starts a selection, a press on empty space that starts one, a drag that stops over a button or above the text, a backward drag that copies nothing, a highlight box drawn over its glyphs, and a selection that outlives a change in the element count.
    #[test]
    fn text_selection_hits_wrapped_lines_skips_buttons_and_highlights_before_the_glyphs() {
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let style = Style::new().font(10).text_color(HOST_TEXT_COLOR);
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col().w(36), |ui| {
            ui.text(style.wrap().w(36), "hello world");
            ui.container(Style::new().row(), |ui| {
                ui.text(style, "ok");
                ui.button(HOST_BUTTON, "Skip", Variant::Secondary);
            });
            ui.text(style, "καλημέρα");
            ui.node(Style::new().overlay().w(36).h(100));
        });
        let viewport = ClipRect::from_viewport(0, 0, 200, 200);
        solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut prims);
        let hit = |x, y, extends_selection| {
            let pos = solver
                .hit_test_text_pos(x, y, extends_selection, false, &atlas)?
                .pos;
            Some([pos.element_index, pos.byte_offset])
        };
        assert_eq!(hit(12, 4, false), Some([1, 2]));
        assert_eq!(hit(6, 18, false), Some([1, 7]));
        assert_eq!(hit(150, 18, false), Some([1, 11]));
        assert_eq!(hit(20, 30, false), None);
        assert_eq!(hit(20, 30, true), Some([3, 2]));
        assert_eq!(hit(12, 62, false), Some([5, "κα".len()]));
        assert_eq!(hit(4, 190, false), None);
        assert_eq!(hit(4, 190, true), Some([5, "καλημέρα".len()]));
        assert_eq!(hit(4, -5, true), Some([1, 0]));

        let selection = TextSelection {
            anchor: TextPos {
                element_index: 5,
                byte_offset: "κα".len(),
            },
            focus: TextPos {
                element_index: 1,
                byte_offset: 7,
            },
            element_count: 7,
        };
        assert_eq!(
            solver.collect_selected_text(selection).as_deref(),
            Some("orld\nok\nκα")
        );
        let solved = solver.solve(
            viewport,
            0,
            -1,
            -1,
            0,
            Some(selection),
            None,
            &atlas,
            &mut prims,
        );
        let boxes: Vec<usize> = (0..solved.emitted_primitives)
            .filter(|&index| prims[index].bg_color == SELECTION_COLOR)
            .collect();
        let placed: Vec<[f32; 4]> = boxes
            .iter()
            .map(|&index| {
                [prims[index].pos, prims[index].size]
                    .concat()
                    .try_into()
                    .unwrap()
            })
            .collect();
        assert_eq!(
            placed,
            [
                [6.0, 13.0, 24.0, 13.0],
                [0.0, 26.0, 12.0, 13.0],
                [0.0, 58.0, 12.0, 13.0]
            ]
        );
        assert!(
            boxes
                .iter()
                .all(|&index| prims[index + 1].kind_and_offset >> 24 == PRIM_KIND_GLYPH_GRAY)
        );

        let stale = TextSelection {
            element_count: 8,
            ..selection
        };
        let solved = solver.solve(
            viewport,
            0,
            -1,
            -1,
            0,
            Some(stale),
            None,
            &atlas,
            &mut prims,
        );
        assert!(
            prims[..solved.emitted_primitives]
                .iter()
                .all(|prim| prim.bg_color != SELECTION_COLOR)
        );
        assert_eq!(solver.collect_selected_text(stale), None);
    }

    // Catches a drag through the empty space of a card that jumps to a text of the card beside it at the same height, a press there that starts a selection in that card, a drag between cards or past the last one that lands in another column, a transparent overlay or a hollow frame with a text that keeps a drag away from the text under it, an `overlay_at` box that reaches back to the corner of its parent and wins over the pane under the pointer, a text whose lines the clip hides that takes the hit from the visible text before it, and a drag past the short last row of a grid that jumps back to the row above.
    #[test]
    fn a_text_hit_resolves_inside_the_box_under_the_pointer() {
        let style = Style::new().font(10).text_color(HOST_TEXT_COLOR);
        let card = Style::new().col().w(60).gap(8).bg(PAINT_REST_BG);
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().row().gap(12), |ui| {
            ui.container(card, |ui| {
                ui.node(Style::new().h(2));
                ui.text(style, "left");
            });
            ui.container(card, |ui| {
                ui.text(style, "mid");
            });
            ui.container(card, |ui| {
                ui.text(style, "top");
                ui.text(style, "low");
            });
        });
        solve_painted(&mut solver, NO_POINTER, 0);
        assert_eq!(find_text_hit(&solver, [150, 16], true), Some(("top", 3)));
        assert_eq!(find_text_hit(&solver, [150, 16], false), None);
        assert_eq!(find_text_hit(&solver, [140, 5], true), Some(("top", 0)));
        assert_eq!(find_text_hit(&solver, [250, 16], true), Some(("top", 3)));

        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.node(Style::new().h(30));
            ui.text(style, "page");
            let frame = Style::new().overlay().w(200).h(100).border(PAINT_BORDER, 1);
            ui.container(frame, |ui| {
                ui.text(style, "fps");
            });
        });
        solve_painted(&mut solver, NO_POINTER, 0);
        assert_eq!(find_text_hit(&solver, [5, 35], false), Some(("page", 1)));
        assert_eq!(find_text_hit(&solver, [100, 60], true), Some(("page", 4)));

        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.overlay_at(0, 0, |ui| {
                ui.container(Style::new().col().w(100).h(50), |ui| {
                    ui.text(style, "left");
                });
            });
            ui.overlay_at(100, 0, |ui| {
                ui.container(Style::new().col().w(100).h(100), |ui| {
                    ui.text(style, "right");
                });
            });
        });
        solve_painted(&mut solver, NO_POINTER, 0);
        assert_eq!(find_text_hit(&solver, [20, 60], true), Some(("left", 4)));

        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().col().h(30), |ui| {
                ui.text(style, "head");
                ui.text(style.pad(20), "tail");
            });
        });
        solve_painted(&mut solver, NO_POINTER, 0);
        assert_eq!(find_text_hit(&solver, [5, 25], true), Some(("head", 4)));
        assert_eq!(find_text_hit(&solver, [5, 25], false), None);
        assert_eq!(find_text_hit(&solver, [5, 40], true), Some(("head", 4)));

        let tile = Style::new().col().w(60).h(40).bg(PAINT_REST_BG);
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().row().wrap().w(210).gap(12), |ui| {
                for text in ["c0", "c1", "c2", "c3"] {
                    ui.container(tile, |ui| {
                        ui.text(style, text);
                    });
                }
            });
        });
        solve_painted(&mut solver, NO_POINTER, 0);
        assert_eq!(find_text_hit(&solver, [160, 60], true), Some(("c3", 2)));
        assert_eq!(find_text_hit(&solver, [160, 110], true), Some(("c3", 2)));
    }

    // Catches a field whose long text widens the row it expands in, an empty field with no height, a caret left outside the box at the end of a long text, glyphs or a caret painted over the padding, a press on the padding that misses the field, and a solve into an empty slice that drops the scroll of the field.
    #[test]
    fn a_focused_field_fills_its_row_scrolls_to_its_caret_and_paints_inside_its_padding() {
        let long_text = "0123456789".repeat(20);
        let mut solver = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let mut ui = solver.begin_host_frame(0, 0);
        let field = ui.style_text_field(FIELD);
        let empty = ui.style_text_field(OTHER_FIELD).h(0);
        ui.container(Style::new().col().w(300), |ui| {
            ui.container(Style::new().row().w(300).gap(8), |ui| {
                ui.node(Style::new().w(50).h(20));
                ui.text_field_copy(field, &long_text);
                ui.node(Style::new().w(40).h(20));
            });
            ui.text_field_copy(empty, "");
        });
        let focus = FocusedField {
            id: FIELD,
            caret: long_text.len(),
            anchor: long_text.len(),
            scroll_x: 0,
            scroll_y: 0,
            follows_caret: true,
        };
        let viewport = ClipRect::from_viewport(0, 0, 800, 600);
        let solved = solver.solve(
            viewport,
            0,
            -1,
            -1,
            0,
            None,
            Some(focus),
            &atlas,
            &mut prims,
        );
        let [label, field, button, empty] = [2, 3, 4, 5].map(|index| solver.get_node_rect(index));
        assert_eq!(label.w + field.w + button.w + 2 * 8, 300);
        let [top, _, bottom, _] = solver.elements()[5].padding.map(i32::from);
        let line_h = atlas.line_height(solver.elements()[5].font_size);
        assert_eq!(empty.h, top + line_h + bottom);

        let [top, right, bottom, left] = solver.elements()[3].padding.map(i32::from);
        let inner_right = field.x + field.w - right;
        let inner_clip = [
            GpuPrimitive::pack_xy((field.x + left) as u16, (field.y + top) as u16),
            GpuPrimitive::pack_xy(inner_right as u16, (field.y + field.h - bottom) as u16),
        ];
        let caret_w = CARET_WIDTH_PX as f32;
        let emitted = &prims[..solved.emitted_primitives];
        let caret = emitted
            .iter()
            .find(|prim| prim.kind_and_offset >> 24 == PRIM_KIND_BOX && prim.size[0] == caret_w)
            .unwrap();
        assert!(caret.pos[0] + caret_w <= inner_right as f32);
        let glyphs = emitted
            .iter()
            .filter(|prim| prim.kind_and_offset >> 24 == PRIM_KIND_GLYPH_GRAY);
        assert!(
            glyphs
                .chain([caret])
                .all(|prim| [prim.clip_min_xy, prim.clip_max_xy] == inner_clip)
        );
        assert_eq!(
            solver.hit_test(field.x + left / 2, field.y + field.h / 2),
            FIELD
        );
        let scroll = solver.get_field_scroll();
        solver.solve(viewport, 0, -1, -1, 0, None, Some(focus), &atlas, &mut []);
        assert_eq!(solver.get_field_scroll(), scroll);
    }

    // Catches a default write_text_u32 that drops a digit, writes them in reverse, or mishandles zero and the largest value.
    #[test]
    fn a_host_page_writes_each_number_as_its_decimal() {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            for value in HOST_U32_VALUES {
                ui.text(Style::new(), value);
            }
        });
        let texts: Vec<&str> = (1..solver.elements().len())
            .map(|index| solver.get_element_text(index))
            .collect();
        assert_eq!(texts, HOST_U32_VALUES.map(|value| value.to_string()));
    }

    #[test]
    fn a_host_page_writes_a_string_a_cow_and_format_arguments_as_given() {
        let mut solver = LayoutSolver::new();
        let owned = String::from("owned");
        let borrowed: Cow<'_, str> = Cow::Borrowed("borrowed");
        let copied: Cow<'_, str> = Cow::Owned(String::from("copied"));
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.text(Style::new(), &owned);
            ui.text(Style::new(), &borrowed);
            ui.text(Style::new(), &copied);
            ui.text(Style::new(), format_args!("count {} of {}", 3, 7));
        });
        let texts: Vec<&str> = (1..solver.elements().len())
            .map(|index| solver.get_element_text(index))
            .collect();
        assert_eq!(texts, ["owned", "borrowed", "copied", "count 3 of 7"]);
    }

    #[test]
    fn a_progress_bar_always_writes_its_fill_and_draws_it_only_past_zero_width() {
        for (permille, drawn) in [(0, 1), (500, 2)] {
            let mut solver = LayoutSolver::new();
            let mut ui = solver.begin_host_frame(0, 0);
            ui.progress_bar(permille, Tone::Success);
            assert_eq!(ui.get_element_count(), 2);
            let atlas = DeterministicAtlas;
            let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
            let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
            let solved = solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut prims);
            assert_eq!(solved.emitted_primitives, drawn, "permille {permille}");
        }
    }

    // Catches an ext_idx that Pass 0 accepts at or past the end of the table, with an unknown bit or no component in its mask, or with a record that runs past the table, and a table that is unaligned, longer than 4,095 words or outside the readable tail that still lends its records to the elements.
    #[test]
    fn pass0_rejects_an_ext_record_outside_its_contract_and_a_table_it_cannot_read() {
        let mut arena = TestArena::new();
        let layout = arena.layout;
        let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
        let frame_bytes_used = (MAX_EXT_WORDS + 2) * 4;
        let table = frame_end - frame_bytes_used;
        arena.write_words(table, &vec![0; (MAX_EXT_WORDS + 2) as usize]);
        let hover_bg = EXT_HOVER_PAINT | EXT_PAINT_BG << EXT_HOVER_FIELDS_SHIFT;
        let rejected = Err(LayoutError::InvalidElementExt { index: 2 });
        let mut solver = LayoutSolver::new();
        for (offset, mask, ext_count, ext_idx, expected) in [
            (table, hover_bg, 5, 1, Ok(())),
            (table, hover_bg, 5, 6, rejected.clone()),
            (
                table,
                hover_bg | (EXT_MASK_BITS + 1),
                5,
                1,
                rejected.clone(),
            ),
            (
                table,
                EXT_PAINT_BG << EXT_HOVER_FIELDS_SHIFT,
                5,
                1,
                rejected.clone(),
            ),
            (table, hover_bg | EXT_ACTIVE_PAINT, 5, 1, rejected.clone()),
            (table + 1, hover_bg, 5, 1, rejected.clone()),
            (table, hover_bg, MAX_EXT_WORDS + 1, 1, rejected.clone()),
            (layout.stack_offset, hover_bg, 5, 1, rejected.clone()),
        ] {
            arena.write_words(table, &[0; 5]);
            arena.write_words(offset, &[mask, PAINT_HOVER_BG, 0, 0, 0]);
            arena.ext = [offset, ext_count];
            let root = UiElement {
                parent_idx: u32::MAX,
                ..Default::default()
            };
            let plain = UiElement {
                parent_idx: 0,
                ..Default::default()
            };
            let painted = UiElement {
                layout_flags: ext_idx << EXT_IDX_SHIFT,
                ..plain
            };
            let result = arena.capture(&mut solver, &[root, plain, painted], frame_bytes_used);
            assert_eq!(result, expected, "{offset} {mask:#x} {ext_count} {ext_idx}");
        }
    }

    // Catches a card that loses its hover while the pointer is on a child with or without an id, a hover that needs the owner to be the hot element, a chain without the ancestors of the hot element, a hover block read at the field shift of the active block, an active paint with no press, after a drag off the pressed button or under the hover fields it does not name, and a paint that outlives the pointer.
    #[test]
    fn a_card_lights_under_its_children_and_its_button_shows_its_active_paint_only_while_pressed_under_the_pointer()
     {
        let build = |solver: &mut LayoutSolver| {
            let mut ui = solver.begin_host_frame(0, 0);
            ui.container(Style::new().col().pad(8), |ui| {
                let card = Style::new()
                    .col()
                    .pad(8)
                    .gap(8)
                    .radius(10)
                    .bg(PAINT_REST_BG);
                let lit = Paint::new().border(PAINT_BORDER, 2).shadow(6);
                ui.container(card.id(CARD).hover(lit), |ui| {
                    let line = Style::new().font(14).text_color(HOST_TEXT_COLOR);
                    ui.text(line, "a line of text");
                    let button = line.id(CARD_BUTTON).pad(4).bg(PAINT_REST_BG);
                    let hover = Paint::new().bg(PAINT_HOVER_BG).border(PAINT_BORDER, 1);
                    let active = Paint::new().bg(PAINT_ACTIVE_BG);
                    ui.text(button.hover(hover).active(active), "go");
                });
            });
        };
        let mut solver = LayoutSolver::new();
        build(&mut solver);
        let rest: [GpuPrimitive; 2] = collect_boxes(&solve_painted(&mut solver, NO_POINTER, 0))
            .try_into()
            .unwrap();
        let [card, button] = rest;
        let lit_card = GpuPrimitive {
            border_color: PAINT_BORDER,
            border_width: 2.0,
            shadow_blur: 6.0,
            ..card
        };
        let hovered_button = GpuPrimitive {
            bg_color: PAINT_HOVER_BG,
            border_color: PAINT_BORDER,
            border_width: 1.0,
            ..button
        };
        let pressed_button = GpuPrimitive {
            bg_color: PAINT_ACTIVE_BG,
            ..hovered_button
        };
        let on_text = calculate_center(&solver, 2);
        let on_button = calculate_center(&solver, 3);
        for (pointer, pressed_id, expected) in [
            (on_button, 0, [lit_card, hovered_button]),
            (on_text, 0, [lit_card, button]),
            (on_button, CARD_BUTTON, [lit_card, pressed_button]),
            (on_text, CARD_BUTTON, [lit_card, button]),
            (NO_POINTER, CARD_BUTTON, rest),
        ] {
            let boxes = collect_boxes(&solve_painted(&mut solver, pointer, pressed_id));
            assert_eq!(boxes, expected, "{pointer:?} {pressed_id}");
        }
        let mut at_rest = LayoutSolver::new();
        build(&mut at_rest);
        assert_eq!(
            bytemuck::cast_slice::<GpuPrimitive, u8>(&solve_painted(&mut solver, NO_POINTER, 0)),
            bytemuck::cast_slice::<GpuPrimitive, u8>(&solve_painted(&mut at_rest, NO_POINTER, 0))
        );
    }

    #[test]
    fn a_pressed_paint_on_the_hot_element_or_on_a_child_it_owns_makes_it_pressable_and_a_hover_alone_does_not()
     {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col().pad(8).gap(8), |ui| {
            ui.button(PRESS_ONLY, "go", Variant::Secondary);
            ui.toggle(ROW, "Live", true);
            let text = Style::new().font(14).text_color(HOST_TEXT_COLOR);
            let lit = Paint::new().bg(PAINT_HOVER_BG);
            ui.text(text.id(CARD).hover(lit), "hover only");
            ui.text(text, "plain");
        });
        solve_painted(&mut solver, NO_POINTER, 0);
        let points = [1, 3, 5, 6, 7].map(|index| calculate_center(&solver, index));
        let found = points.map(|[mouse_x, mouse_y]| {
            let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
            let viewport = ClipRect::from_viewport(0, 0, 400, 300);
            let atlas = DeterministicAtlas;
            let solved = solver.solve(
                viewport, 0, mouse_x, mouse_y, 0, None, None, &atlas, &mut prims,
            );
            solved.is_hot_pressable
        });
        assert_eq!(found, [true, true, true, false, false]);
    }

    // Catches an owner taken as the element itself, which leaves a track with no id dark under the label of its row, an element with no id that lights under another owner, an element with no owner that lights, an active block read past the record when no hover block comes before it, an active paint that shows under the pointer with no press, a baked Style that names no record, a table that takes a record again where an equal one lies after another record, and a paint that names another record than the equal one it found.
    #[test]
    fn an_element_with_no_id_lights_with_its_nearest_ancestor_with_an_id_and_with_no_other() {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col().pad(8).gap(8), |ui| {
            let block = Style::new().w(40).h(20).bg(PAINT_REST_BG);
            let lit = Paint::new().bg(PAINT_HOVER_BG);
            let pressed = Paint::new().bg(PAINT_ACTIVE_BG);
            let press_only = ui.bake(block.id(PRESS_ONLY).active(pressed));
            let track = ui.bake(block.hover(lit));
            for row in [ROW, OTHER_ROW] {
                ui.container(Style::new().row().gap(8).id(row), |ui| {
                    ui.node(track);
                    ui.text(Style::new().font(14).text_color(HOST_TEXT_COLOR), "label");
                });
            }
            ui.node(block.hover(lit));
            ui.node(press_only);
        });
        assert_eq!(solver.frame.ext_words.len(), 10);
        let [baked, found] =
            [2, 7].map(|index| solver.elements()[index].layout_flags >> EXT_IDX_SHIFT);
        assert_eq!([baked, found], [6, 6]);
        let rest = collect_boxes(&solve_painted(&mut solver, NO_POINTER, 0));
        let [track, other_track, ownerless, press_only] = rest[..] else {
            panic!("four boxes, {rest:?}");
        };
        let on_label = calculate_center(&solver, 3);
        let lit_track = GpuPrimitive {
            bg_color: PAINT_HOVER_BG,
            ..track
        };
        assert_eq!(
            collect_boxes(&solve_painted(&mut solver, on_label, 0)),
            [lit_track, other_track, ownerless, press_only]
        );
        let on_press_only = calculate_center(&solver, 8);
        assert_eq!(
            collect_boxes(&solve_painted(&mut solver, on_press_only, 0)),
            rest
        );
        let pressed = GpuPrimitive {
            bg_color: PAINT_ACTIVE_BG,
            ..press_only
        };
        assert_eq!(
            collect_boxes(&solve_painted(&mut solver, on_press_only, PRESS_ONLY)),
            [track, other_track, ownerless, pressed]
        );
    }

    // Catches a picture that takes the bg of its hover into the word that holds the size of its pixels, and a placement that builds the picture from the element at rest.
    #[test]
    fn a_picture_under_the_pointer_takes_its_hover_border_and_keeps_its_size_word() {
        let mut arena = TestArena::new();
        let layout = arena.layout;
        let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
        let pixels = frame_end - 16;
        let table = pixels - 20;
        arena.write_words(pixels, &[0xFF; 4]);
        let fields = EXT_PAINT_BG | EXT_PAINT_BORDER_COLOR | EXT_PAINT_BORDER_WIDTH;
        let mask = EXT_HOVER_PAINT | fields << EXT_HOVER_FIELDS_SHIFT;
        let width_word = u32::from_le_bytes([0, 0, 3, 0]);
        arena.write_words(table, &[mask, PAINT_HOVER_BG, PAINT_BORDER, 0, width_word]);
        arena.ext = [table, 5];
        let size_word = 2 | 2 << 16;
        let elements = [
            UiElement {
                parent_idx: u32::MAX,
                layout_flags: LAYOUT_COL,
                padding: [8; 4],
                ..Default::default()
            },
            UiElement {
                id: PICTURE,
                parent_idx: 0,
                layout_flags: LAYOUT_RGBA_BUFFER | 1 << EXT_IDX_SHIFT,
                text_offset: pixels,
                text_len: 16,
                width: 20,
                height: 20,
                bg_color: size_word,
                ..Default::default()
            },
        ];
        let mut solver = LayoutSolver::new();
        arena.capture(&mut solver, &elements, 36).unwrap();
        let mut place = |pointer| {
            let mut prims = solve_painted(&mut solver, pointer, 0);
            assert_eq!(solver.place_images(&mut prims, |_| Some(0)), 0);
            prims
                .into_iter()
                .find(|prim| prim.kind_and_offset >> 24 == PRIM_KIND_ICON_RGBA)
                .unwrap()
        };
        let rest = place(NO_POINTER);
        assert_eq!(rest.bg_color, size_word);
        let on_picture = [18, 18];
        let lit = GpuPrimitive {
            border_color: PAINT_BORDER,
            border_width: 3.0,
            ..rest
        };
        assert_eq!(place(on_picture), lit);
    }

    // Catches a paint that follows the owners of an earlier frame, which Pass 1 of a new frame with as many elements drops.
    #[test]
    fn each_frame_paints_by_its_own_owners_while_the_ids_move_between_its_elements() {
        let mut solver = LayoutSolver::new();
        let mut lit = Vec::new();
        for [root, row, child] in [[0, ROW, 0], [0, 0, PRESS_ONLY], [CARD, 0, 0]] {
            let mut ui = solver.begin_host_frame(0, 0);
            ui.container(Style::new().col().pad(8).id(root), |ui| {
                ui.container(Style::new().row().pad(4).id(row), |ui| {
                    let block = Style::new().w(40).h(20).bg(PAINT_REST_BG).id(child);
                    ui.node(block.hover(Paint::new().bg(PAINT_HOVER_BG)));
                });
            });
            solve_painted(&mut solver, NO_POINTER, 0);
            let on_child = calculate_center(&solver, 2);
            let boxes = collect_boxes(&solve_painted(&mut solver, on_child, 0));
            lit.push(boxes[0].bg_color);
        }
        assert_eq!(lit, [PAINT_HOVER_BG; 3]);
    }

    // Catches an active tab that changes under the pointer, a button or a toggle with no id that lights with the ancestor that owns it, a pill around its pressed close button that keeps its hover paint, a component that takes the kept paint of another variant or of the other state of a toggle, and a button that keeps the paint of the theme set before it.
    #[test]
    fn each_component_names_the_paint_of_its_variant_and_of_the_theme_it_was_built_with() {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().row().wrap().gap(8).id(ROW), |ui| {
            ui.tab_pill(TAB, TAB_CLOSE, "active", 160, true, None);
            ui.tab_pill(OTHER_TAB, OTHER_TAB_CLOSE, "other", 160, false, None);
            let off = ui.style_button(0, Variant::Secondary);
            ui.text(off, "off");
            ui.toggle(0, "", false);
            ui.button(PRIMARY_BUTTON, "go", Variant::Primary);
            ui.toggle(TOGGLE_ON, "", true);
            ui.toggle(TOGGLE_OFF, "", false);
            ui.theme = &OTHER_THEME;
            ui.button(OTHER_PRIMARY_BUTTON, "go", Variant::Primary);
        });
        let rest = solve_painted(&mut solver, NO_POINTER, 0);
        let [tab, other_tab, other_close] =
            [TAB, OTHER_TAB, OTHER_TAB_CLOSE].map(|id| find_element(&solver, id));
        let on_tab = calculate_center(&solver, tab + 1);
        assert_eq!(solve_painted(&mut solver, on_tab, 0), rest);
        let on_close = calculate_center(&solver, other_close);
        let [tab_rect, close_rect] =
            [other_tab, other_close].map(|index| solver.get_node_rect(index));
        let hovered = solve_painted(&mut solver, on_close, 0);
        let pressed = solve_painted(&mut solver, on_close, OTHER_TAB_CLOSE);
        let [hovered_tab, pressed_tab, pressed_close] = [
            find_box(&hovered, tab_rect),
            find_box(&pressed, tab_rect),
            find_box(&pressed, close_rect),
        ];
        let theme = Theme::MOCHA;
        assert_eq!(hovered_tab.bg_color, theme.surface_hover);
        assert_eq!(pressed_tab.bg_color, theme.surface_active);
        assert_eq!(pressed_close.bg_color, theme.surface_active);
        let [primary, track_on, track_off, other_primary] = [
            find_element(&solver, PRIMARY_BUTTON),
            find_element(&solver, TOGGLE_ON) + 1,
            find_element(&solver, TOGGLE_OFF) + 1,
            find_element(&solver, OTHER_PRIMARY_BUTTON),
        ];
        let hover_bgs = [primary, track_on, track_off, other_primary].map(|index| {
            let rect = solver.get_node_rect(index);
            let on_element = calculate_center(&solver, index);
            find_box(&solve_painted(&mut solver, on_element, 0), rect).bg_color
        });
        let expected = [
            theme.primary_hover,
            theme.primary_hover,
            theme.surface_active,
            OTHER_THEME.primary_hover,
        ];
        assert_eq!(hover_bgs, expected);
    }

    // Catches hover ids that start above the element under the pointer, come outermost first, take an element with no id, keep an id past the sixth or stay set with the pointer outside.
    #[test]
    fn the_hover_ids_are_the_id_under_the_pointer_and_its_nearest_five_ancestors_with_one() {
        let mut solver = LayoutSolver::new();
        let ids: [u64; 8] = array::from_fn(|depth| id_idx("level", depth as u32));
        let mut ui = solver.begin_host_frame(0, 0);
        fn write_level(ui: &mut Ui<&mut LayoutSolver>, ids: &[u64]) {
            let Some((&id, inner)) = ids.split_first() else {
                ui.node(Style::new().w(20).h(20).bg(PAINT_REST_BG));
                return;
            };
            ui.container(Style::new().col().pad(4).id(id), |ui| {
                ui.container(Style::new().col().pad(4), |ui| write_level(ui, inner));
            });
        }
        write_level(&mut ui, &ids);
        solve_painted(&mut solver, NO_POINTER, 0);
        let innermost = solver.elements().len() - 1;
        let [x, y] = calculate_center(&solver, innermost);
        let nearest_first: [u64; FRAME_HOVER_IDS] = array::from_fn(|slot| ids[7 - slot]);
        assert_eq!(solver.find_hover_ids(x, y), nearest_first);
        let on_second_level = [solver.get_node_rect(2).x + 1, solver.get_node_rect(2).y + 1];
        assert_eq!(
            solver.find_hover_ids(on_second_level[0], on_second_level[1]),
            [ids[1], ids[0], 0, 0, 0, 0]
        );
        assert_eq!(solver.find_hover_ids(-1, -1), [0; FRAME_HOVER_IDS]);
    }

    // Catches an is_hovered that reads only the id under the pointer, answers for the id 0, or leaves the wake unasked, and a frame of the Host that hands its hot id to no hover id.
    #[test]
    fn is_hovered_reads_every_hover_id_and_asks_for_the_wake() {
        let mut solver = LayoutSolver::new();
        let frame = FrameContext {
            hover_ids: [CARD_BUTTON, CARD, 0, 0, 0, 0],
            ..FrameContext::default()
        };
        let mut ui = Ui::new(&mut solver, &frame);
        assert!(!ui.has_requested_hover_wake());
        let hovered = [CARD_BUTTON, CARD, ROW, 0].map(|id| ui.is_hovered(id));
        assert_eq!(hovered, [true, true, false, false]);
        assert!(ui.has_requested_hover_wake());
        assert!(solver.begin_host_frame(ROW, 0).is_hovered(ROW));
    }

    // Catches a solve that skips measure, place or the field scroll while its inputs changed, or keeps a size, a position, a caret, a field scroll, a hit or a hover chain from an earlier solve of the same frame.
    #[test]
    fn every_solve_of_a_kept_frame_lays_out_like_a_new_solver_of_the_same_inputs() {
        let mut kept = LayoutSolver::new();
        build_layout_tour(&mut kept);
        let atlas = DeterministicAtlas;
        let wide = ClipRect::from_viewport(0, 0, 640, 200);
        let narrow = ClipRect::from_viewport(0, 0, 280, 200);
        let short = ClipRect::from_viewport(0, 0, 280, 150);
        let moved = ClipRect::from_viewport(30, 20, 280, 150);
        let pointer = [100, 100];
        let other_pointer = [60, 110];
        let mut probe = LayoutSolver::new();
        build_layout_tour(&mut probe);
        probe.solve(wide, 0, -1, -1, 0, None, None, &atlas, &mut []);
        let on_button = calculate_center(&probe, find_element(&probe, CARD_BUTTON));
        let on_card = calculate_center(&probe, find_element(&probe, CARD));
        let on_card = [
            on_card[0],
            probe.get_node_rect(find_element(&probe, CARD)).y + 1,
        ];
        let selection = TextSelection {
            anchor: TextPos {
                element_index: 3,
                byte_offset: 5,
            },
            focus: TextPos {
                element_index: 19,
                byte_offset: 2,
            },
            element_count: kept.elements().len(),
        };
        let focus = FocusedField {
            id: OTHER_FIELD,
            caret: 5,
            anchor: 1,
            scroll_x: 0,
            scroll_y: 0,
            follows_caret: true,
        };
        let moved_caret = FocusedField {
            caret: 50,
            anchor: 50,
            ..focus
        };
        let scrolled = FocusedField {
            scroll_y: 13,
            follows_caret: false,
            ..focus
        };
        let mut check = |capacity: usize,
                         view_rect: ClipRect,
                         scroll_y: i32,
                         pointer: [i32; 2],
                         selection: Option<TextSelection>,
                         focused_field: Option<FocusedField>,
                         pressed_id: u64| {
            assert_solves_like_a_new_solver(
                &mut kept,
                build_layout_tour,
                capacity,
                pointer,
                |solver, [mouse_x, mouse_y], prims| {
                    solver.solve(
                        view_rect,
                        scroll_y,
                        mouse_x,
                        mouse_y,
                        pressed_id,
                        selection,
                        focused_field,
                        &atlas,
                        prims,
                    )
                },
            );
        };
        let full = PRIMITIVE_CAPACITY;
        let end = 10_000;
        check(full, wide, 0, pointer, None, None, 0);
        check(full, wide, 0, pointer, None, None, 0);
        check(full, wide, 0, on_button, None, None, 0);
        check(full, wide, 0, on_button, None, None, CARD_BUTTON);
        check(full, wide, 0, on_card, None, None, CARD_BUTTON);
        check(full, narrow, 0, on_card, None, None, CARD_BUTTON);
        check(full, narrow, 0, pointer, None, None, 0);
        check(full, short, 0, pointer, None, None, 0);
        check(full, moved, 0, pointer, None, None, 0);
        check(full, moved, 60, pointer, None, None, 0);
        check(full, moved, end, pointer, None, None, 0);
        check(full, moved, end, pointer, None, None, 0);
        check(full, moved, end, other_pointer, None, None, 0);
        check(full, moved, end, other_pointer, Some(selection), None, 0);
        check(full, moved, end, other_pointer, None, Some(focus), 0);
        check(full, moved, end, other_pointer, None, Some(moved_caret), 0);
        check(full, moved, end, other_pointer, None, Some(scrolled), 0);
        check(0, moved, end, other_pointer, None, Some(moved_caret), 0);
        check(full, moved, end, other_pointer, None, Some(moved_caret), 0);
        check(5, moved, end, other_pointer, None, Some(scrolled), 0);
        check(full, moved, end, other_pointer, None, Some(scrolled), 0);
    }

    // Catches a new frame with as many elements that keeps the widths, the child lists, the widest child or an expand count of the frame it replaced.
    #[test]
    fn a_frame_that_replaces_one_with_as_many_elements_lays_out_like_it_does_in_a_new_solver() {
        let node = |parent_idx, layout_flags, width, height| UiElement {
            parent_idx,
            layout_flags,
            width,
            height,
            bg_color: HOST_ROOT_BG,
            ..Default::default()
        };
        let root = node(u32::MAX, LAYOUT_COL, 0, 0);
        let row_frame = [
            root,
            node(0, LAYOUT_ROW, 0, 0),
            node(1, LAYOUT_EXPAND_H, 60, 20),
            node(1, 0, 60, 30),
            node(0, 0, 70, 10),
        ];
        let column_frame = [
            root,
            node(0, LAYOUT_COL | ALIGN_CENTER_MAIN, 0, 100),
            node(1, 0, 40, 20),
            node(1, 0, 40, 30),
            node(0, 0, 50, 10),
        ];
        let mut arena = TestArena::new();
        let mut kept = LayoutSolver::new();
        let atlas = DeterministicAtlas;
        let viewport = ClipRect::from_viewport(0, 0, 400, 300);
        arena.capture(&mut kept, &row_frame, 0).unwrap();
        kept.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        arena.capture(&mut kept, &column_frame, 0).unwrap();
        assert_solves_like_a_new_solver(
            &mut kept,
            |solver| arena.capture(solver, &column_frame, 0).unwrap(),
            PRIMITIVE_CAPACITY,
            [-1, -1],
            |solver, [mouse_x, mouse_y], prims| {
                solver.solve(viewport, 0, mouse_x, mouse_y, 0, None, None, &atlas, prims)
            },
        );
    }

    // Catches a solve that composes a preedit with the widths or the minimum widths of the solve before it, a solve after a preedit that keeps the widths of the composed text, and an empty field sized by its text that squeezes a preedit into the width of its caret or shrinks in a row in deficit.
    #[test]
    fn a_solve_with_a_preedit_and_the_solve_after_it_lay_out_like_a_new_solver() {
        let build_field_row = |solver: &mut LayoutSolver, text: &str| {
            let mut ui = solver.begin_host_frame(0, 0);
            let field = Style::new().id(FIELD).font(14).pad(4);
            ui.container(Style::new().col(), |ui| {
                ui.container(Style::new().row().gap(8).bg(HOST_ROOT_BG), |ui| {
                    ui.text_field_copy(field.text_color(HOST_TEXT_COLOR), text);
                    ui.node(Style::new().w(20).h(10).bg(HOST_ROOT_BG));
                    ui.text(Style::new().wrap().font(14), &"word ".repeat(20));
                });
            });
        };
        let atlas = DeterministicAtlas;
        let viewport = ClipRect::from_viewport(0, 0, 400, 300);
        let focus_at = |caret| FocusedField {
            id: FIELD,
            caret,
            anchor: caret,
            scroll_x: 0,
            scroll_y: 0,
            follows_caret: true,
        };
        let mut kept = LayoutSolver::new();
        build_field_row(&mut kept, "abc");
        for preedit in ["", "xyz", ""] {
            assert_solves_like_a_new_solver(
                &mut kept,
                |solver| build_field_row(solver, "abc"),
                PRIMITIVE_CAPACITY,
                [-1, -1],
                |solver, [mouse_x, mouse_y], prims| {
                    solver.set_preedit(preedit);
                    let focus = Some(focus_at(3));
                    solver.solve(viewport, 0, mouse_x, mouse_y, 0, None, focus, &atlas, prims)
                },
            );
        }

        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let mut solve_field_w = |text: &str, preedit| {
            let mut solver = LayoutSolver::new();
            build_field_row(&mut solver, text);
            solver.set_preedit(preedit);
            let focus = Some(focus_at(text.len()));
            solver.solve(viewport, 0, -1, -1, 0, None, focus, &atlas, &mut prims);
            solver.get_node_rect(2).w
        };
        assert_eq!(solve_field_w("", "xyz"), solve_field_w("xyz", ""));
    }

    #[test]
    #[ignore]
    fn measure_layout_pass0_on_ten_thousand_cards() {
        let elements = build_card_list(10_000);
        let mut arena = TestArena::new();
        let mut solver = LayoutSolver::new();
        arena.capture(&mut solver, &elements, 0).unwrap();
        let view = arena.view();
        measure("layout Pass 0, 10,000 cards", "element", || {
            for _ in 0..MEASURED_FRAMES {
                solver.capture_and_validate_pass0(&view).unwrap();
            }
            MEASURED_FRAMES * elements.len() as u64
        });
    }

    #[test]
    #[ignore]
    fn measure_layout_solve_on_ten_thousand_cards() {
        let elements = build_card_list(10_000);
        let mut arena = TestArena::new();
        let mut solver = LayoutSolver::new();
        arena.capture(&mut solver, &elements, 0).unwrap();
        let atlas = DeterministicAtlas;
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        measure("layout Passes 1..4, 10,000 cards", "element", || {
            for _ in 0..MEASURED_FRAMES {
                solver.forget_solve();
                solver.solve(
                    ClipRect::from_viewport(0, 0, 1000, 800),
                    400_000,
                    500,
                    10,
                    0,
                    None,
                    None,
                    &atlas,
                    &mut prims,
                );
            }
            MEASURED_FRAMES * elements.len() as u64
        });
    }

    #[test]
    #[ignore]
    fn measure_layout_solve_on_ten_thousand_fluid_cards() {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().masonry().gap(8), |ui| {
            let card = Style::new().col().w(200).expand_w().pad(8).bg(HOST_ROOT_BG);
            let text = Style::new().wrap().expand_w().font(14);
            for _ in 0..10_000 {
                ui.container(card, |ui| {
                    ui.text(text.text_color(HOST_TEXT_COLOR), MEASURED_TEXT_LINE);
                });
            }
        });
        let elements = solver.elements().len() as u64;
        let atlas = DeterministicAtlas;
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let mut solve = |solver: &mut LayoutSolver, view_w, scroll_y| {
            let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
            solver.solve(
                viewport, scroll_y, -1, -1, 0, None, None, &atlas, &mut prims,
            )
        };
        let scrolls = [0, solve(&mut solver, 1000, 0).content_h / 2];
        measure("layout Passes 1..4, 10,000 fluid cards", "element", || {
            for _ in 0..MEASURED_FRAMES {
                solver.forget_solve();
                solve(&mut solver, 1000, 0);
            }
            MEASURED_FRAMES * elements
        });
        let name = "layout place and emit, 10,000 fluid cards, top and middle";
        measure(name, "element", || {
            for frame in 0..MEASURED_FRAMES {
                solve(&mut solver, 1000, scrolls[(frame % 2) as usize]);
            }
            MEASURED_FRAMES * elements
        });
        let name = "layout Passes 2..4, 10,000 fluid cards, 1000 and 999 px";
        measure(name, "element", || {
            for frame in 0..MEASURED_FRAMES {
                solve(&mut solver, 1000 - (frame % 2) as i32, 0);
            }
            MEASURED_FRAMES * elements
        });
    }

    #[test]
    #[ignore]
    fn measure_layout_solve_on_three_thousand_text_lines() {
        measure_text_lines("layout Passes 1..4, 3,000 text lines", false);
    }

    #[test]
    #[ignore]
    fn measure_layout_solve_on_three_thousand_selected_text_lines() {
        measure_text_lines("layout Passes 1..4, 3,000 selected text lines", true);
    }
}
