//! Integer layout solver shared by `.nak` guests and the host shell.
//! Validates the `parent_index < i` tree order and copies the guest frame out of shared memory through `GuestArena`,
//! converts its logical pixels once to the device pixels of its scale, resolves intrinsic and final widths, wraps text,
//! resolves heights, and emits culled `GpuPrimitive` records straight into the frame slot.
#![forbid(unsafe_code)]

use core::fmt::{self, Write};
use core::hint::cold_path;
use core::iter;
use core::mem;
use core::ops::{ControlFlow, Range};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};

use crate::color_field::{ColorMemory, Hsv, find_place, resolve_hsv};
use crate::encoded_images::{EncodedId, EncodedImages, EncodedPicture, MAX_ENCODED_BYTES};
use crate::gpu_primitive::{
    GpuPrimitive, IMAGE_SLOT_NONE, MAX_IMAGE_DEST, PRIM_KIND_BOX, PRIM_KIND_COLOR_FIELD, PRIM_KIND_GLYPH_GRAY,
    PRIM_KIND_IMAGE, PRIM_KIND_SHADOW,
};
use crate::sandbox::{AppendError, ElementCheck, ElementVisitor, ElementsRead, GuestArena};
use crate::scale::{
    calculate_cq_length, calculate_cq_progress, resolve_scale_permille, scale_element, to_device_font_size,
    to_device_px, to_device_size, to_logical_offset, to_logical_size,
};
use crate::scroll::{HORIZONTAL, SCROLL_BITS, ScrollStates, Scrollbar, TargetOutcome, VERTICAL};
use crate::theme::Theme;
pub use anchor::Anchor;
use anchor::find_subtree_end;
use bytemuck::{Pod, Zeroable};
#[cfg(test)]
pub(crate) use deterministic_fonts::DeterministicAtlas;
#[cfg(any(test, fuzzing))]
pub(crate) use deterministic_fonts::DeterministicFonts;
use nak_abi::element::{
    A11Y_DISABLED, A11Y_KNOWN_BITS, A11Y_MODAL, A11Y_PASSWORD, A11Y_READ_ONLY, A11Y_TAKES_POINTER,
    A11Y_TAKES_RIGHT_CLICK, A11Y_TOGGLED, A11Y_TOOLTIP_WHEN_CUT, ALIGN_BASELINE, ALIGN_CENTER, ALIGN_END,
    ALIGN_SIDE_CENTER, ALIGN_SIDE_LEFT, ALIGN_SIDE_MASK, ALIGN_SIDE_RIGHT, ALIGN_SPACE_BETWEEN, ALIGN_START,
    ANCHOR_BLOCK_END, ANCHOR_CENTER_BLOCK, ANCHOR_CENTER_INLINE, ANCHOR_INLINE_END, COLOR_FIELD_ALPHA, COLOR_FIELD_HUE,
    COLOR_FIELD_SQUARE, CONTAINER_COL, CONTAINER_MODE_MASK, CONTAINER_PARAGRAPH, CONTAINER_ROW, CONTAINER_TABLE,
    CONTAINER_WRAP_COLUMNS, CONTAINER_WRAP_GREEDY, CONTAINER_WRAP_MASONRY, CONTAINER_WRAP_STACK, CQ_LERP_FLAGS_SHIFT,
    CQ_LERP_FONT_SIZE, CQ_LERP_GAP, CQ_LERP_HEIGHT, CQ_LERP_LENGTH_FLAGS, CQ_LERP_LINEAR, CQ_LERP_PADDING,
    CQ_LERP_RADIUS, CQ_LERP_SHADOW, CQ_LERP_WIDTH, CROSS_ALIGN_MASK, CROSS_ALIGN_SHIFT, CURSOR_AUTO, DEFAULT_FONT_PX,
    DIR_AUTO, DIR_LEVEL_SIDE_RESERVED_BITS, DIR_MASK, DIR_RTL, DISABLED_ID, EXT_ACTIVE_FIELDS_SHIFT, EXT_ACTIVE_PAINT,
    EXT_BORDER_SIDES_MASK, EXT_BORDER_SIDES_SHIFT, EXT_CQ_LERP, EXT_CQ_TRACK, EXT_CURSOR_MASK, EXT_CURSOR_SHIFT,
    EXT_DRAG_CAPTURE, EXT_HOVER_FIELDS_SHIFT, EXT_HOVER_PAINT, EXT_IMAGE, EXT_KEEPS_SCROLL, EXT_MORE, EXT_MORE_BITS,
    EXT_OFFSET, EXT_OFFSET_X_PERMILLE, EXT_OFFSET_Y_PERMILLE, EXT_PAINT_BG, EXT_PAINT_BLOCK_WORDS,
    EXT_PAINT_BORDER_COLOR, EXT_PAINT_BORDER_WIDTH, EXT_PAINT_RADIUS, EXT_PAINT_SHADOW, EXT_PAINT_TEXT_COLOR,
    EXT_SIZING, EXT_SIZING_H_WEIGHT_SHIFT, EXT_SIZING_W_WEIGHT_SHIFT, EXT_VIRTUAL_LIST, FONT_BOLD, FONT_ELLIPSIS,
    FONT_ITALIC, FONT_MONO, FONT_PX_MASK, FONT_STRIKETHROUGH, FONT_UNDERLINE, HEADING_LEVEL_MASK, HEADING_LEVEL_SHIFT,
    IMAGE_FIT_COVER, IMAGE_FIT_FILL, IMAGE_FIT_MASK, IMAGE_FIT_NONE, IMAGE_FIT_SCALE_DOWN, IMAGE_MODE_BITS,
    IMAGE_PIXELATED, IMAGE_SOURCE_MASK, IMAGE_SOURCE_PATH, IMAGE_SOURCE_SHIFT, IMAGE_TRANSPARENCY_SHIFT,
    LAYER_ALIGN_INSIDE, LAYER_ALIGN_MASK, LAYER_AT_CONTEXT_POINT, LAYER_SIDE_BLOCK_END, LAYER_SIDE_MASK,
    LAYOUT_EXPAND_H, LAYOUT_EXPAND_W, LAYOUT_HEIGHT_PERMILLE, LAYOUT_HOST_SIZED, LAYOUT_HOST_VIRTUAL, LAYOUT_NO_SELECT,
    LAYOUT_OPTIONAL, LAYOUT_SCROLL_X, LAYOUT_SCROLL_Y, LAYOUT_STICK_TO_BOTTOM, LAYOUT_TEXT_WRAP, LAYOUT_WIDTH_PERMILLE,
    LEAF_KIND_MASK, LEAF_KIND_SHIFT, LEAF_PIXELS, LEAF_TEXT_INPUT, MAIN_ALIGN_MASK, MAIN_ALIGN_SHIFT, MAX_CURSOR,
    MAX_EXT_WORDS, MAX_HEADING_LEVEL, MAX_OFFSET_PERMILLE, MAX_OFFSET_PX, MAX_ROLE, MAX_VIEW_PERMILLE, MAX_VIRTUAL_PX,
    PLACEMENT_MASK, PLACEMENT_OVERLAY, PLACEMENT_SHIFT, PLACEMENT_STICKY_X, PLACEMENT_STICKY_Y,
    PLACEMENT_TOP_LAYER_HOVER, ROLE_BUTTON, ROLE_CHECKBOX, ROLE_LINK, ROLE_MENU_ITEM, ROLE_OPTION, ROLE_RADIO,
    ROLE_RADIO_GROUP, ROLE_SLIDER, ROLE_SWITCH, ROLE_TAB, ROLE_TEXT_INPUT, TEXT_INPUT_HEADER_BYTES, UiElement,
    WATCH_MASK, WATCH_SCROLL, WATCH_SHIFT, count_ext_record_words, count_ext_words_before, count_first_mask_words,
    read_color_block, read_label_block, read_link_block, read_mask2, read_slider_block,
};
use nak_abi::frame::{
    DEFAULT_SCALE_PERMILLE, FRAME_HOVER_IDS, FRAME_OUTPUT_ACTIVE_BITS, FrameContext, WATCH_FLAG_VISIBLE, WatchEntry,
    calculate_max_watch_entries, is_in_valid_range,
};
use nak_abi::icon;
use nak_abi::nak_file::{MAX_FRAME_ARENA_BYTES, MAX_TITLE_BYTES, is_forbidden_metadata_char};
use nak_abi::queue::MAX_SQES;
use nak_abi::wire::{MAX_ROUTE_BYTES, MAX_SQE_SEND_BYTES_PER_FRAME};
use nak_ui::{ElementSink, ExtIndex, HostSink, TextPart, TextSink, Ui};
pub use paragraph::ParagraphRefusal;
use paragraph::{PARAGRAPH_BOX, PARAGRAPH_CHILD, PARAGRAPH_FLOW, PARAGRAPH_ROOT, PARAGRAPH_RUN, ParagraphLines};
use scroll::{CLOSES_ALL, OpenScroll};
#[cfg(test)]
pub(crate) use sqe::SqeField;
#[cfg(any(test, fuzzing))]
pub(crate) use sqe::fuzz as sqe_fuzz;
pub use sqe::{SqeEntry, SqeList, SqeRefusal};
pub(crate) use sqe::{capture_panic_lines, capture_sqes};
use sticky::StickyNode;
pub use table::TableRefusal;
use table::{FrameTables, INSIDE_TABLE, TABLE, TABLE_ROW};
pub use top_layer::{GroupStep, OpenLayer, PressDismissals, TooltipTrigger};
use top_layer::{TopLayer, lies_in};

mod anchor;
#[cfg(any(test, fuzzing))]
mod deterministic_fonts;
#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
mod paragraph;
mod scroll;
mod scroll_target;
mod sqe;
mod sticky;
mod table;
mod top_layer;

pub(crate) const OVERLAY: u32 = PLACEMENT_OVERLAY << PLACEMENT_SHIFT;
pub(crate) const STICKY_BITS: u32 = (PLACEMENT_STICKY_Y | PLACEMENT_STICKY_X) << PLACEMENT_SHIFT;
// The two bits that `PLACEMENT_TOP_LAYER` and `PLACEMENT_TOP_LAYER_HOVER` set and no other placement sets together
const TOP_LAYER: u32 = (PLACEMENT_OVERLAY | PLACEMENT_STICKY_X) << PLACEMENT_SHIFT;
const HOVER_LAYER: u32 = PLACEMENT_TOP_LAYER_HOVER << PLACEMENT_SHIFT;
pub(crate) const TEXT_INPUT_LEAF: u32 = LEAF_TEXT_INPUT << LEAF_KIND_SHIFT;
pub(crate) const PIXELS_LEAF: u32 = LEAF_PIXELS << LEAF_KIND_SHIFT;
pub(crate) const MASK_CHAR: char = '\u{2022}';
/// The bits of `font_size` that pick the face of a text, which the glyphs and the metrics of a size are kept by.
pub(crate) const FONT_FACE_BITS: u16 = FONT_BOLD | FONT_ITALIC | FONT_MONO;
const FONT_DECORATION_BITS: u16 = FONT_UNDERLINE | FONT_STRIKETHROUGH;
const ELLIPSIS: &str = "\u{2026}";
const MIN_CHARS_BEFORE_ELLIPSIS: usize = 3;
const LINEAR_SENT_WATCHES: usize = 32;
const BASELINE_CROSS: u32 = ALIGN_BASELINE << CROSS_ALIGN_SHIFT;
// The bits of `layout_flags` this Host does not lay out yet, and the bits of the Host
const UNSUPPORTED_LAYOUT_BITS: u32 = LAYOUT_HEIGHT_PERMILLE | LAYOUT_HOST_VIRTUAL | LAYOUT_HOST_SIZED;
// Bit 28 marks on the working copy an element that a compaction hides, the bit the guest set as `LAYOUT_OPTIONAL` before
// Pass 0 moved it into `CapturedFrame::optionals`
const HOST_HIDDEN: u32 = LAYOUT_OPTIONAL;
const OUT_OF_FLOW: u32 = OVERLAY | HOST_HIDDEN;
const MARK_OPTIONAL: u8 = 1;
const MARK_COMPACTABLE: u8 = 1 << 1;
const MARK_HAS_COMPACTABLE_CHILD: u8 = 1 << 2;
const MARK_COMPACTED: u8 = 1 << 3;
// A node whose compaction in this solve did not free any width, so a later row of the solve keeps it as it is
const MARK_NO_GAIN: u8 = 1 << 4;
// A node of a track or the parent of one, where the marks of an optional element stop, since Pass 2 scales its children
const MARK_CQ_BOUNDARY: u8 = 1 << 5;
// A node the walk of the minimum widths finished in this solve, so another walk of the solve takes it as it is
const MARK_MIN_DONE: u8 = 1 << 6;
// The bits of an optional element whose width does not come from its content, so hiding it does not give the row any width back
const REFUSED_OPTIONAL_BITS: u32 = PLACEMENT_MASK | LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE | LAYOUT_HOST_VIRTUAL;
// The bits of a node whose width a compaction of its children does not change, where the marks of an optional element stop
const COMPACT_BOUNDARY_BITS: u32 =
    LAYOUT_WIDTH_PERMILLE | LAYOUT_EXPAND_W | LAYOUT_SCROLL_X | LAYOUT_HOST_VIRTUAL | LEAF_KIND_MASK | OVERLAY;
const UNSUPPORTED_A11Y_BITS: u16 = !A11Y_KNOWN_BITS;
// The bits of an element that Pass 0 handles out of the loop of the texts, a leaf kind, a scroll, the stick to the bottom,
// a sticky axis, which a top layer sets too, and `LAYOUT_OPTIONAL`
const MARKED_ELEMENT_BITS: u32 = LEAF_KIND_MASK | SCROLL_BITS | LAYOUT_STICK_TO_BOTTOM | STICKY_BITS | LAYOUT_OPTIONAL;
// @SECURITY Every value of the ABI this Host does not implement fails the frame, so a guest built for a newer Host never
// runs here with a part of its layout dropped. The container modes, the leaf kinds, the roles and the heading levels are
// numbered in the order Hosts implement them, so the highest value of each covers what this Host lays out. Every main
// alignment fits the two bits of its field, so the field needs no check. The cross alignment is an ordered field whose
// highest value is the highest of its two bits, so it refuses nothing and Pass 0 reads from the registers of the check
// whether a row of the frame aligns its children on their baselines. The `WATCH` field is the ordered field of the one
// byte of `layout_flags` that had none, so Pass 0 reads the largest watch of a frame the same way, and the bit of a tooltip
// of a cut text is the ordered field of the high byte of `a11y_flags`, so Pass 0 reads whether a frame holds one.
// `dir_level_side` is checked as one ordered byte whose max lets `DIR_RTL` and level 7 through, so
// `check_dir_level_side` rejects them whenever any element sets a direction past `DIR_LTR`, a heading level, or a side
static ELEMENT_CHECK: ElementCheck = ElementCheck::new(
    element_bytes(
        UNSUPPORTED_LAYOUT_BITS,
        0,
        0,
        DIR_LEVEL_SIDE_RESERVED_BITS,
        UNSUPPORTED_A11Y_BITS,
    ),
    element_bytes(
        CONTAINER_MODE_MASK | CROSS_ALIGN_MASK | WATCH_MASK | LEAF_KIND_MASK,
        0,
        u8::MAX,
        DIR_MASK | HEADING_LEVEL_MASK | ALIGN_SIDE_MASK,
        A11Y_TOOLTIP_WHEN_CUT,
    ),
    element_bytes(
        CONTAINER_TABLE | BASELINE_CROSS | WATCH_SCROLL << WATCH_SHIFT | LEAF_PIXELS << LEAF_KIND_SHIFT,
        0,
        MAX_ROLE,
        DIR_AUTO | MAX_HEADING_LEVEL << HEADING_LEVEL_SHIFT | ALIGN_SIDE_CENTER,
        A11Y_TOOLTIP_WHEN_CUT,
    ),
);
const CONTAINER_MODE_BYTE: usize = mem::offset_of!(UiElement, layout_flags);
const WATCH_BYTE: usize = mem::offset_of!(UiElement, layout_flags) + (WATCH_SHIFT / 8) as usize;
const CROSS_ALIGN_BYTE: usize = mem::offset_of!(UiElement, layout_flags) + (CROSS_ALIGN_SHIFT / 8) as usize;
const DIR_LEVEL_SIDE_BYTE: usize = mem::offset_of!(UiElement, dir_level_side);
const TOOLTIP_WHEN_CUT_BYTE: usize =
    mem::offset_of!(UiElement, a11y_flags) + (A11Y_TOOLTIP_WHEN_CUT.trailing_zeros() / 8) as usize;
const MAX_MASONRY_COLS: usize = 16;
pub(crate) const MAX_PERMILLE: u16 = 1000;
const CQ_WIDTH_FLAGS: u8 = CQ_LERP_PADDING | CQ_LERP_GAP | CQ_LERP_FONT_SIZE | CQ_LERP_WIDTH;
const NO_TRACK: u32 = u32::MAX;
const TRACK_NAMES: usize = 1 << u8::BITS;
const LEAVES_TRACK: u32 = 1 << 31;
const EXT_PAINT_BITS: u32 = EXT_SIZING - 1;
const EXT_COMPONENTS: u32 = EXT_HOVER_PAINT
    | EXT_ACTIVE_PAINT
    | EXT_SIZING
    | EXT_CQ_LERP
    | EXT_OFFSET
    | EXT_CQ_TRACK
    | EXT_VIRTUAL_LIST
    | EXT_IMAGE
    | EXT_DRAG_CAPTURE
    | EXT_CURSOR_MASK
    | EXT_BORDER_SIDES_MASK
    | EXT_MORE;
// @SECURITY The snapshot of one frame holds at most `MAX_FRAME_ARENA_BYTES` bytes of text, so a `.nak` that aliases
// 10,000 elements onto one multi-MB string cannot turn Passes 1, 3 and 4 into gigabytes of glyph work.
const MAX_TEXT_BYTES: usize = MAX_FRAME_ARENA_BYTES as usize;
// The bound of every size and position the solver stores. Three of them and the paddings of an element add up inside
// `i32`, and the page of 10,000 dashboard cards is 604,570 px
const MAX_PX: i32 = 1 << 29;
// @SECURITY The shader reads 16 bits per coordinate of a clip, so a solve and a focus ring hold the View inside this range,
// and every clip `intersect` cuts from the View stays inside it without a wrap to the other side of the window
const SHADER_CLIP_RANGE: ClipRect = ClipRect {
    min_x: 0,
    min_y: 0,
    max_x: u16::MAX as i32,
    max_y: u16::MAX as i32,
};
// @SECURITY The primitives of a solve cover at most this many times the area of its View inside their clips, the pad of a
// blur included, and the solve drops every primitive after the one that crosses the budget. So a frame of boxes stacked
// on one spot costs the GPU of a View on screen a bounded time per frame
pub(crate) const MAX_DRAWN_VIEW_AREAS: u64 = 64;
const CARET_WIDTH_PX: u32 = 1;
const COLOR_HANDLE_BORDER_PX: u32 = 2;
const COLOR_HANDLE_BLUR_PX: u32 = 3;
const COLOR_HANDLE_BORDER: u32 = 0xFFFF_FFFF;
const FOCUS_RING_WIDTH_PX: u32 = 2;
const FOCUS_RING_GAP_PX: u32 = 2;
const FOCUSABLE_ROLES: [u8; 10] = [
    ROLE_BUTTON,
    ROLE_LINK,
    ROLE_TEXT_INPUT,
    ROLE_CHECKBOX,
    ROLE_SWITCH,
    ROLE_TAB,
    ROLE_RADIO,
    ROLE_SLIDER,
    ROLE_MENU_ITEM,
    ROLE_OPTION,
];
const PREEDIT_UNDERLINE_PX: u32 = 1;
// The shadow of a picture is black at the alpha of the shadow the shader draws around a box, 0.4
const IMAGE_SHADOW_ALPHA: u32 = 102;
const NO_OWNER: u32 = u32::MAX;
const NO_SIZE_BOUNDS: SizeBounds = SizeBounds {
    min_w: 0,
    max_w: i64::MAX,
    min_h: 0,
    max_h: i64::MAX,
};
const _: () = assert!(
    (MAX_FRAME_ARENA_BYTES as i64) * (i32::MAX as i64) < i64::MAX / 4,
    "the widest text a frame can hold stays far below i64::MAX in 26.6 units"
);
const _: () = assert!(
    (MAX_FRAME_ARENA_BYTES as i64 / size_of::<UiElement>() as i64) * (i32::MAX as i64) < i64::MAX / 4,
    "the stored sizes of all the elements a frame can hold add up far below i64::MAX"
);
const _: () = assert!(
    3 * (MAX_PX as i64) + 4 * (u16::MAX as i64) <= i32::MAX as i64,
    "three stored sizes or positions and four paddings of an element add up inside i32"
);
const _: () = assert!(
    size_of::<LayoutNodeScratch>() == 84,
    "Passes 2 to 4 walk the scratch of an element in 84 bytes"
);
const _: () = assert!(
    size_of::<IntrinsicNode>() == 32,
    "Passes 2 to 4 read the intrinsic node of an element in 32 bytes"
);
const _: () = assert!(
    size_of::<ChildWidthMaxima>() == 8,
    "the two maxima only Pass 1 reads stay out of the intrinsic node"
);
const _: () = assert!(
    size_of::<MinWidthNode>() == 8,
    "a row in deficit reads the two minimum widths of an element in 8 bytes"
);
const _: () = assert!(
    size_of::<ScrollContainer>() == 32,
    "the place loop and every input read the record of a scroll container in 32 bytes"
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

    // @INVARIANT Contraction mapping on `[self.min, self.max]`. When `self` is rooted at a viewport inside `0..=u16::MAX`,
    // `intersect` keeps all coordinates within `0..=u16::MAX` even if `other` has a negative `scroll_y` or an 800,000 px column.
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

    fn grow(self, by: i32) -> Self {
        Self {
            min_x: self.min_x - by,
            min_y: self.min_y - by,
            max_x: self.max_x + by,
            max_y: self.max_y + by,
        }
    }

    fn union(self, other: Self) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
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

    /// The start and the end of the rect on `axis`, 0 for x and 1 for y.
    pub const fn span(self, axis: usize) -> [i32; 2] {
        if axis == HORIZONTAL {
            [self.min_x, self.max_x]
        } else {
            [self.min_y, self.max_y]
        }
    }

    #[inline]
    pub fn width(self) -> u16 {
        u16::try_from(self.max_x.saturating_sub(self.min_x).max(0)).unwrap_or(u16::MAX)
    }

    pub fn height(self) -> u16 {
        u16::try_from(self.max_y.saturating_sub(self.min_y).max(0)).unwrap_or(u16::MAX)
    }

    pub fn pack_min(self) -> u32 {
        GpuPrimitive::pack_xy(self.min_x as u16, self.min_y as u16)
    }

    #[inline]
    pub fn pack_max(self) -> u32 {
        GpuPrimitive::pack_xy(self.max_x as u16, self.max_y as u16)
    }

    /// The box of a node of the solver, whose position and size lie inside `MAX_PX`, so `x + w` and `y + h` stay inside `i32`.
    #[inline]
    const fn from_rect(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            min_x: x,
            min_y: y,
            max_x: if w > 0 { x + w } else { x },
            max_y: if h > 0 { y + h } else { y },
        }
    }

    /// Computes `x + w` and `y + h` in `i64` and clamps every edge into `i32`, for a box placed from a text whose
    /// pen or scroll can pass `i32`.
    #[inline]
    const fn from_rect_i64(x: i64, y: i64, w: i64, h: i64) -> Self {
        Self {
            min_x: clamp_to_i32(x),
            min_y: clamp_to_i32(y),
            max_x: clamp_to_i32(if w > 0 { x + w } else { x }),
            max_y: clamp_to_i32(if h > 0 { y + h } else { y }),
        }
    }

    #[inline]
    const fn contains_rect(self, rect: Self) -> bool {
        rect.min_x >= self.min_x && rect.min_y >= self.min_y && rect.max_x <= self.max_x && rect.max_y <= self.max_y
    }
}

/// The bitmap of one glyph at one subpixel phase in the 1D BDA atlas, placed from the pen on the baseline.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct GlyphBitmap {
    pub bearing_x    : i16,
    pub bearing_y    : i16,
    pub width        : u16,
    pub height       : u16,
    pub atlas_offset : u32,
}

/// A line under or through a line of text, in device pixels from the baseline down to its top.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct LineDecoration {
    pub top: i32,
    pub thickness: i32,
}

/// The advances and the line metrics of one face and font size, in `26.6` fixed point for the advances.
pub trait SizeMetrics {
    fn measure_advance_26_6(&mut self, ch: char) -> i32;
    fn ascent(&self) -> i32;
    fn line_height(&self) -> i32;
    fn underline(&self) -> LineDecoration;
    fn strikethrough(&self) -> LineDecoration;
}

/// The metrics of every font size, which Passes 1 to 3, the hit tests and the pen of Pass 4 measure text with. A
/// measurement rasterizes no glyph.
pub trait FontMetrics {
    type Size: SizeMetrics;
    fn find_size(&mut self, font_size: u16) -> &mut Self::Size;
    fn find_fractional_size(&mut self, font_size: u16, px_26_6: u32) -> &mut Self::Size;
}

/// The glyph bitmaps Pass 4 draws, rasterized into the atlas on first use. A glyph that finds no room in the atlas in
/// this frame gives `None`.
pub trait GlyphBitmaps {
    fn find_glyph(&mut self, ch: char, font_size: u16, subpixel_phase: u8) -> Option<GlyphBitmap>;
    fn largest_ink_area(&self, font_size: u16) -> u64;
}

/// The fonts a solve draws text with, in two halves, so Pass 4 measures a line and rasterizes its glyphs at once.
pub struct Fonts<M, G> {
    pub metrics: M,
    pub glyphs: G,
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
        parent_index: u32,
    },
    UnsupportedLayoutFlags {
        index: usize,
        flags: u32,
    },
    UnsupportedSemantics {
        index: usize,
        role: u8,
        dir_level_side: u8,
        a11y_flags: u16,
    },
    TextSliceOutOfBounds {
        index: usize,
        offset: u32,
        len: u32,
    },
    LinkSliceOutOfBounds {
        index: usize,
        offset: u32,
        len: u32,
    },
    AltSliceOutOfBounds {
        index: usize,
        offset: u32,
        len: u32,
    },
    InvalidUtf8 {
        index: usize,
    },
    InvalidAltUtf8 {
        index: usize,
    },
    TextScratchOverflow,
    InvalidPixels {
        index: usize,
        src_w: u32,
        src_h: u32,
        offset: u32,
        len: u32,
    },
    PixelScratchOverflow,
    EncodedImageOutOfBounds {
        index: usize,
        offset: u32,
        len: u32,
    },
    EncodedImageOverflow,
    InvalidTextInput {
        index: usize,
        reason: TextInputRefusal,
    },
    InvalidElementExt {
        index: usize,
        reason: ExtRefusal,
    },
    InvalidExtTable {
        ext_offset: u32,
        ext_count: u32,
    },
    InvalidFrameOutput,
    ViewportOutsideValidRange {
        axis: usize,
        min: u16,
        end: u16,
        viewport: u16,
    },
    TitleOutOfBounds {
        offset: u32,
        len: u32,
    },
    InvalidTitleUtf8,
    InvalidWatch {
        index: usize,
        reason: IdRefusal,
    },
    InvalidScroll {
        index: usize,
        reason: IdRefusal,
    },
    InvalidTopLayer {
        index: usize,
        reason: IdRefusal,
    },
    InvalidParagraph {
        index: usize,
        reason: ParagraphRefusal,
    },
    InvalidTable {
        index: usize,
        reason: TableRefusal,
    },
    InvalidSqeList {
        sqe_offset: u32,
        sqe_count: u32,
    },
    InvalidSqe {
        index: usize,
        op: u16,
        reason: SqeRefusal,
    },
    SqeBytesOverflow,
}

/// Why Pass 0 refuses the id of a watched element, of a scroll container other than the root or of a top layer.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum IdRefusal {
    Zero,
    Disabled,
    Repeated,
    TooMany,
}

impl fmt::Display for LayoutError {
    #[cold]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::FrameArenaOverlap {
                element_count,
                frame_bytes_used,
            } => write!(
                f,
                "the {element_count} elements reach past the {frame_bytes_used} bytes the frame uses"
            ),
            Self::InvalidRootParent(parent_index) => write!(
                f,
                "the root has the parent {parent_index}, where only u32::MAX marks a root"
            ),
            Self::InvalidParentIdx { index, parent_index } => write!(
                f,
                "element {index} has the parent {parent_index}, at or after its own index"
            ),
            Self::UnsupportedLayoutFlags { index, flags } => write!(
                f,
                "element {index} has the layout flags {flags:#010x}, with a value this Host does not lay out"
            ),
            Self::UnsupportedSemantics {
                index,
                role,
                dir_level_side,
                a11y_flags,
            } => write!(
                f,
                "element {index} has role {role}, direction/level/side {dir_level_side:#04x}, and accessibility flags {a11y_flags:#06x}, with a value this Host does not support"
            ),
            Self::TextSliceOutOfBounds { index, offset, len } => write!(
                f,
                "the {len} bytes of text of element {index} at {offset:#010x} lie outside the readable memory of the guest"
            ),
            Self::LinkSliceOutOfBounds { index, offset, len } => write!(
                f,
                "the {len} bytes of the link target of element {index} at {offset:#010x} lie outside the readable memory of the guest"
            ),
            Self::AltSliceOutOfBounds { index, offset, len } => write!(
                f,
                "the {len} bytes of the alt text of element {index} at {offset:#010x} lie outside the readable memory of the guest"
            ),
            Self::InvalidUtf8 { index } => {
                write!(f, "the text of element {index} is no valid UTF-8")
            }
            Self::InvalidAltUtf8 { index } => {
                write!(f, "the alt text of element {index} is not valid UTF-8")
            }
            Self::TextScratchOverflow => write!(f, "the texts of the frame pass the limit of {MAX_TEXT_BYTES} bytes"),
            Self::InvalidPixels {
                index,
                src_w,
                src_h,
                offset,
                len,
            } => write!(
                f,
                "the {src_w} by {src_h} pixels of element {index}, {len} bytes at {offset:#010x}, have a side of 0, are of another length or lie outside the readable memory of the guest"
            ),
            Self::PixelScratchOverflow => write!(
                f,
                "the pixels of the frame pass the limit of {MAX_FRAME_ARENA_BYTES} bytes"
            ),
            Self::EncodedImageOutOfBounds { index, offset, len } => write!(
                f,
                "the {len} bytes of the encoded picture of element {index} at {offset:#010x} lie outside the readable memory of the guest"
            ),
            Self::EncodedImageOverflow => write!(
                f,
                "the encoded pictures of the frame pass the limit of {MAX_ENCODED_BYTES} bytes"
            ),
            Self::InvalidTextInput { index, reason } => reason.write_text(f, index),
            Self::InvalidElementExt { index, reason } => reason.write_text(f, index),
            Self::InvalidExtTable { ext_offset, ext_count } => write!(
                f,
                "the ext table of {ext_count} words at {ext_offset:#010x} is unaligned, too long or outside the readable memory of the guest"
            ),
            Self::InvalidFrameOutput => write!(f, "the frame sets a reserved output bit"),
            Self::ViewportOutsideValidRange {
                axis,
                min,
                end,
                viewport,
            } => {
                let sizes = if axis == 0 { "widths" } else { "heights" };
                let end = if end == 0 { 1 << 16 } else { u32::from(end) };
                write!(
                    f,
                    "the frame is valid for viewport {sizes} {min}..{end} and was built at {viewport}"
                )
            }
            Self::TitleOutOfBounds { offset, len: 0 } => write!(
                f,
                "the empty title has non-zero offset {offset:#010x} (must be 0 when title_len is 0)"
            ),
            Self::TitleOutOfBounds { offset, len } => write!(
                f,
                "the title of {len} bytes at {offset:#010x} lies outside the readable memory of the guest"
            ),
            Self::InvalidTitleUtf8 => write!(f, "the title is no valid UTF-8 or holds a control character"),
            Self::InvalidWatch { index, reason } => match reason {
                IdRefusal::Zero => write!(f, "element {index} watches its box with the id 0"),
                IdRefusal::Disabled => {
                    write!(f, "element {index} watches its box with DISABLED_ID")
                }
                IdRefusal::Repeated => write!(
                    f,
                    "element {index} watches its box with the id of another watched element"
                ),
                IdRefusal::TooMany => write!(
                    f,
                    "element {index} watches its box past the limit of watched elements, frame_arena_size / 512"
                ),
            },
            Self::InvalidScroll { index, reason } => match reason {
                IdRefusal::Zero => write!(f, "element {index} scrolls with the id 0"),
                IdRefusal::Disabled => write!(f, "element {index} scrolls with DISABLED_ID"),
                IdRefusal::Repeated | IdRefusal::TooMany => {
                    write!(f, "element {index} scrolls with the id of another scroll container")
                }
            },
            Self::InvalidTopLayer { index, reason } => match reason {
                IdRefusal::Zero => write!(f, "element {index} is a top layer with the id 0"),
                IdRefusal::Disabled | IdRefusal::Repeated | IdRefusal::TooMany => {
                    write!(f, "element {index} is a top layer with DISABLED_ID")
                }
            },
            Self::InvalidParagraph { index, reason } => reason.write_text(f, index),
            Self::InvalidTable { index, reason } => reason.write_text(f, index),
            // The four branches are the four rules of `read_sqe_list` and `GuestArena::read_sqes` in their order
            Self::InvalidSqeList { sqe_offset, sqe_count } => {
                if sqe_count == 0 {
                    write!(
                        f,
                        "the request list at {sqe_offset:#010x} has 0 entries, and an empty list has the offset 0"
                    )
                } else if (sqe_offset & 7) != 0 {
                    write!(f, "the request list at {sqe_offset:#010x} is not aligned to 8 bytes")
                } else if sqe_count > MAX_SQES {
                    write!(
                        f,
                        "the request list has {sqe_count} entries, past the limit of {MAX_SQES}"
                    )
                } else if sqe_count == 1 {
                    write!(
                        f,
                        "the request at {sqe_offset:#010x} lies outside the readable memory of the guest"
                    )
                } else {
                    write!(
                        f,
                        "the {sqe_count} requests at {sqe_offset:#010x} lie outside the readable memory of the guest"
                    )
                }
            }
            Self::InvalidSqe { index, op, reason } => reason.write_text(f, index, op),
            Self::SqeBytesOverflow => write!(
                f,
                "the request paths, metadata, and bodies in this frame exceed {MAX_SQE_SEND_BYTES_PER_FRAME} bytes"
            ),
        }
    }
}

impl LayoutError {
    #[cold]
    #[inline(never)]
    fn from_unsupported_element(index: usize, element: &UiElement) -> Self {
        if has_unsupported_semantics(element) {
            return Self::UnsupportedSemantics {
                index,
                role: element.role,
                dir_level_side: element.dir_level_side,
                a11y_flags: element.a11y_flags,
            };
        }
        Self::UnsupportedLayoutFlags {
            index,
            flags: element.layout_flags,
        }
    }

    fn from_pixels_element(index: usize, size_word: u32, offset: u32, len: u32) -> Self {
        Self::InvalidPixels {
            index,
            src_w: size_word & 0xFFFF,
            src_h: size_word >> 16,
            offset,
            len,
        }
    }

    #[cold]
    #[inline(never)]
    fn from_ext_record(ext_words: &[u32], index: usize, element: &UiElement) -> Self {
        Self::InvalidElementExt {
            index,
            reason: find_ext_refusal(ext_words, index, element),
        }
    }
}

/// Why Pass 0 refuses a text input, with the value that broke the rule. `Unnamed` is the cause of a field that passes
/// every rule when the classifier reads it, a guest that rewrote the length of its buffer after the check.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TextInputRefusal {
    SharedId { other: u32 },
    IdZero,
    PasswordWraps,
    Unaligned { address: u32 },
    CapacityZero,
    InRodata { address: u32 },
    OutsideMemory { address: u32, capacity: u32 },
    LengthPastCapacity { len: u32, capacity: u32 },
    Unnamed,
}

impl TextInputRefusal {
    #[cold]
    fn write_text(self, f: &mut fmt::Formatter<'_>, index: usize) -> fmt::Result {
        match self {
            Self::SharedId { other } => {
                write!(f, "text input element {index} has the id of text input element {other}")
            }
            Self::IdZero => write!(
                f,
                "text input element {index} has the id 0, which cannot take the focus"
            ),
            Self::PasswordWraps => write!(
                f,
                "text input element {index} sets A11Y_PASSWORD with LAYOUT_TEXT_WRAP, and a password field holds one line"
            ),
            Self::Unaligned { address } => write!(
                f,
                "the buffer of text input element {index} at {address:#010x} is not aligned to 4 bytes"
            ),
            Self::CapacityZero => write!(f, "text input element {index} has a capacity of 0 bytes"),
            Self::InRodata { address } => write!(
                f,
                "the buffer of text input element {index} at {address:#010x} lies in .rodata, which the guest cannot write"
            ),
            Self::OutsideMemory { address, capacity } => write!(
                f,
                "the buffer of text input element {index} at {address:#010x}, the {TEXT_INPUT_HEADER_BYTES} bytes of its length and a capacity of {capacity} bytes, lies outside .data, .bss and the heap"
            ),
            Self::LengthPastCapacity { len, capacity } => write!(
                f,
                "text input element {index} holds the length {len} at the start of its buffer, past its capacity of {capacity} bytes"
            ),
            Self::Unnamed => write!(f, "text input element {index} fails a check of this Host"),
        }
    }
}

/// Why Pass 0 refuses the ext record of an element, with the value that broke the rule. `Unnamed` is the cause of a
/// record that passes every rule, which a refused record does not reach.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ExtRefusal {
    StartsPastTable { ext_index: u32, words: u32 },
    EndsPastTable { ext_index: u32, words: u32 },
    WithoutBlock { mask: u32 },
    EmptyMask2,
    UnknownMask2(u32),
    Cursor(u32),
    WeightWithoutExpand { is_height: bool, weight: u32 },
    ViewLength { is_height: bool, permille: u32 },
    LengthsWithoutFlag,
    LengthsHighBits(u32),
    LengthsFontSize(u32),
    LengthsSizeZero { is_height: bool },
    TrackBounds { floor: u32, ceil: u32 },
    TrackHighBits(u32),
    VirtualLength { is_below: bool, px: u32 },
    ImageModeBits(u32),
    ImageFit(u32),
    ImageSource(u32),
    ImagePathSize(u32),
    PermilleWithoutOffset { is_y: bool },
    OffsetRange { is_y: bool, is_permille: bool, value: i32 },
    RootOffset,
    KeepsScrollOnRoot,
    KeepsScrollOnOtherElement,
    LinkFlags(u32),
    LabelTargetZero,
    ColorField { part: u32 },
    ImageOnOtherElement,
    VirtualOnRoot,
    VirtualOnOtherContainer,
    VirtualScrolls,
    VirtualOnLeaf,
    VirtualMainAlign,
    VirtualWithText,
    VirtualHeight(u16),
    VirtualExpandH,
    VirtualHeightPermille,
    VirtualViewH(u32),
    VirtualMinMaxH { min_h: u16, max_h: u16 },
    Unnamed,
}

impl ExtRefusal {
    #[cold]
    fn write_text(self, f: &mut fmt::Formatter<'_>, index: usize) -> fmt::Result {
        let axis = |is_y: bool| if is_y { "y" } else { "x" };
        match self {
            Self::StartsPastTable { ext_index, words } => write!(
                f,
                "element {index} has ext_index {ext_index}, past the {words} words of the ext table"
            ),
            Self::EndsPastTable { ext_index, words } => write!(
                f,
                "the ext record of element {index} at ext_index {ext_index} runs past the end of the ext table of {words} words"
            ),
            Self::WithoutBlock { mask } => write!(
                f,
                "the ext record of element {index} has the mask {mask:#010x}, which does not name a paint or a block"
            ),
            Self::EmptyMask2 => write!(f, "the ext record of element {index} sets EXT_MORE with a mask2 of 0"),
            Self::UnknownMask2(mask2) => write!(
                f,
                "the ext record of element {index} has the mask2 {mask2:#010x}, with a bit this Host does not know"
            ),
            Self::Cursor(cursor) => write!(
                f,
                "the ext record of element {index} has the cursor {cursor}, past MAX_CURSOR {MAX_CURSOR}"
            ),
            Self::WeightWithoutExpand { is_height, weight } => {
                let [side, flag] = if is_height {
                    ["height", "LAYOUT_EXPAND_H"]
                } else {
                    ["width", "LAYOUT_EXPAND_W"]
                };
                write!(
                    f,
                    "the sizing block of element {index} has a {side} weight of {weight} without {flag}"
                )
            }
            Self::ViewLength { is_height, permille } => {
                let field = if is_height { "view_h" } else { "view_w" };
                write!(
                    f,
                    "the sizing block of element {index} has {field} {permille}, past {MAX_VIEW_PERMILLE} thousandths of the View"
                )
            }
            Self::LengthsWithoutFlag => write!(
                f,
                "the EXT_CQ_LERP block of element {index} does not set the CQ_LERP flag of a length"
            ),
            Self::LengthsHighBits(word) => write!(
                f,
                "the EXT_CQ_LERP block of element {index} has word 5 {word:#010x}, with a bit above the name of its track"
            ),
            Self::LengthsFontSize(font_px) => write!(
                f,
                "the EXT_CQ_LERP block of element {index} sets CQ_LERP_FONT_SIZE with a font of {font_px} px, outside 1..={FONT_PX_MASK}"
            ),
            Self::LengthsSizeZero { is_height } => {
                let [flag, side] = if is_height {
                    ["CQ_LERP_HEIGHT", "height"]
                } else {
                    ["CQ_LERP_WIDTH", "width"]
                };
                write!(
                    f,
                    "the EXT_CQ_LERP block of element {index} sets {flag} with a {side} of 0"
                )
            }
            Self::TrackBounds { floor, ceil } => write!(
                f,
                "the EXT_CQ_TRACK block of element {index} has the floor {floor} at or above its ceil {ceil}"
            ),
            Self::TrackHighBits(word) => write!(
                f,
                "the EXT_CQ_TRACK block of element {index} has word 1 {word:#010x}, with a bit above the name of its track"
            ),
            Self::VirtualLength { is_below, px } => {
                let field = if is_below { "below_h" } else { "above_h" };
                write!(
                    f,
                    "the EXT_VIRTUAL_LIST block of element {index} has {field} {px}, past MAX_VIRTUAL_PX {MAX_VIRTUAL_PX}"
                )
            }
            Self::ImageModeBits(mode) => write!(
                f,
                "the EXT_IMAGE block of element {index} has word 1 {mode:#010x}, with a reserved bit set"
            ),
            Self::ImageFit(fit) => write!(
                f,
                "the EXT_IMAGE block of element {index} has the fit {fit}, past IMAGE_FIT_NONE"
            ),
            Self::ImageSource(source) => write!(
                f,
                "the EXT_IMAGE block of element {index} has the source {source}, which this Host does not know"
            ),
            Self::ImagePathSize(size_word) => write!(
                f,
                "the EXT_IMAGE block of element {index} reads a path and has the size word {size_word:#010x}, with one side 0 and the other above 0"
            ),
            Self::PermilleWithoutOffset { is_y } => {
                let flag = if is_y {
                    "EXT_OFFSET_Y_PERMILLE"
                } else {
                    "EXT_OFFSET_X_PERMILLE"
                };
                write!(
                    f,
                    "the ext record of element {index} sets {flag} without an EXT_OFFSET block"
                )
            }
            Self::OffsetRange {
                is_y,
                is_permille: true,
                value,
            } => write!(
                f,
                "the EXT_OFFSET block of element {index} has the {} offset {value} thousandths, outside -{MAX_OFFSET_PERMILLE}..={MAX_OFFSET_PERMILLE}",
                axis(is_y)
            ),
            Self::OffsetRange { is_y, value, .. } => write!(
                f,
                "the EXT_OFFSET block of element {index} has the {} offset {value} px, outside -{MAX_OFFSET_PX}..={MAX_OFFSET_PX}",
                axis(is_y)
            ),
            Self::KeepsScrollOnRoot => write!(
                f,
                "the ext record of element {index} sets EXT_KEEPS_SCROLL on the root, whose scroll follows the route"
            ),
            Self::KeepsScrollOnOtherElement => write!(
                f,
                "the ext record of element {index} sets EXT_KEEPS_SCROLL without LAYOUT_SCROLL_X or LAYOUT_SCROLL_Y"
            ),
            Self::RootOffset => write!(
                f,
                "the root holds an EXT_OFFSET block, and the root does not move by an offset"
            ),
            Self::LinkFlags(flags) => write!(
                f,
                "the link block of element {index} has the flags {flags:#06x}, which are reserved"
            ),
            Self::LabelTargetZero => write!(
                f,
                "the label block of element {index} names the id 0, which no control has"
            ),
            Self::ColorField { part } => write!(
                f,
                "element {index} holds an EXT_COLOR_FIELD block with the part {part}, which goes on a LEAF_PIXELS \
                 element without bytes and without an EXT_IMAGE block, with a part up to COLOR_FIELD_ALPHA"
            ),
            Self::ImageOnOtherElement => write!(
                f,
                "element {index} holds an EXT_IMAGE block and is not a LEAF_PIXELS element"
            ),
            Self::VirtualOnRoot => write!(f, "the root holds an EXT_VIRTUAL_LIST block"),
            Self::VirtualOnOtherContainer => {
                write!(f, "element {index} holds an EXT_VIRTUAL_LIST block and is not a column")
            }
            Self::VirtualScrolls => write!(f, "element {index} holds an EXT_VIRTUAL_LIST block and scrolls"),
            Self::VirtualOnLeaf => write!(f, "element {index} holds an EXT_VIRTUAL_LIST block and is a leaf"),
            Self::VirtualMainAlign => write!(
                f,
                "element {index} holds an EXT_VIRTUAL_LIST block with a main alignment other than start"
            ),
            Self::VirtualWithText => write!(f, "element {index} holds an EXT_VIRTUAL_LIST block and has text"),
            Self::VirtualHeight(height) => write!(
                f,
                "element {index} holds an EXT_VIRTUAL_LIST block and sets the height {height}"
            ),
            Self::VirtualExpandH => write!(
                f,
                "element {index} holds an EXT_VIRTUAL_LIST block and sets LAYOUT_EXPAND_H"
            ),
            Self::VirtualHeightPermille => write!(
                f,
                "element {index} holds an EXT_VIRTUAL_LIST block and sets LAYOUT_HEIGHT_PERMILLE"
            ),
            Self::VirtualViewH(permille) => write!(
                f,
                "element {index} holds an EXT_VIRTUAL_LIST block and sets view_h {permille} in its sizing block"
            ),
            Self::VirtualMinMaxH { min_h, max_h } => write!(
                f,
                "element {index} holds an EXT_VIRTUAL_LIST block and sets min_h {min_h} and max_h {max_h} in its sizing block"
            ),
            Self::Unnamed => write!(f, "the ext record of element {index} fails a check of this Host"),
        }
    }
}

// @PERF A solve never zeroes the scratch, which grows only for a frame with more elements than any before it
// @INVARIANT Pass 2 resets the three sums that Pass 3 adds into. Measure writes every size field and place writes
// every position, cursor, line, clip and selection field before the same part reads it, so a part that a solve skips
// leaves what it wrote for the same inputs
// @PERF Every solve walks this table for every element, so its sizes and positions stay `i32` and an element takes
// 84 bytes. A field widened to `i64` brings back the memory traffic, and a clamp added to a hot loop costs two
// compares and two moves per store, which on the 10,000 card dashboard ate the whole gain
// @INVARIANT Every stored size lies between 0 and `MAX_PX`, every cursor between `-2 * MAX_PX` and `MAX_PX`, and every
// position at most one size past the cursor it comes from, so the sums of the hot loops stay inside `i32` with no
// clamp. A cursor, a sum of children and a height gather many values and are cut when they are stored, at `MAX_PX`,
// or at `i32::MAX` for the used width of Pass 1. A sum cut there holds for its sign only, so a reader that needs the
// exact sum adds it again in `i64`
// @PERF `repr(C)` keeps the written order, so the positions, sizes and cursors that place reads for every child share the
// first 64 bytes, and the clip and the two flags follow them
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, Default)]
#[repr(C)]
struct LayoutNodeScratch {
    x                        : i32,
    y                        : i32,
    w                        : i32,
    h                        : i32,
    inner_w                  : i32,
    inner_h                  : i32,
    used_child_h             : i32,
    child_line_h             : i32,
    remaining_free_w         : i32,
    remaining_free_h         : i32,
    remaining_expand_w_count : u32,
    remaining_expand_h_count : u32,
    cursor_x                 : i32,
    cursor_y                 : i32,
    line_max_h               : i32,
    next_line_start          : u32,
    clip_rect                : ClipRect,
    no_select                : bool,
    is_stacked               : bool,
}

/// Resolved output from a 5-Pass Layout solve.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct LayoutSolveResult {
    pub hot_id               : u64,
    pub hot_index            : Option<u32>,
    pub is_hot_pressable     : bool,
    pub emitted_primitives   : usize,
    pub dropped_primitives   : usize,
    pub is_past_pixel_budget : bool,
}

/// A solve with what the scroll target of `ScrollStates` did in it.
#[derive(Debug, Default)]
pub struct TargetSolve {
    pub solved: LayoutSolveResult,
    /// The destinations the target moved its containers to and what of the target waits, for
    /// `ScrollStates::keep_target_outcome`. `None` when the solve did not place the frame, the scroll states did not carry a
    /// target, or a fragment did not find its element.
    pub target: Option<Box<TargetOutcome>>,
}

/// An encoded picture the last solve did not draw whose box meets the grown clip of its parent, with the size it draws at
/// and its distance in device pixels from what the View shows of its parent.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct MarginPicture {
    pub(crate) picture: u32,
    pub(crate) drawn: [u32; 2],
    pub(crate) distance: u64,
}

/// A scroll container of a frame, in the order of the indices, with the id that keys its scroll, as Pass 0 or the host sink
/// wrote it, and the content and the offset of the last solve in device pixels. The content of a frame not solved yet is
/// 0, so an input reads the range of a container from `ScrollStates`.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrollContainer {
    pub index            : u32,
    pub id               : u64,
    pub content          : [i32; 2],
    pub offset           : [i32; 2],
    /// Whether the last solve drew the bar of each axis wide.
    pub active_bars      : [bool; 2],
    pub sticks_to_bottom : bool,
    pub keeps_scroll     : bool,
}

/// A column with an `EXT_VIRTUAL_LIST` block, with the element index of its nearest ancestor that scrolls on y, or 0 when
/// only the root is above it, and the two words of its block in logical pixels. `above_px` and `rows_px` are the device
/// pixels of `above_h` and of the written rows in the last measure.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct VirtualList {
    pub index    : u32,
    pub scroller : u32,
    pub above_h  : u32,
    pub below_h  : u32,
    pub above_px : i32,
    pub rows_px  : i32,
}

/// What the pointer takes in a solve, a bar or else the element it hovers.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PointerHit {
    pub bar: Option<Scrollbar>,
    pub hot_index: Option<usize>,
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

/// The text input with focus as the solver draws it, with the caret and the anchor as byte offsets into its text
/// and its scroll in pixels, which keeps the caret in sight while `follows_caret` holds.
#[rustfmt::skip]
#[derive(Copy, Clone, PartialEq, Eq)]
pub struct FocusedField {
    pub id            : u64,
    pub caret         : usize,
    pub anchor        : usize,
    pub scroll_x      : i32,
    pub scroll_y      : i32,
    pub follows_caret : bool,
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

/// A text input of the last Pass 0, with the length its guest buffer held before Pass 0 dropped the line breaks of a
/// field of one line, its capacity in bytes, and whether it holds many lines. `text_start` and `text_len` name the text
/// the guest wrote, which for a password differs from the frame text of the element.
#[rustfmt::skip]
#[derive(Copy, Clone)]
pub struct TextInput {
    pub id           : u64,
    pub index        : usize,
    pub guest_len    : u32,
    pub capacity     : u32,
    pub is_multiline : bool,
    pub is_masked    : bool,
    pub is_read_only : bool,
    pub text_start   : u32,
    pub text_len     : u32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TargetError {
    Empty,
    TooLong,
    NotUtf8,
}

impl fmt::Display for TargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the target is empty"),
            Self::TooLong => write!(f, "the target exceeds {MAX_ROUTE_BYTES} bytes"),
            Self::NotUtf8 => f.write_str("the target is not valid UTF-8"),
        }
    }
}

// @PERF The snapshot puts every element on one cache line, and with the 64 byte element the fresh solve of the
// dashboard measured 2.8 % and the drag solve 1.3 % faster than with 56 bytes at an 8-byte alignment. The alignment
// sits on this wrapper so `UiElement`, `Style` and the stack frames that hold them keep the alignment of 8
#[repr(C, align(64))]
#[derive(Copy, Clone, Default, Pod, Zeroable)]
pub struct CacheAlignedElement(pub UiElement);

/// One frame as Pass 0 or the host sink wrote it. Its elements and the sizing blocks of its ext table are in the device
/// pixels of its scale, and away from `DEFAULT_SCALE_PERMILLE` `logical_elements` and `logical_ext_words` hold them as
/// the guest wrote them. The elements of `device_px_elements`, in the order the host sink wrote them, keep at every
/// scale the device pixels it wrote, and a frame of a guest has none. While `holds_cq_lengths` is set, the element of
/// each of `cq_nodes` holds the lengths of its last progress and the node holds them at their full size, and
/// `cq_font_px_26_6` holds the `26.6` size of the font of each element that follows a track, or 0. While
/// `awaits_cq_nodes` is set, a record of the frame holds a lengths block and the next Pass 1 collects `cq_nodes`. While
/// `has_cursor_hints` is set, a record of the frame holds a `CURSOR_*` hint. While `has_fit_content` is set, the frame
/// holds a container that scrolls on x and is no row, whose fit children take the fit-content of CSS. `view_sized`
/// lists in index order the elements with a length that follows the View, which a solve writes into the element in
/// device pixels before Pass 1. `inline_kinds` stores `PARAGRAPH_*` flags per element and stays empty when the frame
/// has no paragraphs. `awaits_paragraphs` is set when the host sink emitted a paragraph and cleared once the next solve
/// marks them. `tables` and `awaits_tables` track tables the same way.
#[rustfmt::skip]
#[derive(Default)]
pub struct CapturedFrame {
    elements           : Vec<CacheAlignedElement>,
    logical_elements   : Vec<CacheAlignedElement>,
    scale_permille     : u16,

    snap_text_offsets  : Vec<u32>,
    text_scratch       : String,
    rgba_scratch       : Vec<u8>,
    encoded_pictures   : Vec<EncodedPicture>,
    encoded_leaves     : Vec<EncodedLeaf>,
    path_pictures      : Vec<PathPicture>,
    text_inputs        : Vec<TextInput>,

    ext_words          : Vec<u32>,
    ext_index          : Box<ExtIndex>,
    logical_ext_words  : Vec<u32>,
    device_px_elements : Vec<u32>,

    watched            : Vec<u32>,
    scroll_containers  : Vec<ScrollContainer>,
    scroll_anchors     : Vec<Anchor>,
    virtual_lists      : Vec<VirtualList>,
    stickies           : Vec<StickyNode>,
    top_layers         : Vec<TopLayer>,
    hover_anchors      : Vec<u32>,
    view_sized         : Vec<ViewSized>,

    title              : String,
    frame_bytes_used   : u32,
    output_flags       : u32,
    valid_ranges       : [[u16; 2]; 2],
    redraw_at_us       : u64,
    wake_at_us         : u64,
    requested_focus    : u64,

    aligns_baselines   : bool,
    cq_nodes           : Vec<CqNode>,
    cq_font_px_26_6    : Vec<u32>,
    holds_cq_lengths   : bool,
    awaits_cq_nodes    : bool,

    has_cursor_hints   : bool,
    has_fit_content    : bool,
    has_flow_offsets   : bool,
    has_cut_tooltips   : bool,
    awaits_paragraphs  : bool,
    awaits_tables      : bool,
    links              : Vec<FrameLink>,
    optionals          : Vec<u32>,
    inline_kinds       : Vec<u8>,
    tables             : Box<FrameTables>,
}

impl CapturedFrame {
    pub fn elements(&self) -> &[UiElement] {
        bytemuck::cast_slice(&self.elements)
    }

    /// The elements as the guest or the host sink wrote them, in logical pixels. At the default scale an element that follows
    /// a track holds after a solve the lengths of its last progress, and an element with a length of the View holds that
    /// length in pixels.
    pub fn logical_elements(&self) -> &[UiElement] {
        if self.scale_permille() == DEFAULT_SCALE_PERMILLE {
            self.elements()
        } else {
            bytemuck::cast_slice(&self.logical_elements)
        }
    }

    pub fn scale_permille(&self) -> u16 {
        resolve_scale_permille(self.scale_permille)
    }

    /// Writes the elements again in the device pixels of `scale_permille`, always from their logical values, so a frame
    /// converted many times keeps no rounding of an earlier scale.
    pub fn convert_to_scale(&mut self, scale_permille: u16) {
        let scale_permille = resolve_scale_permille(scale_permille);
        let from = self.scale_permille();
        if scale_permille == from {
            return;
        }
        self.restore_cq_lengths();
        self.clear_view_lengths();
        if from == DEFAULT_SCALE_PERMILLE {
            mem::swap(&mut self.logical_elements, &mut self.elements);
            mem::swap(&mut self.logical_ext_words, &mut self.ext_words);
        }
        if scale_permille == DEFAULT_SCALE_PERMILLE {
            mem::swap(&mut self.logical_elements, &mut self.elements);
            mem::swap(&mut self.logical_ext_words, &mut self.ext_words);
            self.logical_elements.clear();
            self.logical_ext_words.clear();
        } else {
            let Self {
                elements,
                logical_elements,
                ext_words,
                logical_ext_words,
                device_px_elements,
                ..
            } = self;
            ext_words.clone_from(logical_ext_words);
            elements.clear();
            let mut has_sizing = false;
            elements.extend(logical_elements.iter().map(|element| {
                if (element.0.layout_flags & LAYOUT_HOST_SIZED) != 0 {
                    has_sizing = true;
                    write_scaled_sizing_block(logical_ext_words, ext_words, element.0.ext_index, scale_permille);
                }
                CacheAlignedElement(scale_element(&element.0, scale_permille))
            }));
            // @SECURITY The record of one element can start inside the sizing block of another, so a block written here can
            // land on the mask or the `mask2` of another record. Every mask and `mask2` goes back to the word Pass 0
            // checked, so every index a reader takes from a mask is the checked one, and an overlap leaves garbage in data
            // words only, which every reader takes as `u16` halves or clamps. A weight byte it changes reads as 1 to 255
            // and counts only on the axis its element expands on, a weight the guest could write itself
            if has_sizing {
                for element in logical_elements.iter().filter(|element| element.0.ext_index != 0) {
                    let mask_at = element.0.ext_index as usize - 1;
                    let mask = logical_ext_words[mask_at];
                    ext_words[mask_at] = mask;
                    if (mask & EXT_MORE) != 0 {
                        let mask2_at = mask_at + count_first_mask_words(mask);
                        ext_words[mask2_at] = logical_ext_words[mask2_at];
                    }
                }
            }
            // A box in device pixels reads its bounds from a copy of its record, because the host sink can share a
            // record with an element in logical pixels whose bounds the loop above converted. A top layer carries the bit
            // with no record
            for &index in device_px_elements.iter() {
                let mut element = logical_elements[index as usize];
                if (element.0.layout_flags & LAYOUT_HOST_SIZED) != 0 && element.0.ext_index != 0 {
                    let start = element.0.ext_index as usize - 1;
                    let record = &logical_ext_words[start..];
                    let words = count_ext_record_words(record).unwrap_or(record.len());
                    element.0.ext_index = ext_words.len() as u32 + 1;
                    ext_words.extend_from_slice(&record[..words]);
                }
                elements[index as usize] = element;
            }
        }
        self.scale_permille = scale_permille;
    }

    /// Pass 0. Snapshots the frame, validates the DAG order, the axis flags, every slice, every ext record and the ids
    /// of the watched elements, and copies the UTF-8 text, the RGBA pixels, the ext table and the title into Host
    /// memory. `viewport` is the width and the height the Host built the frame at, from the
    /// `FrameContext` the Host kept.
    pub fn capture_and_validate_pass0(
        &mut self,
        arena: &GuestArena,
        viewport: [u16; 2],
        images: &mut EncodedImages,
        sqes: &mut SqeList,
    ) -> Result<(), LayoutError> {
        let mut text_bytes = mem::take(&mut self.text_scratch).into_bytes();
        let result = self.validate_pass0(arena, viewport, images, sqes, &mut text_bytes);
        if result.is_err() {
            cold_path();
            // @INVARIANT A text input names its element by index, so a failed frame keeps no record and a swap moves
            // the records together with their elements
            self.clear();
            images.clear();
            text_bytes.clear();
            // `validate_pass0` moves the text into `text_scratch` as its last step, so a failed frame hands its
            // bytes back here, and once cleared they keep their allocation
            self.text_scratch = String::from_utf8(text_bytes).unwrap_or_default();
        }
        result
    }

    fn has_flow_offset(&self, index: usize) -> bool {
        if !self.has_flow_offsets || index == 0 {
            return false;
        }
        let element = &self.elements()[index];
        (element.layout_flags & (PLACEMENT_MASK | HOST_HIDDEN)) == 0
            && (read_ext_mask(&self.ext_words, element.ext_index) & EXT_OFFSET) != 0
    }

    fn clear(&mut self) {
        self.clear_pass_state();
        self.elements.clear();
        self.snap_text_offsets.clear();
        self.text_scratch.clear();
        self.ext_words.clear();
        self.ext_index.clear();
        self.title.clear();
        self.frame_bytes_used = 0;
        self.output_flags = 0;
        self.valid_ranges = [[0; 2]; 2];
        self.redraw_at_us = 0;
        self.wake_at_us = 0;
        self.requested_focus = 0;
        self.aligns_baselines = false;
        self.has_cursor_hints = false;
        self.has_fit_content = false;
        self.has_flow_offsets = false;
        self.has_cut_tooltips = false;
    }

    fn clear_pass_state(&mut self) {
        self.scale_permille = DEFAULT_SCALE_PERMILLE;
        self.logical_elements.clear();
        self.logical_ext_words.clear();
        self.device_px_elements.clear();
        self.rgba_scratch.clear();
        self.encoded_pictures.clear();
        self.encoded_leaves.clear();
        self.path_pictures.clear();
        self.text_inputs.clear();
        self.watched.clear();
        self.scroll_containers.clear();
        self.scroll_anchors.clear();
        self.virtual_lists.clear();
        self.stickies.clear();
        self.top_layers.clear();
        self.hover_anchors.clear();
        self.view_sized.clear();
        self.cq_nodes.clear();
        self.holds_cq_lengths = false;
        self.awaits_cq_nodes = false;
        self.optionals.clear();
        self.links.clear();
        self.inline_kinds.clear();
        self.awaits_paragraphs = false;
        self.tables.clear();
        self.awaits_tables = false;
    }

    #[cold]
    #[inline(never)]
    fn record_link(&mut self, index: usize, element: &UiElement) {
        let record = &self.ext_words[element.ext_index as usize - 1..];
        let Some([start, len]) = read_link_block(record) else {
            return;
        };
        if !is_host_link(element) {
            return;
        }
        let target = match find_target_len_error(len) {
            Some(invalid) => LinkTarget::Invalid(invalid),
            None => LinkTarget::Valid { start, len },
        };
        self.links.push(FrameLink {
            index: index as u32,
            target,
        });
    }

    fn validate_pass0(
        &mut self,
        arena: &GuestArena,
        viewport: [u16; 2],
        images: &mut EncodedImages,
        sqes: &mut SqeList,
        text_bytes: &mut Vec<u8>,
    ) -> Result<(), LayoutError> {
        // @INVARIANT Pass 0 writes the elements as the guest wrote them, so the frame is at the default scale until a conversion
        self.clear_pass_state();
        let context = arena.read_frame_context();
        validate_frame_output(&context, viewport)?;
        let frame_bytes_used = context.frame_bytes_used;
        self.frame_bytes_used = frame_bytes_used;
        let readable_tail = arena.calculate_readable_tail(frame_bytes_used);
        self.output_flags = context.output_flags;
        self.valid_ranges = read_valid_ranges(&context);
        self.redraw_at_us = context.redraw_at_us;
        self.wake_at_us = context.wake_at_us;

        text_bytes.clear();
        // @SECURITY The ext table is copied once, so a guest sharing the Frame Arena cannot change a record between this check
        // and the paint. A table that is unaligned, too long or outside the readable sections fails the frame
        let has_ext_table = if context.ext_count == 0 {
            self.ext_words.clear();
            context.ext_offset == 0
        } else {
            arena.read_ext_words(
                context.ext_offset,
                context.ext_count,
                readable_tail,
                &mut self.ext_words,
            )
        };
        if !has_ext_table {
            cold_path();
            return Err(LayoutError::InvalidExtTable {
                ext_offset: context.ext_offset,
                ext_count: context.ext_count,
            });
        }
        capture_frame_title(arena, &context, readable_tail, &mut self.title)?;
        capture_sqes(arena, &context, readable_tail, sqes)?;

        let mut visitor = Pass0Visitor {
            ext_words: &self.ext_words,
            snap_text_offsets: &mut self.snap_text_offsets,
            text_bytes: &mut *text_bytes,
            rgba_scratch: &mut self.rgba_scratch,
            encoded_pictures: &mut self.encoded_pictures,
            encoded_leaves: &mut self.encoded_leaves,
            path_pictures: &mut self.path_pictures,
            refused_path_slots: [None; 3],
            path_slots_by_key: HashMap::new(),
            paths_by_hash: HashMap::new(),
            images: &mut *images,
            text_inputs: &mut self.text_inputs,
            scroll_containers: &mut self.scroll_containers,
            stickies: &mut self.stickies,
            top_layers: &mut self.top_layers,
            virtual_lists: &mut self.virtual_lists,
            view_sized: &mut self.view_sized,
            optionals: &mut self.optionals,
            links: &mut self.links,
            readable_tail,
            dropped_text_bytes: 0,
            has_invalid_text: false,
            awaits_cq_nodes: false,
            has_cursor_hints: false,
            has_fit_content: false,
            has_flow_offsets: false,
        };
        let read = arena.read_elements(
            context.element_count,
            frame_bytes_used,
            &ELEMENT_CHECK,
            &mut self.elements,
            &mut visitor,
        );
        let has_invalid_text = visitor.has_invalid_text;
        self.awaits_cq_nodes = visitor.awaits_cq_nodes;
        self.has_cursor_hints = visitor.has_cursor_hints;
        self.has_fit_content = visitor.has_fit_content;
        self.has_flow_offsets = visitor.has_flow_offsets;
        match read {
            ElementsRead::Overlap => {
                cold_path();
                return Err(LayoutError::FrameArenaOverlap {
                    element_count: context.element_count,
                    frame_bytes_used,
                });
            }
            ElementsRead::Failed { index, error } => {
                cold_path();
                return Err(self.order_first_error(index, error));
            }
            ElementsRead::Visited { is_supported, largest } => {
                if !is_supported {
                    cold_path();
                    let elements = self.elements();
                    return Err(
                        (self.find_unsupported_element(0..elements.len(), elements.len())).unwrap_or(
                            LayoutError::UnsupportedLayoutFlags {
                                index: 0,
                                flags: elements[0].layout_flags,
                            },
                        ),
                    );
                }
                let max_dir_level_side = largest[DIR_LEVEL_SIDE_BYTE];
                if max_dir_level_side >= DIR_RTL {
                    self.check_dir_level_side()?;
                }
                if largest[WATCH_BYTE] != 0 {
                    self.collect_watched(calculate_max_watch_entries(arena.frame_arena_size()) as usize)?;
                }
                if !self.scroll_containers.is_empty() {
                    self.validate_scroll_ids()?;
                    let count = self.scroll_containers.len();
                    self.scroll_anchors.resize(count, Anchor::default());
                }
                if !self.virtual_lists.is_empty() {
                    self.assign_list_scrollers();
                }
                if !self.top_layers.is_empty() {
                    self.collect_hover_anchors();
                }
                self.aligns_baselines = u32::from(largest[CROSS_ALIGN_BYTE]) == ALIGN_BASELINE;
                self.has_cut_tooltips = largest[TOOLTIP_WHEN_CUT_BYTE] != 0;
                let max_container_mode = u32::from(largest[CONTAINER_MODE_BYTE]);
                if max_container_mode >= CONTAINER_PARAGRAPH {
                    self.mark_paragraphs()?;
                    if max_container_mode == CONTAINER_TABLE {
                        self.mark_tables()?;
                    }
                }
                // @INVARIANT A side overrides `ALIGN_SPACE_BETWEEN`, so paragraphs must be validated against the
                // alignment the guest actually wrote
                if max_dir_level_side >= ALIGN_SIDE_LEFT {
                    self.resolve_sides();
                }
            }
        }
        images.finish_frame();

        // @INVARIANT The Host finds the text input with focus by its id, so two fields of one frame never share an id
        self.text_inputs.sort_unstable_by_key(|input| input.id);
        if let Some(pair) = self.text_inputs.windows(2).find(|pair| pair[0].id == pair[1].id) {
            cold_path();
            return Err(LayoutError::InvalidTextInput {
                index: pair[0].index.max(pair[1].index),
                reason: TextInputRefusal::SharedId {
                    other: pair[0].index.min(pair[1].index) as u32,
                },
            });
        }
        self.text_inputs.sort_unstable_by_key(|input| input.index);
        // @SECURITY An id that names no element of this frame that takes the focus never reaches the Host focus
        self.requested_focus = if context.requested_focus_id == 0 {
            0
        } else {
            self.find_requested_focus(context.requested_focus_id)
        };
        // @PERF One check over the text of the whole frame. A check per text made Pass 0 of the 10,000 card dashboard 15 % slower
        match String::from_utf8(mem::take(text_bytes)) {
            Ok(text) if !has_invalid_text => {
                self.text_scratch = text;
                Ok(())
            }
            checked => {
                cold_path();
                *text_bytes = checked.map_or_else(|error| error.into_bytes(), String::into_bytes);
                Err(LayoutError::InvalidUtf8 {
                    index: self.find_invalid_text(text_bytes),
                })
            }
        }
    }

    // @PERF Rejects `DIR_RTL` and heading level 7 (which `ELEMENT_CHECK` allows through) outside the Pass 0 hot loop,
    // so a frame with no direction, heading, or side pays only one check on the gathered maximum
    #[cold]
    #[inline(never)]
    fn check_dir_level_side(&self) -> Result<(), LayoutError> {
        let refused = (self.elements().iter()).position(has_unsupported_semantics);
        refused.map_or(Ok(()), |index| {
            Err(LayoutError::from_unsupported_element(index, &self.elements()[index]))
        })
    }

    #[cold]
    #[inline(never)]
    fn resolve_sides(&mut self) {
        for CacheAlignedElement(element) in &mut self.elements {
            resolve_side(element);
        }
    }

    // @PERF Stays cold and out of line, so a frame with no `WATCH` pays one test of the largest watch the check gathered
    // @INVARIANT The error is the first one in element order, as a walk that checked each element against the ones before
    // it would give
    #[cold]
    #[inline(never)]
    fn collect_watched(&mut self, limit: usize) -> Result<(), LayoutError> {
        let elements: &[UiElement] = bytemuck::cast_slice(&self.elements);
        let mut refused = None;
        for (index, element) in elements.iter().enumerate() {
            if (element.layout_flags & WATCH_MASK) == 0 {
                continue;
            }
            refused = match element.id {
                0 => Some((index, IdRefusal::Zero)),
                DISABLED_ID => Some((index, IdRefusal::Disabled)),
                _ if self.watched.len() == limit => Some((index, IdRefusal::TooMany)),
                _ => None,
            };
            if refused.is_some() {
                break;
            }
            self.watched.push(index as u32);
        }
        let watched = &mut self.watched;
        watched.sort_unstable_by_key(|&index| (elements[index as usize].id, index));
        let repeated = (watched.windows(2))
            .filter(|pair| elements[pair[0] as usize].id == elements[pair[1] as usize].id)
            .map(|pair| pair[1] as usize)
            .min();
        watched.sort_unstable();
        let refused = match (repeated, refused) {
            (Some(index), Some((other, _))) if index < other => Some((index, IdRefusal::Repeated)),
            (Some(index), None) => Some((index, IdRefusal::Repeated)),
            (_, refused) => refused,
        };
        match refused {
            Some((index, reason)) => Err(LayoutError::InvalidWatch { index, reason }),
            None => Ok(()),
        }
    }

    fn collect_cq_nodes(&mut self) {
        self.awaits_cq_nodes = false;
        let elements: &[UiElement] = bytemuck::cast_slice(&self.elements);
        for (index, element) in elements.iter().enumerate() {
            if (read_ext_mask(&self.ext_words, element.ext_index) & EXT_CQ_LERP) != 0 {
                self.cq_nodes.push(CqNode::new(index, element.parent_index));
            }
        }
    }

    // @INVARIANT The conversion and Pass 1 start from the lengths at full size, so `logical_elements` never takes the lengths
    // of a progress and a new scale converts what the guest wrote
    fn restore_cq_lengths(&mut self) {
        if !self.holds_cq_lengths {
            return;
        }
        for node in &self.cq_nodes {
            (node.full).write_into(node.flags, &mut self.elements[node.index as usize].0);
        }
        self.holds_cq_lengths = false;
    }

    // @INVARIANT The conversion starts from the lengths the guest wrote, so `logical_elements` never takes a length of the View
    fn clear_view_lengths(&mut self) {
        for sized in &self.view_sized {
            sized.clear_lengths(&mut self.elements[sized.index as usize].0);
        }
    }

    // Returns whether a width or the height of a picture changed, the lengths of the View that Pass 1 reads
    #[cold]
    #[inline(never)]
    fn resolve_view_lengths(&mut self, viewport: [i64; 2]) -> bool {
        let mut shapes_widths = false;
        for sized in &self.view_sized {
            let element = &mut self.elements[sized.index as usize].0;
            let [w, h] = [0, 1].map(|axis| calculate_view_length(viewport[axis], sized.permille[axis]));
            if sized.permille[0] != 0 {
                shapes_widths |= element.width != w;
                element.width = w;
            }
            if sized.permille[1] != 0 {
                shapes_widths |= element.height != h && is_pixels(element.layout_flags);
                element.height = h;
            }
        }
        shapes_widths
    }

    fn find_view_sized(&self, index: usize) -> Option<ViewSized> {
        let at = (self.view_sized)
            .binary_search_by_key(&(index as u32), |sized| sized.index)
            .ok()?;
        Some(self.view_sized[at])
    }

    // The nodes are sorted by their parent and their index after every Pass 1
    fn find_cq_node(&self, index: usize) -> Option<&CqNode> {
        let key = (self.elements()[index].parent_index, index as u32);
        let found = (self.cq_nodes).binary_search_by_key(&key, |node| (node.parent, node.index));
        found.ok().map(|at| &self.cq_nodes[at])
    }

    // @PERF Stays out of line, so the Pass 0 of a frame with no request keeps the body it had before the focus of the keyboard
    #[cold]
    #[inline(never)]
    fn find_requested_focus(&self, id: u64) -> u64 {
        let elements = self.elements();
        (elements.iter())
            .find(|element| element.id == id && is_focusable(element))
            .map_or(0, |element| element.id)
    }

    // The first error of a frame is the one a check of each element against `ELEMENT_CHECK` before its visit would give,
    // and a failed parent comes before the fields of its element
    #[cold]
    #[inline(never)]
    fn order_first_error(&self, index: usize, error: LayoutError) -> LayoutError {
        let is_parent_error = matches!(
            error,
            LayoutError::InvalidRootParent(_) | LayoutError::InvalidParentIdx { .. }
        );
        let end = if is_parent_error { index } else { index + 1 };
        self.find_unsupported_element(0..end, index).unwrap_or(error)
    }

    #[cold]
    #[inline(never)]
    fn find_unsupported_element(&self, range: Range<usize>, visited_end: usize) -> Option<LayoutError> {
        range.into_iter().find_map(|index| {
            let written = self.restore_guest_element(index, index < visited_end);
            (!ELEMENT_CHECK.passes(&written) || has_unsupported_semantics(&written))
                .then(|| LayoutError::from_unsupported_element(index, &written))
        })
    }

    // Pass 0 sets `LAYOUT_HOST_SIZED` on a picture, on a top layer and on an element whose record holds a sizing block and
    // `LAYOUT_HOST_VIRTUAL` on one whose record holds a virtual block, and fails a guest that wrote either bit there, so on
    // such an element the bit is the Host's. A picture and a top layer whose record holds neither a sizing nor an image
    // block get the bit only in their visit, so on one whose visit failed the bit is the guest's
    fn restore_guest_element(&self, index: usize, is_visited: bool) -> UiElement {
        let element = &self.elements()[index];
        let mask = if element.ext_index == 0 {
            0
        } else {
            read_valid_ext_record(&self.ext_words, element.ext_index as usize, element.layout_flags)
                .map_or(0, |record| record.mask)
        };
        let mut written = *element;
        if (mask & (EXT_SIZING | EXT_IMAGE)) != 0
            || (is_visited
                && ((element.layout_flags & LEAF_KIND_MASK) == PIXELS_LEAF || is_top_layer(element.layout_flags)))
        {
            written.layout_flags &= !LAYOUT_HOST_SIZED;
        }
        if (mask & EXT_VIRTUAL_LIST) != 0 {
            written.layout_flags &= !LAYOUT_HOST_VIRTUAL;
        }
        if self.is_optional(index) {
            written.layout_flags |= LAYOUT_OPTIONAL;
        }
        written
    }

    // `optionals` holds the indices in the order of the frame
    fn is_optional(&self, index: usize) -> bool {
        self.optionals.binary_search(&(index as u32)).is_ok()
    }

    // The offset of a picture points into the pixels, so a picture stays out of the walk
    #[cold]
    #[inline(never)]
    fn find_invalid_text(&self, text_bytes: &[u8]) -> usize {
        let is_invalid = |(element, &start): (&UiElement, &u32)| {
            let range = start as usize..start as usize + element.text_len as usize;
            (element.layout_flags & LEAF_KIND_MASK) != PIXELS_LEAF && str::from_utf8(&text_bytes[range]).is_err()
        };
        let mut texts = self.elements().iter().zip(&self.snap_text_offsets);
        texts.position(is_invalid).unwrap_or_default()
    }

    fn logical_ext_words(&self) -> &[u32] {
        if self.scale_permille() == DEFAULT_SCALE_PERMILLE {
            &self.ext_words
        } else {
            &self.logical_ext_words
        }
    }

    fn calculate_block_scale(&self, index: usize) -> u16 {
        if self.device_px_elements.binary_search(&(index as u32)).is_ok() {
            DEFAULT_SCALE_PERMILLE
        } else {
            self.scale_permille()
        }
    }

    // @SECURITY The words of an image block come from the table Pass 0 checked, which the conversion to a scale never
    // writes, so the size that keys the GPU image of a picture is the one its pixels were checked against. A picture
    // without a record reads the size word 0 of an encoded picture
    fn read_image_block(&self, index: usize) -> [u32; 2] {
        let ext_words = self.logical_ext_words();
        let ext_index = self.logical_elements()[index].ext_index;
        find_layout_block(ext_words, ext_index, EXT_IMAGE)
            .map_or([0; 2], |block| [ext_words[block], ext_words[block + 1]])
    }

    fn read_image_size(&self, index: usize) -> ImageSize {
        let [size_word, mode] = self.read_image_block(index);
        self.build_image_size(index, size_word, mode)
    }

    // A picture of the host sink does not have a header, so its size word stays 0
    fn build_image_size(&self, index: usize, size_word: u32, mode: u32) -> ImageSize {
        let size_word = if is_raw_pixels(size_word, mode) {
            size_word
        } else {
            let at = self.snap_text_offsets[index] as usize;
            match self.encoded_pictures.get(at) {
                Some(picture) if picture.size_word != 0 => picture.size_word,
                Some(picture) if picture.is_pending_path() => size_word,
                _ => 0,
            }
        };
        ImageSize::new(size_word, self.calculate_block_scale(index))
    }

    #[cold]
    #[inline(never)]
    fn measure_image_content_w(&self, index: usize) -> i64 {
        let element = &self.elements()[index];
        let size = self.read_image_size(index);
        let pad_v = i64::from(element.padding[0]) + i64::from(element.padding[2]);
        let h = match element.height {
            0 => size.natural[1] + pad_v,
            height => height.into(),
        };
        let h = read_size_bounds(&self.ext_words, element).cut_height(h);
        size.calculate_side((h - pad_v).max(0), 1)
    }

    fn find_text_size<'m, M: FontMetrics>(&self, index: usize, metrics: &'m mut M) -> &'m mut M::Size {
        let font_size = resolve_font_size(self.elements()[index].font_size);
        let px_26_6 = if self.holds_cq_lengths {
            self.cq_font_px_26_6[index]
        } else {
            0
        };
        if px_26_6.is_multiple_of(64) {
            metrics.find_size(font_size)
        } else {
            metrics.find_fractional_size(font_size, px_26_6)
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct HeaderOutput {
    pub wake_at_us: u64,
    pub redraw_at_us: u64,
    pub output_flags: u32,
    /// Focus target requested by the guest in `FrameContext`, validated against elements on the next solved frame.
    pub requested_focus_id: u64,
}

/// Validates a frame's `FrameContext`, arena bounds, title, and `Sqe` slice without running element Pass 0, returning the
/// header outputs applied by a hidden or held frame while leaving `LayoutSolver` holding the last visible frame.
pub fn capture_header_output(
    arena: &GuestArena,
    viewport: [u16; 2],
    title: &mut String,
    sqes: &mut SqeList,
) -> Result<HeaderOutput, LayoutError> {
    let context = arena.read_frame_context();
    validate_frame_output(&context, viewport)?;
    if !arena.frame_fits(context.element_count, context.frame_bytes_used) {
        return Err(LayoutError::FrameArenaOverlap {
            element_count: context.element_count,
            frame_bytes_used: context.frame_bytes_used,
        });
    }
    let readable_tail = arena.calculate_readable_tail(context.frame_bytes_used);
    capture_frame_title(arena, &context, readable_tail, title)?;
    capture_sqes(arena, &context, readable_tail, sqes)?;
    Ok(HeaderOutput {
        wake_at_us: context.wake_at_us,
        redraw_at_us: context.redraw_at_us,
        output_flags: context.output_flags,
        requested_focus_id: context.requested_focus_id,
    })
}

/// Host-side 5-Pass Clay-style Layout Solver.
#[rustfmt::skip]
#[derive(Default)]
pub struct LayoutSolver {
    frame               : CapturedFrame,
    scratch             : Vec<LayoutNodeScratch>,
    solved_node_count   : usize,
    scale_permille      : u16,

    intrinsic           : Vec<IntrinsicNode>,
    child_width_maxima  : Vec<ChildWidthMaxima>,
    min_widths          : Vec<MinWidthNode>,
    baselines           : Vec<i32>,
    owners              : Vec<u32>,
    expand_h_indices    : Vec<u32>,
    measure_key         : Option<[i64; 2]>,

    place_key           : Option<PlaceKey>,
    visible_indices     : Vec<u32>,
    paint_order         : Vec<u32>,
    sticky_walk_indices : Vec<u32>,
    open_scrolls        : Vec<OpenScroll>,
    layer_view          : [i32; 2],

    hover_chain         : Vec<u32>,
    is_hot_pressable    : bool,
    shown_tooltip       : Option<TooltipTrigger>,
    context_menu_point  : Option<[i32; 2]>,
    shown_anchor        : Option<u32>,
    shown_layer_count   : u32,

    solved_field        : Option<SolvedField>,
    field_lines         : Vec<Range<usize>>,
    solved_caret        : Option<ClipRect>,
    preedit             : String,
    composed            : Option<ComposedField>,
    color_memory        : Vec<ColorMemory>,

    image_placements    : Vec<ImagePlacement>,
    encoded_draws       : Vec<[u32; 2]>,
    margin_pictures     : Vec<MarginPicture>,
    wanted_path_slots   : Vec<MarginPicture>,
    kept_path_slots     : Vec<u32>,
    margin_clips        : Vec<MarginClip>,
    margin_walk         : Vec<u32>,
    margin_solve        : u64,

    // @PERF Cold code alone reads the state of a compaction, and its 152 bytes inside the solver made the Passes 2..4 of the
    // dashboard 12 % slower in some processes and not in others
    compact             : Box<CompactState>,
    cq_walk             : Box<CqWalk>,
    paragraphs          : Box<ParagraphLines>,
    /// The palette of a frame the Host writes, and the focus ring and the selection fill of every frame.
    theme               : &'static Theme,

    #[cfg(test)]
    margin_clip_count   : usize,
}

impl LayoutSolver {
    pub fn new() -> Self {
        Self::default()
    }

    /// The elements of the frame as the guest wrote them, in logical pixels. At the default scale an element that follows a
    /// track holds after a solve the lengths of its last progress, an element with a length of the View holds that length in
    /// pixels, and `restore_written_element` gives both as written.
    pub fn elements(&self) -> &[UiElement] {
        self.frame.logical_elements()
    }

    pub fn theme(&self) -> &'static Theme {
        self.theme
    }

    pub fn set_theme(&mut self, theme: &'static Theme) {
        self.theme = theme;
    }

    /// The scale the next `solve` lays the frame out at.
    pub fn scale_permille(&self) -> u16 {
        resolve_scale_permille(self.scale_permille)
    }

    pub fn output_flags(&self) -> u32 {
        self.frame.output_flags
    }

    /// The widths and the heights at which the frame stays valid, each `[min, end]` as the guest wrote them.
    pub fn valid_ranges(&self) -> [[u16; 2]; 2] {
        self.frame.valid_ranges
    }

    /// Whether `viewport` lies in the ranges of the frame, so the frame needs no `render()` at that size.
    pub fn is_viewport_valid(&self, viewport: [u16; 2]) -> bool {
        let [[w_min, w_end], [h_min, h_end]] = self.frame.valid_ranges;
        is_in_valid_range(viewport[0], w_min, w_end) && is_in_valid_range(viewport[1], h_min, h_end)
    }

    pub fn redraw_at_us(&self) -> u64 {
        self.frame.redraw_at_us
    }

    pub fn wake_at_us(&self) -> u64 {
        self.frame.wake_at_us
    }

    pub fn requested_focus(&self) -> u64 {
        self.frame.requested_focus
    }

    pub fn frame_bytes_used(&self) -> u32 {
        self.frame.frame_bytes_used
    }

    pub fn title(&self) -> &str {
        &self.frame.title
    }

    pub fn has_watches(&self) -> bool {
        !self.frame.watched.is_empty()
    }

    pub fn find_text_input(&self, id: u64) -> Option<TextInput> {
        self.frame.text_inputs.iter().copied().find(|input| input.id == id)
    }

    /// The text the guest wrote, which for a password differs from its frame text of bullets.
    pub fn field_text(&self, input: &TextInput) -> &str {
        let start = input.text_start as usize;
        &self.frame.text_scratch[start..start + input.text_len as usize]
    }

    /// The elements the keyboard focus moves over, the subtree of the last element with `A11Y_MODAL` when one is open
    /// and the whole frame otherwise.
    pub fn calculate_focus_scope(&self) -> Range<usize> {
        self.calculate_focus_scope_outside(&self.collect_hidden_spans())
    }

    /// The element `Tab` or `Shift+Tab` moves the focus to from `focused_id`, inside the focus scope and with one stop
    /// for each id, one stop per `ROLE_RADIO_GROUP`, the first or the last one when `focused_id` is 0 or outside the
    /// scope, and `None` when the scope does not contain any.
    pub fn find_next_focus(&self, focused_id: u64, is_backward: bool) -> Option<u64> {
        self.find_next_focus_from(focused_id, None, is_backward)
    }

    /// As `find_next_focus`, but when `focused_id` is not a stop and `start_index` lies inside the focus scope, `Tab`
    /// moves to the first stop at or after `start_index` and `Shift+Tab` to the last stop before it, as from the
    /// sequential focus navigation starting point of HTML, wrapping to the first or the last stop when none is there.
    pub fn find_next_focus_from(&self, focused_id: u64, start_index: Option<usize>, is_backward: bool) -> Option<u64> {
        let scope = self.calculate_focus_scope();
        let start_index = start_index.filter(|start| scope.contains(start));
        let focusables = self.collect_focusables();
        let mut group_stops: HashMap<usize, (u8, u64)> = HashMap::new();
        for stop in &focusables {
            let Some(group) = stop.radio_group else {
                continue;
            };
            let priority = if focused_id != 0 && stop.id == focused_id {
                3
            } else if stop.is_toggled {
                2
            } else {
                1
            };
            match group_stops.get_mut(&group) {
                None => {
                    group_stops.insert(group, (priority, stop.id));
                }
                Some(entry) if priority > entry.0 || (priority == 1 && entry.0 == 1 && is_backward) => {
                    *entry = (priority, stop.id);
                }
                Some(_) => {}
            }
        }
        let stops: Vec<(u64, usize)> = focusables
            .into_iter()
            .filter(|stop| {
                stop.radio_group
                    .is_none_or(|group| group_stops.get(&group).is_some_and(|&(_, stop_id)| stop_id == stop.id))
            })
            .map(|stop| (stop.id, stop.index))
            .collect();
        let count = stops.len();
        let position = stops.iter().position(|&(id, _)| id == focused_id);
        let after_start = |start: usize| stops.iter().position(|&(_, index)| index >= start);
        let before_start = |start: usize| stops.iter().rposition(|&(_, index)| index < start);
        let next = match (position, is_backward) {
            (None, false) => start_index.and_then(after_start).unwrap_or(0),
            (None, true) => match start_index.and_then(before_start) {
                Some(next) => next,
                None => count.checked_sub(1)?,
            },
            (Some(position), false) => (position + 1) % count,
            (Some(position), true) => (position + count - 1) % count,
        };
        stops.get(next).map(|&(id, _)| id)
    }

    /// The index of the first element `id` inside the focus scope that takes the focus, outside the top layers the last
    /// solve hid.
    pub fn find_focusable_index(&self, id: u64) -> Option<usize> {
        let hidden = self.collect_hidden_spans();
        self.find_focusable_index_in(self.calculate_focus_scope_outside(&hidden), &hidden, id)
    }

    /// The role of the first focusable element `id` inside the focus scope.
    pub fn find_focusable_role(&self, id: u64) -> Option<u8> {
        self.find_focusable_index(id)
            .map(|index| self.frame.elements()[index].role)
    }

    /// The next or previous focusable `ROLE_RADIO` inside the same `ROLE_RADIO_GROUP` as `focused_id`, with whether it
    /// already carries `A11Y_TOGGLED`, wrapping at both ends, or `None` when `focused_id` is not a focusable radio
    /// inside a radio group in the focus scope.
    pub fn find_radio_group_step(&self, focused_id: u64, is_backward: bool) -> Option<(u64, bool)> {
        let focusables = self.collect_focusables();
        let group = focusables.iter().find(|stop| stop.id == focused_id)?.radio_group?;
        let radios: Vec<(u64, bool)> = focusables
            .into_iter()
            .filter(|stop| stop.radio_group == Some(group))
            .map(|stop| (stop.id, stop.is_toggled))
            .collect();
        let position = radios.iter().position(|&(id, _)| id == focused_id)?;
        let count = radios.len();
        let next = if is_backward {
            (position + count - 1) % count
        } else {
            (position + 1) % count
        };
        radios.get(next).copied()
    }

    fn collect_focusables(&self) -> Vec<FocusableStop> {
        let elements = self.frame.elements();
        let hidden = self.collect_hidden_spans();
        let scope = self.calculate_focus_scope_outside(&hidden);
        let mut seen = HashSet::new();
        let mut stops = Vec::new();
        for index in scope.clone() {
            let element = &elements[index];
            if !is_focusable(element) || lies_in(&hidden, index) || !seen.insert(element.id) {
                continue;
            }
            let radio_group =
                is_radio(element).then(|| find_nearest_ancestor_role(elements, scope.start, index, ROLE_RADIO_GROUP));
            stops.push(FocusableStop {
                id: element.id,
                index,
                radio_group: radio_group.flatten(),
                is_toggled: (element.a11y_flags & A11Y_TOGGLED) != 0,
            });
        }
        stops
    }

    /// Visits the focus rings around element `index` from the last solve, drawn outside its box with a gap and matching
    /// corner radius. An inline run or group emits one ring per visible line around its painted box and inline contents.
    /// Unsolved or fully clipped elements emit none.
    pub fn for_each_focus_ring(&self, index: usize, view_rect: ClipRect, on_ring: &mut dyn FnMut(GpuPrimitive)) {
        if index >= self.solved_node_count {
            return;
        }
        let corner_radius = self.frame.elements()[index].corner_radius;
        if self.frame.has_inline_kind(index, PARAGRAPH_RUN) {
            self.for_each_fragment_box(index, view_rect, 0, &mut |shown| {
                let rect = self.measure_line_contents(index, &shown);
                if let Some(ring) = self.build_focus_ring(rect, rect.intersect(shown.clip), corner_radius, view_rect) {
                    on_ring(ring);
                }
                ControlFlow::Continue(())
            });
            return;
        }
        let LayoutNodeScratch {
            x, y, w, h, clip_rect, ..
        } = self.scratch[index];
        if let Some(ring) = self.build_focus_ring(ClipRect::from_rect(x, y, w, h), clip_rect, corner_radius, view_rect)
        {
            on_ring(ring);
        }
    }

    /// Returns whether an entry runs the guest against `sent`, the entries of its last `render()`.
    pub fn build_watch_entries(&self, sent: &[WatchEntry], out: &mut Vec<WatchEntry>) -> bool {
        out.clear();
        let Some(placed) = self.place_key else {
            return false;
        };
        let mut by_id = Vec::new();
        if sent.len() > LINEAR_SENT_WATCHES {
            by_id.extend(sent.iter().enumerate().map(|(at, last)| (last.id, at)));
            by_id.sort_unstable();
        }
        let mut wakes = false;
        for &index in &self.frame.watched {
            let entry = self.build_watch_entry(index as usize, placed);
            let last = if by_id.is_empty() {
                sent.iter().find(|last| last.id == entry.id)
            } else {
                let at = by_id.binary_search_by_key(&entry.id, |&(id, _)| id).ok();
                at.map(|at| &sent[by_id[at].1])
            };
            wakes |= self.is_waking_change(index as usize, &entry, last);
            out.push(entry);
        }
        wakes
    }

    /// The entry of the first virtual list of the last placement while its view nears the rows the frame did not write,
    /// which moves the rows of a page of the Host. The sink of the Host does not record watched elements.
    #[cold]
    #[inline(never)]
    pub fn find_list_entry(&self) -> Option<WatchEntry> {
        let placed = self.place_key?;
        let index = self.frame.virtual_lists.first()?.index as usize;
        let is_solved = index < self.solved_node_count;
        (is_solved && self.is_near_unwritten_rows(index))
            .then(|| self.build_list_watch_entry(index, &self.frame.elements()[index], placed))
    }

    /// The composition of the IME for the text input with focus, drawn by the next `solve` and gone after it.
    pub fn set_preedit(&mut self, preedit: &str) {
        self.preedit.replace_range(.., preedit);
    }

    pub fn set_color_memory(&mut self, memory: &[ColorMemory]) {
        self.color_memory.clear();
        self.color_memory.extend_from_slice(memory);
    }

    /// The scale the next `solve` converts the frame to before it lays it out.
    pub fn set_scale(&mut self, scale_permille: u16) {
        self.scale_permille = scale_permille;
    }

    #[inline]
    pub fn element_text(&self, i: usize) -> &str {
        if let Some(composed) = &self.composed
            && composed.index == i
        {
            return &composed.text;
        }
        self.frame_text(i)
    }

    /// The text Pass 0 copied for the element `i`, without an IME preedit composed into it. A text input with `A11Y_PASSWORD`
    /// holds one `MASK_CHAR` for each character here, and `field_text` gives what its guest wrote.
    pub fn frame_text(&self, i: usize) -> &str {
        let element = &self.frame.elements()[i];
        if element.text_len == 0 || is_pixels(element.layout_flags) {
            return "";
        }
        let start = self.frame.snap_text_offsets[i] as usize;
        &self.frame.text_scratch[start..start + (element.text_len as usize)]
    }

    /// Whether the last solve hid an element with the id `id` in a compaction.
    pub fn is_hidden_id(&self, id: u64) -> bool {
        let elements = self.frame.elements();
        (self.compact.hidden.iter()).any(|&index| elements[index as usize].id == id)
    }

    /// The element `index` as the guest or the host sink wrote it, in logical pixels, with the lengths that follow a track
    /// at their full size and 0 in a length that follows the View.
    pub fn restore_written_element(&self, index: usize) -> UiElement {
        let mut element = self.elements()[index];
        element.layout_flags &= !HOST_HIDDEN;
        element.layout_flags &= !self.frame.added_paragraph_flags(index);
        if self.frame.has_table_kind(index, TABLE) {
            element.layout_flags |= CONTAINER_TABLE;
        }
        if self.frame.is_optional(index) {
            element.layout_flags |= LAYOUT_OPTIONAL;
        }
        if self.frame.scale_permille() != DEFAULT_SCALE_PERMILLE {
            return element;
        }
        if self.frame.holds_cq_lengths
            && let Some(node) = self.frame.find_cq_node(index)
        {
            node.full.write_into(node.flags, &mut element);
        }
        if let Some(sized) = self.frame.find_view_sized(index) {
            sized.clear_lengths(&mut element);
        }
        element
    }

    /// The progress in 16.16 of the track that the last solve gave the lengths of the element `index`.
    pub fn find_cq_progress(&self, index: usize) -> Option<u32> {
        if !self.frame.holds_cq_lengths {
            return None;
        }
        self.frame.find_cq_node(index).map(|node| node.progress)
    }

    pub fn clear(&mut self) {
        self.compact.clear();
        self.frame.clear();
        self.clear_solve();
    }

    pub fn begin_host_frame<'p>(&mut self, hot_id: u64) -> Ui<'p, &mut LayoutSolver> {
        let hot_id = if hot_id == DISABLED_ID { 0 } else { hot_id };
        let mut hover_ids = [0; FRAME_HOVER_IDS];
        hover_ids[0] = hot_id;
        let frame = FrameContext {
            hover_ids,
            ..FrameContext::default()
        };
        self.begin_frame(&frame)
    }

    pub fn begin_host_page_frame<'p>(&mut self, focused_id: u64) -> Ui<'p, &mut LayoutSolver> {
        let frame = FrameContext {
            focused_id,
            ..FrameContext::default()
        };
        self.begin_frame(&frame)
    }

    pub fn swap_frame(&mut self, frame: &mut CapturedFrame) {
        self.clear_solve();
        mem::swap(&mut self.frame, frame);
    }

    /// Leaves the frame unsolved, so the next `solve` runs every part again and no reader finds the nodes, the visible
    /// elements, the field or the caret of the solve before.
    pub(crate) fn clear_solve(&mut self) {
        if self.compact.is_dirty() {
            self.restore_compacted();
        }
        self.solved_node_count = 0;
        self.shown_anchor = None;
        self.intrinsic.clear();
        self.measure_key = None;
        self.place_key = None;
        self.visible_indices.clear();
        self.paint_order.clear();
        self.composed = None;
        self.image_placements.clear();
        self.encoded_draws.clear();
        self.margin_pictures.clear();
        self.wanted_path_slots.clear();
        self.kept_path_slots.clear();
        self.paragraphs.clear();
        // @INVARIANT The lines of a field cut the text of the frame they were solved in, so a frame left unsolved
        // drops the solved field and its caret
        self.solved_field = None;
        self.solved_caret = None;
    }

    /// Lays out the validated snapshot and writes its visible `GpuPrimitive`s into `out_primitives` until it is full,
    /// with zero heap allocations once `scratch` is warm. A part runs only when its inputs changed since it last ran.
    /// Pass 1 runs for a new frame, when a preedit is composed now or was in the last solve, and for another size of
    /// the View that changes a width that follows the View, `measure_widths` and `measure_heights` for another size
    /// of the View, and `place_elements` for another rect or clamped scroll, so a solve that moves the pointer, the
    /// selection or the caret hit tests and emits over the visible elements. The text input named by `focused_field`
    /// gets its caret, its selection and a scroll that keeps the caret inside the field while `follows_caret` holds. A
    /// picture leaves a primitive that draws its box with no pixels, which `place_images` points at the GPU image
    /// of its pixels.
    pub fn solve(
        &mut self,
        view_rect: ClipRect,
        scrolls: &ScrollStates,
        pointer_x: i32,
        pointer_y: i32,
        pressed_id: u64,
        selection: Option<TextSelection>,
        focused_field: Option<FocusedField>,
        fonts: &mut Fonts<impl FontMetrics, impl GlyphBitmaps>,
        out_primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        self.solve_with_target(
            view_rect,
            scrolls,
            pointer_x,
            pointer_y,
            pressed_id,
            selection,
            focused_field,
            fonts,
            out_primitives,
        )
        .solved
    }

    /// Runs `solve` and hands back what the scroll target of `scrolls` did in it.
    pub fn solve_with_target(
        &mut self,
        view_rect: ClipRect,
        scrolls: &ScrollStates,
        pointer_x: i32,
        pointer_y: i32,
        pressed_id: u64,
        selection: Option<TextSelection>,
        focused_field: Option<FocusedField>,
        fonts: &mut Fonts<impl FontMetrics, impl GlyphBitmaps>,
        out_primitives: &mut [GpuPrimitive],
    ) -> TargetSolve {
        let view_rect = SHADER_CLIP_RANGE.intersect(view_rect);
        let n = self.frame.elements.len();
        self.solved_field = None;
        self.field_lines.clear();
        self.solved_caret = None;
        self.is_hot_pressable = false;
        let was_composed = self.composed.take().is_some();
        self.image_placements.clear();
        self.encoded_draws.clear();
        self.margin_pictures.clear();
        self.wanted_path_slots.clear();
        self.kept_path_slots.clear();
        (self.encoded_draws).resize(self.frame.encoded_pictures.len(), [0; 2]);
        let preedit = mem::take(&mut self.preedit);
        if n == 0 {
            return TargetSolve::default();
        }
        // @INVARIANT Paragraph marks must run on host-emitted elements before scale conversion copies them. Host pages
        // build their own paragraphs, so an invalid host paragraph asserts in debug builds and stays unchanged in release.
        if self.frame.awaits_paragraphs {
            let marked = self.frame.mark_paragraphs();
            debug_assert!(marked.is_ok(), "{marked:?}");
        }
        if self.frame.awaits_tables {
            let marked = self.frame.mark_tables();
            debug_assert!(marked.is_ok(), "{marked:?}");
        }
        let scale_permille = self.scale_permille();
        if self.frame.scale_permille() != scale_permille {
            self.convert_frame(scale_permille);
        }
        let focused_field = focused_field.map(|focus| self.compose_preedit(focus, &preedit));

        let viewport_width = (view_rect.max_x as i64 - view_rect.min_x as i64).clamp(0, MAX_PX.into());
        let viewport_height = (view_rect.max_y as i64 - view_rect.min_y as i64).clamp(0, MAX_PX.into());

        if self.scratch.len() < n {
            self.scratch.resize(n, LayoutNodeScratch::default());
        }
        self.solved_node_count = n;

        // @INVARIANT Pass 1 reads only elements, ext records, text (including composed preedit), and font metrics.
        // View rect, scroll, pointer, selection, and focus without preedit leave its output unchanged. Preedit modifies
        // the focused field's text, so both the composing solve and the following solve re-run Pass 1. The size of the View
        // reaches Pass 1 only through a length of the View that `resolve_view_lengths` writes into an element first
        let measure_key = [viewport_width, viewport_height];
        let mut runs_pass1 = self.intrinsic.len() != n || was_composed || self.composed.is_some();
        // @INVARIANT A solve that runs Pass 2 starts from the frame with every compaction of the solve before undone, so the
        // lengths of the View, Pass 1 and Pass 2 read the elements and the nodes as the guest wrote them
        if (runs_pass1 || self.measure_key != Some(measure_key)) && self.compact.is_dirty() {
            self.restore_compacted();
        }
        self.shown_anchor = None;
        if !self.frame.top_layers.is_empty() {
            self.prepare_top_layers(measure_key);
        }
        if !self.frame.view_sized.is_empty() && (runs_pass1 || self.measure_key != Some(measure_key)) {
            runs_pass1 |= self.frame.resolve_view_lengths(measure_key);
        }
        if runs_pass1 {
            self.frame.restore_cq_lengths();
            self.measure_intrinsic_nodes(scale_permille, &mut fonts.metrics);
            if self.frame.awaits_cq_nodes || !self.frame.cq_nodes.is_empty() {
                self.capture_cq_nodes();
            }
            if !self.frame.optionals.is_empty() {
                self.mark_compactable();
            }
            if !self.frame.stickies.is_empty() {
                self.assign_sticky_scrollers();
            }
            self.measure_key = None;
        }
        let has_measured = self.measure_key != Some(measure_key);
        if has_measured {
            if self.frame.cq_nodes.is_empty() {
                self.measure_widths::<false>(viewport_width, &mut fonts.metrics);
            } else {
                self.measure_widths::<true>(viewport_width, &mut fonts.metrics);
            }
            if !self.compact.fixups.is_empty() {
                self.apply_compact_fixups();
            }
            let metrics = &mut fonts.metrics;
            let has_cq = !self.frame.cq_nodes.is_empty();
            match (self.frame.aligns_baselines, has_cq) {
                (false, false) => self.measure_heights::<false, false>(viewport_height, metrics),
                (false, true) => self.measure_heights::<false, true>(viewport_height, metrics),
                (true, false) => self.measure_heights::<true, false>(viewport_height, metrics),
                (true, true) => self.measure_heights::<true, true>(viewport_height, metrics),
            }
            if !self.frame.top_layers.is_empty() {
                self.keep_layer_sizes();
            }
            self.measure_key = Some(measure_key);
            self.place_key = None;
        }
        let place_key = PlaceKey {
            view_rect,
            scroll_epoch: scrolls.epoch(),
            shown_anchor: self.shown_anchor,
            shown_line: self.shown_tooltip.map_or(0, |trigger| trigger.line),
        };
        let mut applied = None;
        if self.place_key != Some(place_key) {
            if !self.frame.scroll_containers.is_empty() {
                self.take_scroll_offsets(scrolls);
            }
            if self.frame.aligns_baselines {
                self.place_elements::<true>(place_key);
            } else {
                self.place_elements::<false>(place_key);
            }
            if !self.frame.scroll_containers.is_empty() || scrolls.target().is_some() {
                applied = self.anchor_scroll_containers(scrolls, has_measured, place_key, focused_field);
            }
            self.place_key = Some(place_key);
        }
        if let Some(focus) = focused_field
            && let Some(index) = self.find_field_index(focus.id)
        {
            self.solved_field = Some(self.solve_field_scroll(index, focus, &mut fonts.metrics));
        }
        // @INVARIANT The bar under the pointer is found on the boxes this solve places and draws, so a new frame, a page built
        // again or a scroll that moves a band under a still pointer draws the bar the pointer lies on. A pointer on a bar
        // hovers no element under it
        let hit = self.find_pointer_hit(pointer_x, pointer_y, scrolls);
        let active_bar = scrolls.dragged_bar.or(hit.bar);
        if !self.frame.scroll_containers.is_empty() {
            self.mark_active_bar(active_bar);
        }
        let hot_index = hit.hot_index;
        let hot_id = hot_index.map_or(0, |index| self.frame.elements()[index].id);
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
                scale_permille,
                scrolls,
                fonts,
                out_primitives,
            )
        };
        if !self.frame.encoded_pictures.is_empty() && !out_primitives.is_empty() {
            self.collect_margin_pictures(view_rect);
        }
        let solved = LayoutSolveResult {
            hot_id,
            hot_index: hot_index.map(|index| index as u32),
            is_hot_pressable: self.is_hot_pressable,
            ..emitted
        };
        TargetSolve {
            solved,
            target: applied.map(Box::new),
        }
    }

    /// A picture `place` hands no slot draws its box with no pixels, and counts in the returned number.
    pub fn place_images(
        &self,
        out_primitives: &mut [GpuPrimitive],
        mut place: impl FnMut(u32, [u16; 2], &[u8]) -> Option<u32>,
    ) -> usize {
        let mut dropped = 0;
        for placement in &self.image_placements {
            let PlacedPicture::Raw {
                pixels,
                offset,
                buffer_size,
            } = &placement.source
            else {
                continue;
            };
            let pixels = &self.frame.rgba_scratch[pixels.clone()];
            let Some(slot) = place(*offset, *buffer_size, pixels) else {
                dropped += 1;
                continue;
            };
            out_primitives[placement.primitive_index].kind_and_offset =
                GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, slot);
        }
        dropped
    }

    /// The pictures of the frame Pass 0 read from encoded bytes, which `encoded_draws` follows index by index.
    pub(crate) fn encoded_pictures(&self) -> &[EncodedPicture] {
        &self.frame.encoded_pictures
    }

    #[cfg_attr(not(test), expect(dead_code))]
    pub(crate) fn path_pictures(&self) -> impl Iterator<Item = (u32, Result<&str, TargetError>)> {
        let text = &self.frame.text_scratch;
        (self.frame.path_pictures.iter()).map(move |path| {
            let read = |[start, len]: [u32; 2]| &text[start as usize..(start + len) as usize];
            (path.slot, path.target.map(read))
        })
    }

    /// The largest size in device pixels each encoded picture drew at in the last solve, each side at least 1, and 0 by
    /// 0 for a picture the solve left out.
    pub(crate) fn encoded_draws(&self) -> &[[u32; 2]] {
        &self.encoded_draws
    }

    /// The encoded pictures of the last solve in its decode margin, nearest to what the View shows first.
    pub(crate) fn margin_pictures(&self) -> &[MarginPicture] {
        &self.margin_pictures
    }

    /// Nearest to what the View shows first, the order of the fetches.
    pub(crate) fn wanted_path_slots(&self) -> &[MarginPicture] {
        &self.wanted_path_slots
    }

    /// A fetch of a path outside these slots stops.
    pub(crate) fn kept_path_slots(&self) -> &[u32] {
        &self.kept_path_slots
    }

    /// A slot of id 0 draws the broken image, and a changed slot forgets the solve.
    pub(crate) fn bind_path_pictures(
        &mut self,
        mut find: impl FnMut(Result<&str, TargetError>) -> (EncodedId, u32),
    ) -> bool {
        let CapturedFrame {
            path_pictures,
            text_scratch,
            encoded_pictures,
            ..
        } = &mut self.frame;
        let mut has_changed = false;
        for path in path_pictures.iter() {
            let target = (path.target).map(|[start, len]| &text_scratch[start as usize..(start + len) as usize]);
            let (id, size_word) = find(target);
            let picture = &mut encoded_pictures[path.slot as usize];
            if (picture.id, picture.size_word) != (id, size_word) {
                picture.id = id;
                picture.size_word = size_word;
                has_changed = true;
            }
        }
        if has_changed {
            self.clear_solve();
        }
        has_changed
    }

    /// Points the primitives of each encoded picture at the GPU image in `slots`, and leaves those of a picture whose slot
    /// is `IMAGE_SLOT_NONE` as they are.
    pub(crate) fn place_encoded_images(&self, out_primitives: &mut [GpuPrimitive], slots: &[u32]) {
        for placement in &self.image_placements {
            if let PlacedPicture::Encoded { picture } = placement.source
                && let Some(&slot) = slots.get(picture as usize)
                && slot != IMAGE_SLOT_NONE
            {
                out_primitives[placement.primitive_index].kind_and_offset =
                    GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, slot);
            }
        }
    }

    /// Gives the picture of `id` the size 0 by 0 after its pixels failed to decode, and returns whether the frame holds that
    /// picture. A path slot takes the id 0 of a broken picture too, so the size of the guest does not come back before the
    /// next bind. The next solve then runs every pass again.
    pub(crate) fn break_encoded_picture(&mut self, id: EncodedId) -> bool {
        let pictures = &mut self.frame.encoded_pictures;
        let broken = (pictures.iter_mut())
            .filter(|picture| picture.id == id)
            .map(|picture| {
                picture.size_word = 0;
                if picture.is_path {
                    picture.id = EncodedId::BROKEN;
                }
            })
            .count();
        if broken > 0 {
            self.clear_solve();
        }
        broken > 0
    }

    // @PERF The box comes first, so an element away from the pointer leaves its cache line of the snapshot unread. With
    // the id first the copy of a kept frame of the dashboard, which tests no box under a pointer outside the page, was 4 %
    // slower at 64 bytes per element than at 56
    pub fn find_hot_index(&self, pointer_x: i32, pointer_y: i32) -> Option<usize> {
        self.find_topmost_visible(|index, node| {
            self.is_node_hit(index, node, pointer_x, pointer_y) && takes_pointer(&self.frame.elements()[index])
        })
    }

    pub fn find_link(&self, index: usize) -> Option<Result<&str, TargetError>> {
        let links = &self.frame.links;
        let at = links.binary_search_by_key(&(index as u32), |link| link.index).ok()?;
        Some(match links[at].target {
            LinkTarget::Valid { start, len } => Ok(&self.frame.text_scratch[start as usize..(start + len) as usize]),
            LinkTarget::Invalid(reason) => Err(reason),
        })
    }

    /// The index of the first element of the frame with the id that the label block of the element at `index` names.
    pub fn find_label_target(&self, index: usize) -> Option<usize> {
        let elements = self.frame.elements();
        let ext_index = elements[index].ext_index.checked_sub(1)?;
        let [low, high] = read_label_block(&self.frame.ext_words[ext_index as usize..])?;
        let id = u64::from(low) | u64::from(high) << 32;
        elements.iter().position(|element| element.id == id)
    }

    // @SECURITY The two blocks are read from the table Pass 0 checked. The conversion to a scale writes the sizing
    // block of a record that overlaps another, and the part word of a color block gives the id its value goes to
    pub fn find_slider_block(&self, index: usize) -> Option<[u32; 2]> {
        let ext_index = self.frame.logical_elements()[index].ext_index.checked_sub(1)?;
        read_slider_block(&self.frame.logical_ext_words()[ext_index as usize..])
    }

    pub fn find_color_block(&self, index: usize) -> Option<[u32; 2]> {
        let ext_index = self.frame.logical_elements()[index].ext_index;
        find_color_block(self.frame.logical_ext_words(), ext_index)
    }

    pub fn find_link_at(&self, pointer_x: i32, pointer_y: i32) -> Option<(usize, Result<&str, TargetError>)> {
        let index = self.find_hot_index(pointer_x, pointer_y)?;
        Some((index, self.find_link(index)?))
    }

    pub fn find_hot_id(&self, pointer_x: i32, pointer_y: i32) -> u64 {
        self.find_hot_index(pointer_x, pointer_y)
            .map_or(0, |index| self.frame.elements()[index].id)
    }

    /// The id of the element under the pointer that takes it and then the ids of its ancestors that take the pointer and have
    /// an id, nearest first, with 0 in the slots left. The walk ends at a disabled control, so one under the pointer gives all
    /// zeros, and one above the pointer leaves itself and the ancestors past it out.
    /// It also ends at a top layer after taking its id, as `find_cursor_at` does, so the anchor a menu opened from is not
    /// hovered while the pointer is on the menu.
    pub fn collect_hover_ids(&self, pointer_x: i32, pointer_y: i32) -> [u64; FRAME_HOVER_IDS] {
        let mut hover_ids = [0; FRAME_HOVER_IDS];
        let Some(mut index) = self.find_hot_index(pointer_x, pointer_y) else {
            return hover_ids;
        };
        let mut count = 0;
        loop {
            let element = &self.frame.elements()[index];
            if element.id == DISABLED_ID {
                return hover_ids;
            }
            if takes_pointer(element) && element.id != 0 {
                hover_ids[count] = element.id;
                count += 1;
            }
            if index == 0 || count == FRAME_HOVER_IDS || is_top_layer(element.layout_flags) {
                return hover_ids;
            }
            index = element.parent_index as usize;
        }
    }

    /// The element a right press at the pointer starts `find_right_click_id` from, the one painted last under the pointer
    /// apart from the parts of a tooltip that do not take the pointer.
    pub fn find_right_click_start(&self, pointer_x: i32, pointer_y: i32) -> Option<usize> {
        self.find_topmost_visible(|index, node| {
            let elements = self.frame.elements();
            self.is_node_hit(index, node, pointer_x, pointer_y)
                && (takes_pointer(&elements[index])
                    || !is_hover_layer(elements[self.find_enclosing_layer(index)].layout_flags))
        })
    }

    /// The id a right click on the element `index` goes to, that of the nearest element from it up with
    /// `A11Y_TAKES_RIGHT_CLICK`, or 0 when a text input without the bit, `DISABLED_ID` or a top layer other than a tooltip
    /// comes first.
    pub fn find_right_click_id(&self, mut index: usize) -> u64 {
        let elements = self.frame.elements();
        loop {
            let element = &elements[index];
            let flags = element.layout_flags;
            let takes_right_click = (element.a11y_flags & A11Y_TAKES_RIGHT_CLICK) != 0;
            if element.id == DISABLED_ID || (is_text_input(flags) && !takes_right_click) {
                return 0;
            }
            if takes_right_click {
                return element.id;
            }
            if index == 0 || (is_top_layer(flags) && !is_hover_layer(flags)) {
                return 0;
            }
            index = element.parent_index as usize;
        }
    }

    pub fn find_topmost_index_at(&self, pointer_x: i32, pointer_y: i32) -> Option<usize> {
        self.find_topmost_visible(|index, node| self.is_node_hit(index, node, pointer_x, pointer_y))
    }

    pub fn is_text_input_at(&self, pointer_x: i32, pointer_y: i32) -> bool {
        self.find_hot_index(pointer_x, pointer_y).is_some_and(|index| {
            let element = &self.frame.elements()[index];
            is_text_input(element.layout_flags) && element.id != DISABLED_ID
        })
    }

    /// Nearest non-auto `CURSOR_*` hint on the element under the pointer or its ancestors. A `DISABLED_ID` element gives its
    /// own hint and ends the walk, so the hint of an ancestor never reaches a disabled control.
    pub fn find_cursor_at(&self, pointer_x: i32, pointer_y: i32) -> u8 {
        if !self.frame.has_cursor_hints {
            return CURSOR_AUTO;
        }
        let Some(mut index) = self.find_topmost_index_at(pointer_x, pointer_y) else {
            return CURSOR_AUTO;
        };
        let elements = self.frame.elements();
        loop {
            let element = &elements[index];
            let mask = read_ext_mask(&self.frame.ext_words, element.ext_index);
            let cursor = ((mask & EXT_CURSOR_MASK) >> EXT_CURSOR_SHIFT) as u8;
            if cursor != CURSOR_AUTO {
                return cursor;
            }
            // A top layer takes no hint of its anchor
            if element.id == DISABLED_ID || index == 0 || is_top_layer(element.layout_flags) {
                return CURSOR_AUTO;
            }
            index = element.parent_index as usize;
        }
    }

    /// Returns true when the interactive element under the pointer opts into Host pointer drag capture.
    pub fn is_drag_capture_at(&self, pointer_x: i32, pointer_y: i32) -> bool {
        self.find_hot_index(pointer_x, pointer_y).is_some_and(|index| {
            let element = &self.frame.elements()[index];
            element.id != DISABLED_ID
                && (read_ext_mask(&self.frame.ext_words, element.ext_index) & EXT_DRAG_CAPTURE) != 0
        })
    }

    pub fn find_text_pos_at(
        &self,
        pointer_x: i32,
        pointer_y: i32,
        extends_selection: bool,
        picks_glyph_cell: bool,
        metrics: &mut impl FontMetrics,
    ) -> Option<TextHit> {
        if !extends_selection && self.is_no_select_at(pointer_x, pointer_y) {
            return None;
        }
        let SelectableText { index, is_on_line } = self.find_selectable_text_at(pointer_x, pointer_y, metrics)?;
        let text = self.element_text(index);
        let pointer_x = i64::from(pointer_x);
        let pointer_y = i64::from(pointer_y);
        let mut hit_on_line = None;
        let mut last_line_end = None;
        let mut first_line_start = None;
        self.for_each_visible_element_line(index, metrics, |size, line| {
            first_line_start.get_or_insert(line.byte_offset);
            let is_below = pointer_y >= line.top_y + line.line_h;
            let is_held = is_on_line && (is_below || hit_on_line.is_none());
            if is_held || (pointer_y >= line.top_y && !is_below) {
                let line_x = pointer_x - line.start_x;
                let byte = line.find_byte_at(size, text, line_x, picks_glyph_cell);
                hit_on_line = Some(byte);
            } else if is_below {
                last_line_end = Some(line.end_byte());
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

    /// The byte of the text input `field_id` nearest to the pointer, or the start of the glyph under it while
    /// `picks_glyph_cell` holds, on the last line that starts above it, with the scroll of the last solve. When
    /// `picks_glyph_cell` is false, the end of a line lies after any trailing spaces that do not fit on it.
    pub fn find_input_byte_at(
        &self,
        field_id: u64,
        pointer_x: i32,
        pointer_y: i32,
        picks_glyph_cell: bool,
        metrics: &mut impl FontMetrics,
    ) -> Option<usize> {
        let index = self
            .find_field_index(field_id)
            .filter(|&index| index < self.count_solved_nodes())?;
        let text = self.element_text(index);
        let mut byte = None;
        self.for_each_visible_element_line(index, metrics, |size, line| {
            if byte.is_none() || line.top_y <= i64::from(pointer_y) {
                let line_x = i64::from(pointer_x) - line.start_x;
                let at = line.find_byte_at(size, text, line_x, picks_glyph_cell);
                byte = Some(if !picks_glyph_cell && at == line.end_byte() {
                    find_trailing_spaces_end(text, at)
                } else {
                    at
                });
            }
        });
        byte
    }

    pub fn collect_selected_text(&self, selection: TextSelection) -> Option<String> {
        let range = selection.to_range(self.count_solved_nodes())?;
        let [start, end] = [range.start, range.end].map(|pos| pos.element_index);
        // A selection inside one cell keeps the line breaks of its text
        let has_tables = !self.frame.tables.kinds.is_empty();
        let spans_cells = has_tables && (start + 1..=end).any(|index| self.find_table_break(index).is_some());
        let holders = iter::successors(Some(start), |&at| {
            (at != 0).then(|| self.frame.elements()[at].parent_index as usize)
        });
        let row = holders
            .filter(|&at| spans_cells && self.frame.has_table_kind(at, TABLE_ROW))
            .last();
        let mut selected = String::new();
        let mut breaks = String::new();
        let mut is_in_row = false;
        let mut previous: Option<usize> = None;
        for i in row.unwrap_or(start)..=end {
            if let Some(table_break) = self.find_table_break(i).filter(|_| spans_cells) {
                breaks.push_str(table_break);
                is_in_row = !table_break.is_empty();
            }
            if i == start {
                breaks.clear();
            }
            let Some(bytes) = self.find_selected_bytes(i, &range) else {
                continue;
            };
            let is_in_cell = is_in_row && self.frame.has_table_kind(i, INSIDE_TABLE);
            let breaks = mem::take(&mut breaks);
            if previous.is_none() {
                // Empty cells in front of the first text keep their tabs when the selection holds their whole row
                let tabs = breaks.rsplit_once('\n').map_or("", |(_, tabs)| tabs);
                selected.push_str(if is_in_cell { tabs } else { "" });
            } else if is_in_cell && !breaks.is_empty() {
                selected.push_str(&breaks);
            } else if let Some(previous) = previous.filter(|&previous| !self.shares_paragraph_flow(previous, i)) {
                // The rect of a run holds its padding, which can reach over the paragraph below
                let [previous, rect] = [previous, i].map(|index| {
                    let is_run = self.frame.has_inline_kind(index, PARAGRAPH_RUN);
                    self.node_rect(if is_run {
                        self.frame.find_paragraph(index)
                    } else {
                        index
                    })
                });
                let shares_line = previous.y < rect.y + rect.h && rect.y < previous.y + previous.h;
                selected.push(if shares_line || is_in_cell { ' ' } else { '\n' });
            }
            let text = &self.element_text(i)[bytes];
            if is_in_cell && text.contains(['\n', '\t']) {
                selected.push_str(&text.replace("\r\n", " ").replace(['\n', '\t'], " "));
            } else {
                selected.push_str(text);
            }
            previous = Some(i);
        }
        (!selected.is_empty()).then_some(selected)
    }

    pub fn count_solved_nodes(&self) -> usize {
        self.solved_node_count
    }

    pub fn node_clip(&self, index: usize) -> ClipRect {
        self.solved_nodes()[index].clip_rect
    }

    pub fn node_rect(&self, index: usize) -> NodeRect {
        let scratch = &self.solved_nodes()[index];
        NodeRect {
            x: scratch.x,
            y: scratch.y,
            w: scratch.w,
            h: scratch.h,
        }
    }

    /// The box of the element `index` inside its padding in the last solve, in device pixels.
    pub fn calculate_content_rect(&self, index: usize) -> ClipRect {
        let NodeRect { x, y, w, h } = self.node_rect(index);
        let [top, right, bottom, left] = self.frame.elements()[index].padding.map(i32::from);
        ClipRect {
            min_x: x.saturating_add(left),
            min_y: y.saturating_add(top),
            max_x: x.saturating_add(w.max(0)).saturating_sub(right),
            max_y: y.saturating_add(h.max(0)).saturating_sub(bottom),
        }
    }

    /// `pointer_x` is in device pixels, and the box is the one inside the padding.
    pub fn calculate_slider_permille(&self, index: usize, pointer_x: i32) -> u16 {
        let track = self.calculate_content_rect(index);
        calculate_axis_permille(track.min_x, track.max_x, pointer_x)
    }

    pub fn calculate_field_permille(&self, index: usize, [pointer_x, pointer_y]: [i32; 2]) -> [u16; 2] {
        let field = self.calculate_content_rect(index);
        [
            calculate_axis_permille(field.min_x, field.max_x, pointer_x),
            calculate_axis_permille(field.min_y, field.max_y, pointer_y),
        ]
    }

    /// The View rect of the last solve, whose origin the node rects of that solve start from.
    pub fn solved_view_rect(&self) -> ClipRect {
        self.place_key.map_or_else(ClipRect::default, |placed| placed.view_rect)
    }

    /// The scroll in pixels the last solve gave the text input with focus, which the Host keeps for the next one.
    pub fn field_scroll(&self) -> [i32; 2] {
        self.solved_field
            .map_or([0, 0], |field| [field.scroll_x, field.scroll_y].map(clamp_to_i32))
    }

    /// How far the text input with focus can scroll on each axis, in pixels. A field of one line scrolls sideways
    /// and a wrapping field scrolls its lines, so one of the two is 0.
    pub fn field_max_scroll(&self) -> [i32; 2] {
        self.solved_field.map_or([0, 0], |field| {
            [field.max_scroll_x, field.max_scroll_y].map(clamp_to_i32)
        })
    }

    /// Where the caret of the text input `focus` lands `step` lines from the line of its caret, at `x` inside the line or at
    /// the x of its caret inside its line, in the layout of the last solve. The end of a line lies after any trailing spaces
    /// that do not fit on it.
    pub fn find_field_byte(
        &self,
        focus: FocusedField,
        step: isize,
        x: Option<i32>,
        metrics: &mut impl FontMetrics,
    ) -> Option<CaretTarget> {
        let field = self.solved_field?;
        let element = self.frame.elements()[field.index];
        if element.id != focus.id {
            return None;
        }
        let caret = focus.caret;
        let text = self.element_text(field.index);
        let size = self.find_text_size(field.index, metrics);
        let lines = &self.field_lines;
        let caret_line = lines.iter().rposition(|line| line.start <= caret)?;
        let line = lines.get(caret_line.checked_add_signed(step)?)?;
        let x = x.unwrap_or_else(|| {
            let own = &lines[caret_line];
            if caret > own.end && find_trailing_spaces_end(text, own.end) > own.end {
                return self.scratch[field.index].inner_w;
            }
            let caret = text.floor_char_boundary(caret).clamp(own.start, own.end);
            measure_unwrapped_text(size, &text[own.start..caret], true).w
        });
        let nearest = line.start + find_nearest_char_boundary(size, &text[line.clone()], i64::from(x) * 64, false);
        let byte = if nearest == line.end {
            find_trailing_spaces_end(text, line.end)
        } else {
            nearest
        };
        Some(CaretTarget { byte, x })
    }

    pub fn caret_rect(&self) -> Option<ClipRect> {
        self.solved_caret
    }

    fn begin_frame<'p>(&mut self, frame: &FrameContext) -> Ui<'p, &mut LayoutSolver> {
        self.clear();
        let palette = &self.theme.palette;
        let mut ui = Ui::new(self, frame);
        ui.palette = palette;
        ui
    }

    // The scope of `calculate_focus_scope`, with `hidden` the subtrees of the top layers the last solve hid
    fn calculate_focus_scope_outside(&self, hidden: &[Range<usize>]) -> Range<usize> {
        let elements = self.frame.elements();
        // A modal inside a top layer the last solve hid traps no focus
        let Some(modal) = (elements.iter().enumerate()).rposition(|(index, element)| {
            (element.a11y_flags & A11Y_MODAL) != 0
                && (element.layout_flags & HOST_HIDDEN) == 0
                && !lies_in(hidden, index)
        }) else {
            return 0..elements.len();
        };
        // @INVARIANT Elements come in tree order, so the subtree of the modal ends at the first later element whose
        // parent comes before it
        let end = (modal + 1..elements.len())
            .find(|&index| (elements[index].parent_index as usize) < modal)
            .unwrap_or(elements.len());
        modal..end
    }

    // The element of `find_focusable_index` inside `scope`, with `hidden` the subtrees of the top layers the last solve hid
    fn find_focusable_index_in(&self, scope: Range<usize>, hidden: &[Range<usize>], id: u64) -> Option<usize> {
        let start = scope.start;
        // @PERF Only a match is looked up in the hidden subtrees, so a frame with no top layer pays the scan of the ids
        (self.frame.elements()[scope].iter())
            .enumerate()
            .find(|&(at, element)| element.id == id && is_focusable(element) && !lies_in(hidden, start + at))
            .map(|(at, _)| start + at)
    }

    // Builds a focus ring around `rect`, clipped to the visible portion `clip_rect`.
    fn build_focus_ring(
        &self,
        rect: ClipRect,
        clip_rect: ClipRect,
        corner_radius: u16,
        view_rect: ClipRect,
    ) -> Option<GpuPrimitive> {
        let scale_permille = self.frame.scale_permille();
        let ring_width = to_device_size(FOCUS_RING_WIDTH_PX, scale_permille).min(u8::MAX.into()) as u8;
        let reach = to_device_size(FOCUS_RING_GAP_PX, scale_permille) as i32 + i32::from(ring_width);
        let ring_rect = rect.grow(reach);
        // @INVARIANT An edge of the box an ancestor cut clips the ring there, and every other edge lets the ring reach past
        // the box, so a button in a row as tall as itself keeps all four sides and a card under the edge of a scroll keeps none
        // past that edge
        let ring_clip = ClipRect {
            min_x: if clip_rect.min_x > rect.min_x {
                clip_rect.min_x
            } else {
                ring_rect.min_x
            },
            min_y: if clip_rect.min_y > rect.min_y {
                clip_rect.min_y
            } else {
                ring_rect.min_y
            },
            max_x: if clip_rect.max_x < rect.max_x {
                clip_rect.max_x
            } else {
                ring_rect.max_x
            },
            max_y: if clip_rect.max_y < rect.max_y {
                clip_rect.max_y
            } else {
                ring_rect.max_y
            },
        }
        .intersect(SHADER_CLIP_RANGE.intersect(view_rect));
        if clip_rect.is_empty() || ring_rect.intersect(ring_clip).is_empty() {
            return None;
        }
        let ring = UiElement {
            border_color: self.theme.focus_ring,
            border_width: ring_width,
            corner_radius: corner_radius.saturating_add(reach as u16),
            ..UiElement::default()
        };
        Some(build_box_primitive(
            ring,
            0,
            ring_rect.min_x,
            ring_rect.min_y,
            ring_rect.max_x - ring_rect.min_x,
            ring_rect.max_y - ring_rect.min_y,
            ring_clip,
            PRIM_KIND_BOX,
        ))
    }

    // @INVARIANT A new frame zeroes the count of solved nodes and the scratch keeps the geometry of earlier frames, so
    // every reader outside a solve indexes the scratch through this slice and an index on a frame that
    // was not solved fails
    fn solved_nodes(&self) -> &[LayoutNodeScratch] {
        &self.scratch[..self.solved_node_count]
    }

    fn paint_indices(&self) -> &[u32] {
        if self.paint_order.is_empty() {
            &self.visible_indices
        } else {
            &self.paint_order
        }
    }

    fn is_element_selectable(&self, index: usize) -> bool {
        let text = self.element_text(index);
        !text.is_empty()
            && !self.solved_nodes()[index].no_select
            && !text.starts_with(|ch| {
                (nak_abi::icon::CLOSE as u32..nak_abi::icon::CLOSE as u32 + icon::COUNT).contains(&u32::from(ch))
            })
    }

    fn is_no_select_at(&self, pointer_x: i32, pointer_y: i32) -> bool {
        self.find_topmost_visible(|index, node| {
            (takes_pointer(&self.frame.elements()[index]) || node.no_select)
                && self.is_node_hit(index, node, pointer_x, pointer_y)
        })
        .is_some_and(|index| self.solved_nodes()[index].no_select)
    }

    // Returns whether `(x, y)` hits the visible part of `node`. Inline runs and groups hit-test per line against their
    // painted box and inline contents.
    // @PERF Only runs and groups whose horizontal span contains `x` take the out-of-line path. Checking upfront for frames
    // without paragraphs saved 0.05 us per move on hit tests while adding 0.2 us to a dashboard solve with the pointer on a
    // card.
    #[inline(always)]
    fn is_node_hit(&self, index: usize, node: &LayoutNodeScratch, x: i32, y: i32) -> bool {
        if self.frame.has_inline_kind(index, PARAGRAPH_RUN) {
            return (node.x..node.x + node.w).contains(&x) && self.find_run_line_at(index, x, y).is_some();
        }
        node.clip_rect.contains(x, y)
    }

    fn find_topmost_visible(&self, is_hit: impl Fn(usize, &LayoutNodeScratch) -> bool) -> Option<usize> {
        let solved_nodes = self.solved_nodes();
        self.paint_indices()
            .iter()
            .rev()
            .map(|&index| index as usize)
            .find(|&index| is_hit(index, &solved_nodes[index]))
    }

    fn find_enclosing_layer(&self, mut index: usize) -> usize {
        let elements = self.frame.elements();
        while index != 0 && !is_top_layer(elements[index].layout_flags) {
            index = elements[index].parent_index as usize;
        }
        index
    }

    fn find_selectable_text_at(
        &self,
        pointer_x: i32,
        pointer_y: i32,
        metrics: &mut impl FontMetrics,
    ) -> Option<SelectableText> {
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
            if self.is_element_selectable(index) && self.has_visible_line(index, metrics) {
                nodes[position].is_text = true;
                nodes[position].nearest_text_distance =
                    self.node_rect(index).calculate_distance_squared(pointer_x, pointer_y);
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
            nodes[parent].nearest_text_distance = nodes[parent].nearest_text_distance.min(node.nearest_text_distance);
        }
        let start = self.find_topmost_visible(|index, node| {
            let element = &self.frame.elements()[index];
            let is_filled = is_pixels(element.layout_flags) || (element.bg_color & 0xFF) != 0;
            (takes_pointer(element) || element.text_len > 0 || is_filled)
                && self.is_node_hit(index, node, pointer_x, pointer_y)
        });
        let mut position = start
            .and_then(|index| visible.binary_search(&(index as u32)).ok())
            .unwrap_or(0);
        while !nodes.get(position)?.holds_text() {
            position = self.find_parent_position(position)?;
        }
        let mut is_on_line = false;
        loop {
            let index = visible[position] as usize;
            if self.frame.has_inline_kind(index, PARAGRAPH_FLOW) {
                let root = self.frame.find_paragraph(index);
                let is_box = |node: usize| node != root && self.frame.has_inline_kind(node, PARAGRAPH_BOX);
                let nearest = self.find_nearest_text_fragment(root, pointer_x, pointer_y, is_on_line, &|node| {
                    (visible.binary_search(&(node as u32)))
                        .is_ok_and(|at| nodes[at].is_text || (is_box(node) && nodes[at].holds_text()))
                });
                if let Some(nearest) = nearest {
                    is_on_line |= nearest.is_on_line;
                    if !is_box(nearest.index) {
                        return Some(SelectableText { is_on_line, ..nearest });
                    }
                    position = visible.binary_search(&(nearest.index as u32)).ok()?;
                    if self.frame.has_inline_kind(nearest.index, PARAGRAPH_ROOT) {
                        continue;
                    }
                }
            }
            if nodes[position].is_text {
                return Some(SelectableText {
                    index: visible[position] as usize,
                    is_on_line,
                });
            }
            position = self.find_child_for_pointer(&nodes, position, pointer_x, pointer_y)?;
        }
    }

    fn find_child_for_pointer(
        &self,
        nodes: &[HitTreeNode],
        parent: usize,
        pointer_x: i32,
        pointer_y: i32,
    ) -> Option<usize> {
        let children = || {
            iter::successors(nodes[parent].first_child, |&child| nodes[child as usize].next_sibling)
                .map(|child| child as usize)
        };
        let element_of = |position: usize| self.visible_indices[position] as usize;
        let node_of = |position: usize| &self.solved_nodes()[element_of(position)];
        let flags_of = |position: usize| self.frame.elements()[element_of(position)].layout_flags;
        let in_flow = || children().filter(|&child| (flags_of(child) & PLACEMENT_MASK) == 0);
        let top = |child: usize| node_of(child).y;
        let Some(line) = in_flow()
            .filter(|&child| top(child) <= pointer_y)
            .max_by_key(|&child| top(child))
            .or_else(|| in_flow().min_by_key(|&child| top(child)))
        else {
            return children().min_by_key(|&child| nodes[child].nearest_text_distance);
        };
        let flags = flags_of(parent);
        if !is_row_axis(flags) {
            return Some(line);
        }
        let is_masonry = container_mode(flags) == CONTAINER_WRAP_MASONRY;
        let span = |child: usize| {
            let node = node_of(child);
            [i64::from(node.y), i64::from(node.y) + i64::from(node.h)]
        };
        let [line_top, line_bottom] = span(line);
        let distance = |child: usize| {
            self.node_rect(element_of(child))
                .calculate_distance_squared(pointer_x, pointer_y)
        };
        in_flow()
            .filter(|&child| {
                let [child_top, child_bottom] = span(child);
                is_masonry || (child_top < line_bottom && line_top < child_bottom)
            })
            .min_by_key(|&child| distance(child))
    }

    fn find_parent_position(&self, position: usize) -> Option<usize> {
        let parent = self.frame.elements()[self.visible_indices[position] as usize].parent_index;
        self.visible_indices[..position].binary_search(&parent).ok()
    }

    fn has_visible_line(&self, index: usize, metrics: &mut impl FontMetrics) -> bool {
        let mut has_line = false;
        self.for_each_visible_element_line(index, metrics, |_, _| has_line = true);
        has_line
    }

    fn find_field_index(&self, id: u64) -> Option<usize> {
        self.find_text_input(id).map(|input| input.index).or_else(|| {
            self.frame
                .elements()
                .iter()
                .position(|element| element.id == id && is_text_input(element.layout_flags))
        })
    }

    fn find_selected_bytes(&self, index: usize, range: &Range<TextPos>) -> Option<Range<usize>> {
        let is_inside = (range.start.element_index..=range.end.element_index).contains(&index);
        if !is_inside || !self.is_element_selectable(index) {
            return None;
        }
        let text = self.element_text(index);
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

    // @PERF Stays cold and out of line, so the solve of a frame the worker converted carries no conversion. Pass 1 measures
    // the new sizes, and the measure and the place run after it
    #[cold]
    #[inline(never)]
    fn convert_frame(&mut self, scale_permille: u16) {
        if self.compact.is_dirty() {
            self.restore_compacted();
        }
        self.frame.convert_to_scale(scale_permille);
        self.intrinsic.clear();
    }

    // @PERF Stays out of line, so `solve` carries only the code that runs on every call
    #[inline(never)]
    fn measure_intrinsic_nodes(&mut self, scale_permille: u16, metrics: &mut impl FontMetrics) {
        let n = self.frame.elements.len();
        self.intrinsic.clear();
        self.intrinsic.resize(n, IntrinsicNode::default());
        self.child_width_maxima.clear();
        self.child_width_maxima.resize(n, ChildWidthMaxima::default());
        self.expand_h_indices.clear();
        // @INVARIANT The minimum widths follow the elements and their texts, so every run of Pass 1 drops them
        // and the next row in deficit measures them again
        self.min_widths.clear();
        // @INVARIANT The owners follow the elements that take the pointer and the parents of the elements, so every run of Pass 1
        // drops them and the next paint finds them again
        self.owners.clear();
        self.frame.tables.columns.clear();
        // @PERF Run one contiguous loop between paragraphs and tables so frames without them pay zero per-element
        // checks. A separate paragraph-frame loop slowed dashboard, showcase, and 10,000 wrapped cards by 1 to 2 % by
        // duplicating call sites to shared helpers.
        let mut end = n;
        for root in (0..self.frame.inline_kinds.len().max(self.frame.tables.kinds.len())).rev() {
            let is_paragraph = self.frame.has_inline_kind(root, PARAGRAPH_ROOT);
            if !is_paragraph && !self.frame.has_table_kind(root, TABLE) {
                continue;
            }
            self.measure_intrinsic_range(root + 1..end, scale_permille, metrics);
            if is_paragraph {
                self.measure_paragraph_intrinsic_node(root, scale_permille, metrics);
            } else {
                self.measure_table_intrinsic_node(root, scale_permille, metrics);
            }
            end = root;
        }
        self.measure_intrinsic_range(0..end, scale_permille, metrics);
    }

    #[inline(never)]
    fn measure_intrinsic_range(&mut self, range: Range<usize>, scale_permille: u16, metrics: &mut impl FontMetrics) {
        for i in range.rev() {
            if (self.frame.elements()[i].layout_flags & LAYOUT_HOST_SIZED) != 0 {
                self.measure_sized_intrinsic_node(i, scale_permille, metrics);
            } else {
                self.measure_intrinsic_node::<false>(i, scale_permille, metrics);
            }
        }
    }

    // @PERF Stays cold and out of line, so the Pass 1 loop keeps for an element without `LAYOUT_HOST_SIZED` the code
    // and the registers it had before the bounds, with one test of the bit. Read inside the loop, the bounds took it
    // past the 100 uses of `self` that LLVM follows to prove that a store into a `Vec` changes no field of `self`,
    // and every element reloaded the length and the pointer of `intrinsic` before each of its stores
    #[cold]
    #[inline(never)]
    fn measure_sized_intrinsic_node(&mut self, i: usize, scale_permille: u16, metrics: &mut impl FontMetrics) {
        self.measure_intrinsic_node::<true>(i, scale_permille, metrics);
    }

    #[inline(always)]
    fn measure_intrinsic_node<const IS_SIZED: bool>(
        &mut self,
        i: usize,
        scale_permille: u16,
        metrics: &mut impl FontMetrics,
    ) {
        let element = self.frame.elements()[i];
        let flags = element.layout_flags;
        if i > 0 && (flags & LAYOUT_EXPAND_H) != 0 {
            self.expand_h_indices.push(i as u32);
        }
        // @INVARIANT Expanding wrapping text, ellipsized text, and text inputs take their width from the parent so long
        // text never widens the row it sits in. Inside a table, wrapping and ellipsized text count their content in
        // their column while text inputs still ask for none.
        let fills_width = fills_width_from_parent(&element) && !(IS_SIZED && self.frame.uses_content_width(i, flags));
        let has_text = element.text_len > 0 || is_text_input(flags);
        // @INVARIANT Pass 0 and the host sink set `LAYOUT_HOST_SIZED` on every picture, so the instance of the elements with
        // no bounds holds no test of the picture
        let is_picture = IS_SIZED && is_pixels(flags);
        let measures_width = element.width == 0 && has_text && !fills_width && !is_picture;
        let counts_lines = element.height == 0 && has_text && !is_picture && (flags & LAYOUT_TEXT_WRAP) == 0;
        let text = if measures_width || counts_lines {
            let size = metrics.find_size(resolve_font_size(element.font_size));
            measure_unwrapped_text(size, self.element_text(i), measures_width)
        } else {
            UnwrappedText::default()
        };

        let mut pref = if (flags & LAYOUT_WIDTH_PERMILLE) != 0 {
            0
        } else if element.width > 0 {
            element.width as i64
        } else {
            let node = self.intrinsic[i];
            let maxima = self.child_width_maxima[i];
            let pad_h = (element.padding[1] as i64) + (element.padding[3] as i64);
            let gaps = i64::from(node.child_count.saturating_sub(1)) * (element.gap as i64);
            let child_content_w = if container_mode(flags) == CONTAINER_ROW {
                // @INVARIANT Pass 2 gives every expanding child its basis plus its weight times the level of the share,
                // or with a width bound at least the smaller of that share and its room up to `max_w`, so a row with no
                // width holds the content of every expanding child at a level of `max_extra_per_weight`
                let expand_extra = i64::from(node.expand_w_weight) * i64::from(maxima.max_extra_per_weight);
                i64::from(node.used_child_w) + expand_extra + gaps
            } else if is_row_axis(flags) {
                i64::from(node.used_child_w) + gaps
            } else {
                i64::from(maxima.max_child_w)
            };
            let text_w = if is_picture {
                self.frame.measure_image_content_w(i)
            } else {
                i64::from(text.w)
            };
            let is_sized_field = is_text_input(flags) && !fills_width;
            let caret_w = if is_sized_field {
                to_device_size(CARET_WIDTH_PX, scale_permille).into()
            } else {
                0
            };
            // @INVARIANT A row with no width doubles the widest expanding content of its children at every level of
            // nesting, so every preferred width is cut at `MAX_PX`. A used width cut at `i32::MAX` lies above that
            // cut, so the preferred width of its row comes out the same
            (child_content_w.max(text_w + caret_w) + pad_h).min(MAX_PX.into())
        };
        let mut basis = element.width as i64;
        let (bounds, [w_weight, h_weight]) = if IS_SIZED {
            read_bounds_and_weights(&self.frame.ext_words, &element)
        } else {
            (NO_SIZE_BOUNDS, [1, 1])
        };
        if IS_SIZED {
            if (flags & LAYOUT_WIDTH_PERMILLE) == 0 {
                pref = bounds.cut_width(pref);
            }
            basis = bounds.calculate_basis(&element);
        }
        // The preferred width is cut at `MAX_PX` above or is a `u16` width, and the bounds of `Sizing` are `u16`
        // too, so it fits the field with no clamp
        let pref_w = pref as i32;
        self.intrinsic[i].pref_w = pref_w;
        self.intrinsic[i].text_lines = text.line_count;

        if i > 0 && !is_overlay(flags) {
            let p = element.parent_index as usize;
            let is_expand_w = (flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == LAYOUT_EXPAND_W;
            // @INVARIANT Iterating in reverse from `N - 1` down to `1` and prepending `i` to the `first_child` of
            // its parent builds the sibling list in forward order
            self.intrinsic[i].next_sibling = self.intrinsic[p].first_child;
            self.intrinsic[p].first_child = i as u32;
            self.intrinsic[p].child_count += 1;
            let maxima = &mut self.child_width_maxima[p];
            maxima.max_child_w = maxima.max_child_w.max(pref_w);
            // @PERF The parent flags are read for an expanding or a permille child only. Reading them for every
            // child cost 40 µs per solve of the 100,000 dashboard elements
            if is_expand_w && container_mode(self.frame.elements()[p].layout_flags) == CONTAINER_ROW {
                // The basis is a `u16` width cut by `u16` bounds, so the extra and the basis fit `i32` with no clamp
                let extra = if IS_SIZED && w_weight > 1 {
                    ((pref - basis).max(0) + w_weight - 1) / w_weight
                } else {
                    pref - basis
                };
                maxima.max_extra_per_weight = maxima.max_extra_per_weight.max(extra as i32);
                let used_child_w = &mut self.intrinsic[p].used_child_w;
                *used_child_w = used_child_w.saturating_add(basis as i32);
            } else {
                let used_child_w = &mut self.intrinsic[p].used_child_w;
                *used_child_w = used_child_w.saturating_add(pref_w);
            }
            if is_expand_w {
                self.intrinsic[p].expand_w_weight += w_weight as u32;
            }
            if (flags & LAYOUT_WIDTH_PERMILLE) != 0
                && matches!(
                    container_mode(self.frame.elements()[p].layout_flags),
                    CONTAINER_ROW | CONTAINER_WRAP_STACK
                )
            {
                self.intrinsic[p].handed_out_child_count += 1;
            }
            let wants_width_share = is_expand_w && (bounds.has_width_bound() || w_weight > 1);
            let wants_height_share = (flags & LAYOUT_EXPAND_H) != 0 && (bounds.max_h != i64::MAX || h_weight > 1);
            if IS_SIZED && (wants_width_share || wants_height_share) {
                let p_flags = self.frame.elements()[p].layout_flags;
                if (wants_width_share && container_mode(p_flags) == CONTAINER_ROW)
                    || (wants_height_share && !is_row_axis(p_flags))
                {
                    self.intrinsic[p].handed_out_child_count += 1;
                }
            }
        }
    }

    // @PERF Stays cold and out of line like `measure_sized_intrinsic_node`, so the Pass 2 loop keeps for a child without
    // `LAYOUT_HOST_SIZED` the branches and the registers it had before the bounds. With bounds the basis takes the place of
    // `width`, so the branch of a column width is written again here with it
    // @INVARIANT With no bounds a child that does not expand gets here the width of its branch in `measure_widths`,
    // so `write_line_basis` reads here the width the visit of any such child gives it
    #[cold]
    #[inline(never)]
    fn calculate_bounded_child_width(&self, index: usize, p_inner_w: i64) -> i64 {
        let mut w = self.calculate_width_in_parent(index, p_inner_w);
        let is_picture = is_pixels(self.frame.elements()[index].layout_flags);
        // Inline pictures clamp to the paragraph inner width even with an explicit width.
        if is_picture && self.frame.has_inline_kind(index, PARAGRAPH_BOX) {
            w = w.min(p_inner_w);
        }
        self.clamp_to_column_min_w(index, w)
    }

    fn calculate_width_in_parent(&self, index: usize, p_inner_w: i64) -> i64 {
        let element = self.frame.elements()[index];
        let flags = element.layout_flags;
        if is_top_layer(flags) {
            return self.calculate_layer_width(index, p_inner_w);
        }
        if self.frame.has_table_kind(index, TABLE_ROW) {
            return p_inner_w;
        }
        let bounds = read_size_bounds(&self.frame.ext_words, &element);
        if (flags & LAYOUT_WIDTH_PERMILLE) != 0 {
            return bounds.cut_width(calculate_permille_width(p_inner_w, element.width));
        }
        if (flags & LAYOUT_EXPAND_W) != 0 {
            let parent = &self.frame.elements()[element.parent_index as usize];
            if !is_overlay(flags) && hands_out_line_widths(parent.layout_flags) {
                // @INVARIANT A wrap row or a stack with an expanding child handed out the widths of its lines in its own visit
                // of this measure, which comes first, and wrote the width of this child here
                return i64::from(self.scratch[index].inner_w);
            }
            let basis = bounds.calculate_basis(&element);
            if !is_overlay(flags) && basis > 0 && takes_column_width(parent.layout_flags) {
                return calculate_column_width(parent, p_inner_w, basis);
            }
            return bounds.cut_width(basis.max(p_inner_w));
        }
        let pref_w = i64::from(self.intrinsic[index].pref_w);
        // @INVARIANT A picture with no width keeps the width of its pixels past its parent, as an `<img>` does
        if element.width == 0 && !is_pixels(flags) {
            let w = if pref_w > p_inner_w {
                self.calculate_overflowing_width(index, p_inner_w)
            } else {
                pref_w
            };
            return w.max(bounds.min_w);
        }
        pref_w
    }

    #[cold]
    #[inline(never)]
    fn cut_width_to_bounds(&self, index: usize, w: i64) -> i64 {
        read_size_bounds(&self.frame.ext_words, &self.frame.elements()[index]).cut_width(w)
    }

    #[inline(never)]
    fn calculate_root_width(&self, root: &UiElement, viewport_width: i64) -> Option<i32> {
        let flags = root.layout_flags;
        let w = if (flags & LAYOUT_WIDTH_PERMILLE) != 0 {
            calculate_permille_width(viewport_width, root.width)
        } else if root.width == 0 || (flags & LAYOUT_EXPAND_W) != 0 {
            viewport_width
        } else {
            return None;
        };
        let w = clamp_to_px(w);
        if (flags & LAYOUT_HOST_SIZED) == 0 {
            return Some(w);
        }
        Some(clamp_to_px(
            read_size_bounds(&self.frame.ext_words, root).cut_width(i64::from(w)),
        ))
    }

    #[inline(never)]
    fn calculate_root_height(&self, root: &UiElement, viewport_height: i64) -> Option<i32> {
        if root.height != 0 && (root.layout_flags & LAYOUT_EXPAND_H) == 0 {
            return None;
        }
        if (root.layout_flags & LAYOUT_HOST_SIZED) == 0 {
            return Some(clamp_to_px(viewport_height));
        }
        Some(clamp_to_px(
            read_size_bounds(&self.frame.ext_words, root).cut_height(viewport_height),
        ))
    }

    // The guest reads the entry in the logical pixels it writes, with a size that fits the device box after the
    // floor of the conversion and a position and a scroll rounded up, so the scroll and the height reach the content at the
    // end of the page
    fn build_watch_entry(&self, index: usize, placed: PlaceKey) -> WatchEntry {
        let element = &self.frame.elements()[index];
        // A hidden element reads as a box of 0 by 0 out of sight, which wakes the guest once when it hides and once when
        // it shows again, as a `ResizeObserver` and an `IntersectionObserver` do for `display: none`
        if (element.layout_flags & HOST_HIDDEN) != 0 {
            return WatchEntry {
                id: element.id,
                ..WatchEntry::default()
            };
        }
        if (element.layout_flags & LAYOUT_HOST_VIRTUAL) != 0 {
            return self.build_list_watch_entry(index, element, placed);
        }
        let scale_permille = self.frame.scale_permille();
        let node = &self.scratch[index];
        let [pad_top, pad_right, pad_bottom, pad_left] = element.padding.map(i32::from);
        let inner = [node.inner_w, node.inner_h].map(|size| i64::from(size.max(0)));
        let at = (self.frame)
            .find_scroll_record(index)
            .filter(|_| (element.layout_flags & SCROLL_BITS) != 0);
        let record = at.map(|at| self.frame.scroll_containers[at]);
        let pads = [pad_left + pad_right, pad_top + pad_bottom];
        let content = record.map_or([node.w, node.h], |record| self.calculate_scroll_content(&record));
        let offset = record.map_or([0; 2], |record| record.offset);
        let anchor = at.map_or(Anchor::default(), |at| self.frame.scroll_anchors[at]);
        let logical = inner.map(|size| to_logical_size(size, scale_permille));
        let [content_w, content_h] = [HORIZONTAL, VERTICAL].map(|axis| {
            let excess = i64::from((content[axis] - pads[axis]).max(0)) - inner[axis];
            logical[axis] + to_logical_offset(excess, scale_permille)
        });
        let [logical_w, logical_h] = logical;
        let to_offset = |device_px: i32| clamp_to_i32(to_logical_offset(device_px.into(), scale_permille));
        let anchor_offset = if anchor.id == 0 {
            0
        } else {
            let below_top = i64::from(anchor.content_y) - i64::from(offset[1]) - i64::from(pad_top);
            to_offset(clamp_to_i32(below_top))
        };
        WatchEntry {
            id: element.id,
            anchor_id: anchor.id,
            anchor_offset,
            x: to_offset(node.x + pad_left - placed.view_rect.min_x),
            y: to_offset(node.y + pad_top - placed.view_rect.min_y),
            width: logical_w as u32,
            height: logical_h as u32,
            content_width: content_w.max(0) as u32,
            content_height: content_h.max(0) as u32,
            scroll_x: to_offset(offset[0]),
            scroll_y: to_offset(offset[1]),
            dev_inner_width: clamp_to_u16(node.inner_w),
            dev_inner_height: clamp_to_u16(node.inner_h),
            flags: calculate_watch_flags(node.clip_rect),
            ..WatchEntry::default()
        }
    }

    #[cold]
    #[inline(never)]
    fn build_list_watch_entry(&self, index: usize, element: &UiElement, placed: PlaceKey) -> WatchEntry {
        let scale_permille = self.frame.scale_permille();
        let node = &self.scratch[index];
        let [pad_top, _, _, pad_left] = element.padding.map(i32::from);
        let Some(at) = self.frame.find_virtual_list(index) else {
            return WatchEntry::default();
        };
        let list = self.frame.virtual_lists[at];
        let [scroll_y, view_h, port_top] = self.calculate_list_view(&list);
        let to_offset = |device_px: i64| clamp_to_i32(to_logical_offset(device_px, scale_permille));
        let to_size = |device_px: i64| to_logical_size(device_px.max(0), scale_permille);
        let logical_w = to_size(node.inner_w.into()) as u32;
        let logical_h = to_size(view_h);
        let content_h = logical_h + to_logical_offset(i64::from(node.inner_h) - view_h, scale_permille);
        let anchor = (self.frame.find_scroll_record(list.scroller as usize))
            .map(|scroller| self.frame.scroll_anchors[scroller])
            .filter(|anchor| anchor.id != 0 && self.is_descendant_of(anchor.index as usize, index))
            .unwrap_or_default();
        let anchor_offset = if anchor.id == 0 {
            0
        } else {
            to_offset(i64::from(self.scratch[anchor.index as usize].y) - port_top)
        };
        WatchEntry {
            id: element.id,
            anchor_id: anchor.id,
            anchor_offset,
            x: to_offset((node.x + pad_left - placed.view_rect.min_x).into()),
            y: to_offset((node.y + pad_top - placed.view_rect.min_y).into()),
            width: logical_w,
            height: logical_h as u32,
            content_width: logical_w,
            content_height: content_h.max(0) as u32,
            scroll_x: 0,
            scroll_y: to_offset(scroll_y),
            dev_inner_width: clamp_to_u16(node.inner_w),
            dev_inner_height: clamp_to_u16(clamp_to_px(view_h)),
            flags: calculate_watch_flags(node.clip_rect),
            rendered_height: to_size(list.rows_px.into()) as u32,
        }
    }

    fn calculate_list_view(&self, list: &VirtualList) -> [i64; 3] {
        let [_, port_top, _, port_bottom] = self.calculate_scrollport(list.scroller as usize);
        let index = list.index as usize;
        let pad_top = self.frame.elements()[index].padding[0];
        let inner_top = i64::from(self.scratch[index].y) + i64::from(pad_top);
        let [port_top, port_bottom] = [port_top, port_bottom].map(i64::from);
        [port_top - inner_top, (port_bottom - port_top).max(0), port_top]
    }

    fn is_descendant_of(&self, index: usize, ancestor: usize) -> bool {
        let elements = self.frame.elements();
        if index <= ancestor || index >= elements.len() {
            return false;
        }
        let mut at = elements[index].parent_index as usize;
        while at > ancestor {
            at = elements[at].parent_index as usize;
        }
        at == ancestor
    }

    fn is_waking_change(&self, index: usize, entry: &WatchEntry, last: Option<&WatchEntry>) -> bool {
        let Some(last) = last else {
            return true;
        };
        let read_box = |entry: &WatchEntry| {
            let visible = entry.flags & WATCH_FLAG_VISIBLE;
            [
                entry.width,
                entry.height,
                entry.dev_inner_width.into(),
                entry.dev_inner_height.into(),
                visible,
            ]
        };
        if read_box(entry) != read_box(last) {
            return true;
        }
        let element = &self.frame.elements()[index];
        if ((element.layout_flags & WATCH_MASK) >> WATCH_SHIFT) != WATCH_SCROLL {
            return false;
        }
        let unmoved = |entry: &WatchEntry| WatchEntry { x: 0, y: 0, ..*entry };
        if unmoved(entry) == unmoved(last) {
            return false;
        }
        (element.layout_flags & LAYOUT_HOST_VIRTUAL) == 0 || self.is_near_unwritten_rows(index)
    }

    fn is_near_unwritten_rows(&self, index: usize) -> bool {
        let Some(at) = self.frame.find_virtual_list(index) else {
            return false;
        };
        let list = self.frame.virtual_lists[at];
        let [top, h, _] = self.calculate_list_view(&list);
        let [above_h, rows_h] = [list.above_px, list.rows_px].map(i64::from);
        (list.above_h > 0 && top - h / 2 < above_h) || (list.below_h > 0 && top + h + h / 2 > above_h + rows_h)
    }

    // @PERF Stays out of line, so `solve` carries only the decisions. Pass 2 and Pass 3 are two functions because
    // LLVM follows at most 100 uses of `self` to prove that a store into a `Vec` changes no field of `self`. As one
    // function they passed that count and reloaded the pointers and the lengths of `scratch` and `intrinsic` after
    // their stores, and the drag row of the dashboard was 3 % slower
    // @PERF A frame with no element that follows a track runs a loop with no test of the next node, like the loops of
    // `ALIGNS_BASELINES`
    #[inline(never)]
    fn measure_widths<const HAS_CQ: bool>(&mut self, viewport_width: i64, metrics: &mut impl FontMetrics) {
        let n = self.frame.elements.len();
        let mut cq_cursor = 0;
        if HAS_CQ {
            self.frame.holds_cq_lengths = true;
        }
        // @PERF The fit-content of a container that scrolls on x and the columns of a table read the minimum widths,
        // measured here before the loop, so every call of the loop takes `&self` and the loop keeps its registers
        // across them
        if self.min_widths.is_empty() {
            if !self.frame.tables.list.is_empty() {
                cold_path();
                self.measure_min_widths_with_tables(metrics);
            } else if self.frame.has_fit_content {
                cold_path();
                self.measure_min_widths();
            }
        }

        // =========================================================================
        // PASS 2 Final Widths, Parent Bound & `LAYOUT_EXPAND_W` Shares (Forward 0 .. N)
        // =========================================================================
        for i in 0..n {
            let element = self.frame.elements()[i];
            let flags = element.layout_flags;
            let is_permille = (flags & LAYOUT_WIDTH_PERMILLE) != 0;
            let is_expand_w = (flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == LAYOUT_EXPAND_W;
            let intrinsic = self.intrinsic[i];
            self.scratch[i].w = intrinsic.pref_w;
            self.scratch[i].remaining_expand_w_count = intrinsic.expand_w_weight;
            self.scratch[i].used_child_h = 0;
            self.scratch[i].child_line_h = 0;
            self.scratch[i].remaining_expand_h_count = 0;

            if i == 0 {
                // @PERF The root goes by its place in the frame. A reference to the copy of the loop keeps every element of
                // the loop out of the registers, and the dashboard Passes 2..4 measured 3.8 % slower with it, 1.2 % without
                if let Some(w) = self.calculate_root_width(&self.frame.elements()[0], viewport_width) {
                    self.scratch[0].w = w;
                } else if (flags & LAYOUT_HOST_SIZED) != 0 {
                    let w = self.cut_width_to_bounds(0, i64::from(self.scratch[0].w));
                    self.scratch[0].w = clamp_to_px(w);
                }
            } else {
                let p = element.parent_index as usize;
                let p_flags = self.frame.elements()[p].layout_flags;
                let p_inner_w = self.scratch[p].inner_w;
                let width = i32::from(element.width);
                if !is_overlay(flags) && container_mode(p_flags) == CONTAINER_ROW {
                    let count = self.scratch[p].remaining_expand_w_count;
                    if is_expand_w && count > 0 {
                        // @INVARIANT Pass 1 counted the basis of this child in the used width of the row, so the
                        // basis plus the share keeps the sum exact to the pixel and inside the inner width of
                        // the row. In a row in deficit the share is 0 and the free width stays negative for
                        // the fit children after it
                        let share = self.scratch[p].remaining_free_w.max(0) / count as i32;
                        self.scratch[i].w = width + share;
                        self.scratch[p].remaining_free_w -= share;
                        self.scratch[p].remaining_expand_w_count -= 1;
                    } else if (flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) != 0
                        || self.scratch[p].remaining_free_w < 0
                    {
                        // @INVARIANT The row wrote into the `inner_w` of the child in its own visit, which comes
                        // first, the width of every permille child, the width of every expanding child when
                        // `hand_out_expanding_widths` set the count of the row to 0, and in deficit the width
                        // of every child with neither flag. No visit reads the `inner_w` of a node before the
                        // visit of that node writes it below, and a count above 0 sends every expanding child
                        // to the share above
                        self.scratch[i].w = self.scratch[i].inner_w;
                    }
                } else if (flags & LAYOUT_HOST_SIZED) != 0 {
                    let w = self.calculate_bounded_child_width(i, p_inner_w.into());
                    self.scratch[i].w = clamp_to_px(w);
                } else if is_permille {
                    // A permille share is at most the inner width of the parent
                    let w = calculate_permille_width(p_inner_w.into(), element.width);
                    self.scratch[i].w = w as i32;
                } else if is_expand_w {
                    if !is_overlay(flags) && width > 0 && takes_column_width(p_flags) {
                        // A column is at most the inner width of the parent or the width of the card
                        let parent = &self.frame.elements()[p];
                        let w = calculate_column_width(parent, p_inner_w.into(), width.into());
                        self.scratch[i].w = w as i32;
                    } else if !is_overlay(flags) && hands_out_line_widths(p_flags) {
                        // @INVARIANT A wrap row or a stack with an expanding child handed out the widths of its lines in its own
                        // visit of this measure, which comes first, and wrote the width of this child here
                        self.scratch[i].w = self.scratch[i].inner_w;
                    } else {
                        self.scratch[i].w = width.max(p_inner_w);
                    }
                } else if element.width == 0 {
                    // @PERF Only a child wider than a parent that scrolls on x leaves the loop, and every other
                    // child is cut at the inner width of its parent with no branch
                    let w = self.scratch[i].w;
                    self.scratch[i].w = if w > p_inner_w && (p_flags & LAYOUT_SCROLL_X) != 0 {
                        clamp_to_px(self.calculate_overflowing_width(i, p_inner_w.into()))
                    } else {
                        w.min(p_inner_w)
                    };
                }
            }

            let pad_h = i32::from(element.padding[1]) + i32::from(element.padding[3]);
            let inner_w = (self.scratch[i].w - pad_h).max(0);
            self.scratch[i].inner_w = inner_w;
            let inner_w = i64::from(inner_w);
            let total_gaps_w = i64::from(intrinsic.child_count.saturating_sub(1)) * (element.gap as i64);
            let mut used_child_w = i64::from(intrinsic.used_child_w);
            if HAS_CQ && (self.frame.cq_nodes.get(cq_cursor)).is_some_and(|node| node.parent == i as u32) {
                let grown_w = self.scale_cq_children(i, &mut cq_cursor, metrics);
                // A used width cut at the largest `i32` holds for its sign only, so it keeps that sign with no change
                if intrinsic.used_child_w != i32::MAX {
                    used_child_w += grown_w;
                }
            }
            let mut free_w = inner_w - used_child_w - total_gaps_w;
            if is_row_axis(flags) {
                let mode = container_mode(flags);
                if intrinsic.handed_out_child_count > 0 && mode != CONTAINER_WRAP_STACK {
                    free_w -= self.hand_out_permille_widths(i, inner_w);
                    free_w -= self.hand_out_expanding_widths(i, free_w);
                }
                // @INVARIANT The inner width stays at `MAX_PX` or below, so a used width cut at `i32::MAX` leaves the
                // free width negative and the row shrinks its children as it does with the exact sum. The cut sum
                // holds for its sign only, and `hand_out_shrunk_widths` adds the exact used width again
                if mode == CONTAINER_ROW && free_w < 0 {
                    self.hand_out_shrunk_widths(i, used_child_w + free_w);
                } else if mode == CONTAINER_WRAP_GREEDY && self.scratch[i].remaining_expand_w_count > 0 {
                    self.hand_out_line_widths(i, inner_w);
                } else if mode == CONTAINER_WRAP_STACK {
                    free_w = self.decide_stack_lines(i, inner_w, free_w);
                }
            }
            // @INVARIANT The free width keeps its sign, so the fit children of a row in deficit find it negative, and
            // the share and the centering of a row read it through `.max(0)`. A column and a wrap row store a value
            // with no meaning for them, which no visit reads. It is at most the inner width, so only its low
            // side is cut
            self.scratch[i].remaining_free_w = free_w.max(-2 * i64::from(MAX_PX)) as i32;
        }
    }

    // @PERF Stays cold and out of line, so the Pass 2 loop of a frame with elements that follow a track keeps for every other
    // element one test of the parent of the next node
    // @INVARIANT The track of a node is its parent or an ancestor, which wrote its `inner_w` before this call. The parent hands
    // out its widths after it, and every child visits later, so the parent and the child read here the lengths, the preferred
    // width and the minimum width of the current progress. The width of the parent and the rest of the intrinsic nodes stay at
    // full size, so the width of an element never follows the lengths of the children inside it
    #[cold]
    #[inline(never)]
    fn scale_cq_children(&mut self, parent: usize, cursor: &mut usize, metrics: &mut impl FontMetrics) -> i64 {
        let scale_permille = self.frame.scale_permille();
        let is_row = container_mode(self.frame.elements()[parent].layout_flags) == CONTAINER_ROW;
        let mut grown_w = 0;
        while let Some(&node) = self.frame.cq_nodes.get(*cursor)
            && node.parent == parent as u32
        {
            let index = node.index as usize;
            if (self.frame.elements()[index].layout_flags & HOST_HIDDEN) != 0 {
                *cursor += 1;
                continue;
            }
            let track_inner_w = self.scratch[node.source as usize].inner_w.into();
            let progress = calculate_cq_progress(
                to_logical_size(track_inner_w, scale_permille),
                node.track_floor,
                node.track_ceil,
                (node.flags & CQ_LERP_LINEAR) != 0,
            );
            let node = CqNode { progress, ..node };
            self.frame.cq_nodes[*cursor] = node;
            *cursor += 1;
            let font_px_26_6 = node.calculate_font_px_26_6();
            node.calculate_lengths(font_px_26_6)
                .write_into(node.flags, &mut self.frame.elements[index].0);
            self.frame.cq_font_px_26_6[index] = font_px_26_6;
            let element = self.frame.elements()[index];
            let flags = element.layout_flags;
            if !node.moves_width || (flags & LAYOUT_WIDTH_PERMILLE) != 0 {
                continue;
            }
            if element.width != 0 {
                // A width in pixels is the preferred, the basis and the minimum width of its element, as in Pass 1
                if (node.flags & CQ_LERP_WIDTH) != 0 {
                    let bounds = read_size_bounds(&self.frame.ext_words, &element);
                    let pref_w = bounds.cut_width(element.width.into());
                    self.intrinsic[index].pref_w = pref_w as i32;
                    self.min_widths[index].min_w = clamp_to_px(pref_w);
                    if !is_overlay(flags) {
                        grown_w += pref_w - i64::from(node.full_pref_w);
                    }
                }
                continue;
            }
            let fills_width = fills_width_from_parent(&element) && !self.frame.uses_content_width(index, flags);
            let has_text = element.text_len > 0 || is_text_input(flags);
            let text_w = if is_pixels(flags) {
                self.frame.measure_image_content_w(index)
            } else if has_text && !fills_width {
                let size = self.find_text_size(index, metrics);
                i64::from(measure_unwrapped_text(size, self.element_text(index), true).w)
            } else {
                0
            };
            let caret_w = if is_text_input(flags) && !fills_width {
                to_device_size(CARET_WIDTH_PX, scale_permille).into()
            } else {
                0
            };
            let intrinsic = self.intrinsic[index];
            let maxima = self.child_width_maxima[index];
            let pad_h = i64::from(element.padding[1]) + i64::from(element.padding[3]);
            let gaps = i64::from(intrinsic.child_count.saturating_sub(1)) * i64::from(element.gap);
            let child_content_w = if container_mode(flags) == CONTAINER_ROW {
                let expand_extra = i64::from(intrinsic.expand_w_weight) * i64::from(maxima.max_extra_per_weight);
                i64::from(intrinsic.used_child_w) + expand_extra + gaps
            } else if is_row_axis(flags) {
                i64::from(intrinsic.used_child_w) + gaps
            } else {
                i64::from(maxima.max_child_w)
            };
            let bounds = read_size_bounds(&self.frame.ext_words, &element);
            let content_w = child_content_w.max(text_w + caret_w) + pad_h;
            let pref_w = bounds.cut_width(content_w.min(MAX_PX.into()));
            self.intrinsic[index].pref_w = pref_w as i32;
            let is_expand_w = (flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == LAYOUT_EXPAND_W;
            if !is_overlay(flags) && !(is_row && is_expand_w) {
                grown_w += pref_w - i64::from(node.full_pref_w);
            }
            let min_w = if keeps_preferred_width(&element) || self.frame.keeps_whole_lines(index) {
                pref_w
            } else {
                let row_gaps = if container_mode(flags) == CONTAINER_ROW {
                    gaps
                } else {
                    0
                };
                let child_min_w = i64::from(self.min_widths[index].child_min_w) + row_gaps;
                // Runs of a paragraph take their own track progress later, so a paragraph with runs keeps its widest
                // word at full size, which `measure_min_content_in_table` wrote into `child_min_w`.
                let has_runs = self.frame.has_inline_kind(index, PARAGRAPH_ROOT) && intrinsic.first_child != 0;
                let content_min_w = if self.frame.has_table_kind(index, INSIDE_TABLE) && !has_runs {
                    self.measure_min_content_in_table(index, child_min_w, metrics)
                } else {
                    child_min_w
                };
                (content_min_w + pad_h).min(pref_w)
            };
            self.min_widths[index].min_w = clamp_to_px(self.cut_min_width(index, min_w));
        }
        grown_w
    }

    // @PERF A frame with no row on the baseline runs a loop with no test of the cross alignment. One test per element at
    // the top of the loop made the solve of the dashboard 3 % slower, and one in each branch of the rows 2 %
    // @PERF A frame with no element that follows a track measures its text with no test of a font between two whole
    // pixels. The test made the solve of 10,000 cards with a wrapping text 14 % slower
    #[inline(never)]
    fn measure_heights<const ALIGNS_BASELINES: bool, const HAS_CQ: bool>(
        &mut self,
        viewport_height: i64,
        metrics: &mut impl FontMetrics,
    ) {
        let n = self.frame.elements.len();

        // =========================================================================
        // PASS 3 Wrap & Intrinsic Heights (Reverse N - 1 ..= 0)
        // =========================================================================
        if self.frame.inline_kinds.is_empty() {
            self.measure_height_range::<ALIGNS_BASELINES, HAS_CQ>(0..n, metrics);
        } else {
            self.measure_paragraph_heights::<ALIGNS_BASELINES, HAS_CQ>(metrics);
        }

        if let Some(h) = self.calculate_root_height(&self.frame.elements()[0], viewport_height) {
            self.scratch[0].h = h;
            self.update_inner_height(0);
        }
        // @INVARIANT Pass 1 lists every node with `LAYOUT_EXPAND_H` in descending order, so this walk from the end of
        // the list reaches a parent before its expanding children, and a parent without the flag keeps the height
        // Pass 3 gave it
        for position in (0..self.expand_h_indices.len()).rev() {
            let i = self.expand_h_indices[position] as usize;
            let element = self.frame.elements()[i];
            let flags = element.layout_flags;
            if (flags & HOST_HIDDEN) != 0 {
                continue;
            }
            let p = element.parent_index as usize;
            let p_flags = self.frame.elements()[p].layout_flags;
            if !is_overlay(flags) && !is_row_axis(p_flags) {
                if (flags & LAYOUT_SCROLL_Y) != 0 {
                    self.shrink_scroll_panes(p);
                }
                let count = self.scratch[p].remaining_expand_h_count;
                if count > 0 && self.intrinsic[p].handed_out_child_count > 0 {
                    self.hand_out_expanding_heights(p);
                } else if count > 0 {
                    let free_h = i64::from(self.scratch[p].remaining_free_h);
                    let share = free_h / i64::from(count);
                    self.scratch[i].h = clamp_to_px(i64::from(self.scratch[i].h) + share);
                    self.scratch[p].remaining_free_h = clamp_to_px(free_h - share);
                    self.scratch[p].remaining_expand_h_count -= 1;
                }
            } else if ALIGNS_BASELINES && !is_overlay(flags) && is_baseline_row(p_flags) {
                // @INVARIANT A child of a row on the baseline keeps its height, as a flex item on the baseline does, so it ends
                // inside its line and keeps the baseline Pass 3 measured
            } else if is_overlay(flags) || container_mode(p_flags) == CONTAINER_ROW {
                let mut h = i64::from(self.scratch[i].h.max(self.scratch[p].inner_h));
                if (flags & (LAYOUT_HOST_SIZED | LAYOUT_SCROLL_Y)) != 0 {
                    h = self.calculate_stretched_height(i, h);
                }
                self.scratch[i].h = clamp_to_px(h);
            } else if container_mode(p_flags) != CONTAINER_WRAP_MASONRY && self.scratch[p].remaining_expand_h_count > 0
            {
                self.stretch_to_line_heights(p);
            }
            self.update_inner_height(i);
        }
    }

    #[inline(never)]
    fn measure_height_range<const ALIGNS_BASELINES: bool, const HAS_CQ: bool>(
        &mut self,
        range: Range<usize>,
        metrics: &mut impl FontMetrics,
    ) {
        for i in range.rev() {
            let element = self.frame.elements()[i];
            if ALIGNS_BASELINES && is_baseline_row(element.layout_flags) {
                self.measure_child_baselines(i, metrics);
            }

            let h = if element.height > 0 {
                element.height as i64
            } else {
                self.measure_content_height::<ALIGNS_BASELINES, HAS_CQ>(i, &element, false, metrics)
            };
            self.finish_height::<ALIGNS_BASELINES, HAS_CQ>(i, &element, h, metrics);
        }
    }

    #[inline(always)]
    fn finish_height<const ALIGNS_BASELINES: bool, const HAS_CQ: bool>(
        &mut self,
        i: usize,
        element: &UiElement,
        mut h: i64,
        metrics: &mut impl FontMetrics,
    ) {
        let flags = element.layout_flags;
        // @PERF One test sends a box with bounds and a scroll container out of line, so the loop tests no more than it
        // did before the scroll. One test more at the top of this loop made the solve of the dashboard 3 % slower
        if (flags & (LAYOUT_HOST_SIZED | SCROLL_BITS | LAYOUT_HOST_VIRTUAL)) != 0 {
            h = self.measure_bounded_height::<ALIGNS_BASELINES, HAS_CQ>(i, h, metrics);
        }
        let h = h.min(MAX_PX.into()) as i32;
        self.scratch[i].h = h;
        self.update_inner_height(i);

        if i > 0 && (flags & OUT_OF_FLOW) == 0 {
            let p = element.parent_index as usize;
            self.scratch[p].used_child_h = (self.scratch[p].used_child_h + h).min(MAX_PX);
            self.scratch[p].child_line_h = self.scratch[p].child_line_h.max(h);
            if (flags & LAYOUT_EXPAND_H) != 0 {
                self.scratch[p].remaining_expand_h_count += 1;
            }
        }
    }

    // The content of the element `index` with its paddings. Pass 1 counts the lines of an unwrapped text only for an element
    // with no height, so a scroll container with a height counts them here with `counts_lines`
    #[inline(always)]
    fn measure_content_height<const ALIGNS_BASELINES: bool, const HAS_CQ: bool>(
        &mut self,
        i: usize,
        element: &UiElement,
        counts_lines: bool,
        metrics: &mut impl FontMetrics,
    ) -> i64 {
        let flags = element.layout_flags;
        let mode = container_mode(flags);
        let pad_v = (element.padding[0] as i64) + (element.padding[2] as i64);
        let gap = element.gap as i64;
        let inner_w = i64::from(self.scratch[i].inner_w);
        let child_content_h = if mode == CONTAINER_WRAP_MASONRY {
            self.place_masonry_children(i, 0, 0)
        } else if breaks_greedy_lines(flags) {
            let line_gap = read_line_gap(&self.frame.ext_words, &self.frame.elements()[i]);
            let mut wrapped_h = 0;
            let mut line_start = self.intrinsic[i].first_child;
            while line_start != 0 {
                let line = self.measure_greedy_line::<ALIGNS_BASELINES>(i, line_start, inner_w, gap);
                wrapped_h += line.h + line_gap;
                line_start = line.next_line_start;
            }
            (wrapped_h - line_gap).max(0)
        } else if mode == CONTAINER_ROW {
            i64::from(self.scratch[i].child_line_h)
        } else if mode == CONTAINER_WRAP_STACK {
            self.measure_stack_height(i)
        } else {
            let child_count = self.intrinsic[i].child_count;
            let gaps = i64::from(child_count.saturating_sub(1)) * gap;
            i64::from(self.scratch[i].used_child_h) + gaps
        };
        // The `text_len` of a picture counts its bytes, and `measure_bounded_height` gives a picture its height
        let text_h = if is_pixels(flags) {
            0
        } else if element.text_len > 0 || is_text_input(flags) {
            let size = if HAS_CQ {
                self.find_text_size(i, metrics)
            } else {
                metrics.find_size(resolve_font_size(element.font_size))
            };
            let lines = if (flags & LAYOUT_TEXT_WRAP) != 0 {
                count_text_lines(self.element_text(i), size, Some(inner_w))
            } else if counts_lines {
                count_text_lines(self.element_text(i), size, None)
            } else {
                i64::from(self.intrinsic[i].text_lines)
            };
            lines * i64::from(size.line_height())
        } else {
            0
        };
        child_content_h.max(text_h) + pad_v
    }

    #[inline(always)]
    fn update_inner_height(&mut self, index: usize) {
        let element = &self.frame.elements()[index];
        let pad_v = i32::from(element.padding[0]) + i32::from(element.padding[2]);
        let inner_h = (self.scratch[index].h - pad_v).max(0);
        self.scratch[index].inner_h = inner_h;
        let child_count = self.intrinsic[index].child_count;
        let total_gaps_h = i64::from(child_count.saturating_sub(1)) * (element.gap as i64);
        let used_child_h = i64::from(self.scratch[index].used_child_h);
        self.scratch[index].remaining_free_h = (i64::from(inner_h) - used_child_h - total_gaps_h).max(0) as i32;
    }

    #[cold]
    #[inline(never)]
    fn mark_compactable(&mut self) {
        let elements = self.frame.elements();
        let marks = &mut self.compact.marks;
        marks.clear();
        marks.resize(elements.len(), 0);
        // @INVARIANT Pass 2 keeps the sums of the intrinsic nodes at full size and adds the growth of `scale_cq_children` at
        // the visit of the parent, so a walk at the visit of a row never rebuilds the sums of a node with lengths of a track
        // or of a parent of one
        for node in &self.frame.cq_nodes {
            marks[node.index as usize] |= MARK_CQ_BOUNDARY;
            marks[node.parent as usize] |= MARK_CQ_BOUNDARY;
        }
        for &optional in &self.frame.optionals {
            let mut index = optional as usize;
            marks[index] |= MARK_OPTIONAL | MARK_COMPACTABLE;
            while index != 0 {
                let parent = elements[index].parent_index as usize;
                marks[parent] |= MARK_HAS_COMPACTABLE_CHILD;
                if (marks[parent] & (MARK_COMPACTABLE | MARK_CQ_BOUNDARY)) != 0
                    || is_compact_boundary(&elements[parent], parent)
                    || self.frame.has_table_kind(parent, TABLE)
                {
                    break;
                }
                marks[parent] |= MARK_COMPACTABLE;
                index = parent;
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn restore_compacted(&mut self) {
        self.roll_back_compaction(0, 0);
        for &index in &self.compact.solve_marked {
            self.compact.marks[index as usize] &= !(MARK_COMPACTED | MARK_NO_GAIN | MARK_MIN_DONE);
        }
        self.compact.solve_marked.clear();
    }

    // The width the children of `row` have once its optional elements are hidden, or `None` when they fit, after it gave
    // every child its width
    #[cold]
    #[inline(never)]
    fn compact_deficit_row(&mut self, row: usize, children_w: i64) -> Option<i64> {
        if !self.compact_row(row, false) {
            return Some(children_w);
        }
        let node = self.intrinsic[row];
        let gap = i64::from(self.frame.elements()[row].gap);
        let inner_w = i64::from(self.scratch[row].inner_w);
        let used_w = i64::from(node.used_child_w);
        let mut free_w = inner_w - used_w - i64::from(node.child_count.saturating_sub(1)) * gap;
        if node.handed_out_child_count > 0 {
            free_w -= self.hand_out_permille_widths(row, inner_w);
        }
        if free_w < 0 {
            return Some(used_w + free_w);
        }
        let handed_w = self.hand_out_expanding_space(row, free_w);
        let mut child = node.first_child as usize;
        while child != 0 {
            let flags = self.frame.elements()[child].layout_flags;
            if (flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == 0 {
                self.scratch[child].inner_w = self.intrinsic[child].pref_w;
            }
            child = self.intrinsic[child].next_sibling as usize;
        }
        self.compact.fixups.push(CompactFixup {
            row: row as u32,
            free_w: clamp_to_px(free_w - handed_w),
        });
        None
    }

    #[cold]
    #[inline(never)]
    fn apply_compact_fixups(&mut self) {
        for fixup in &self.compact.fixups {
            self.scratch[fixup.row as usize].remaining_free_w = fixup.free_w;
        }
        self.compact.fixups.clear();
    }

    #[inline(never)]
    fn calculate_compacted_free_width(&mut self, stack: usize, inner_w: i64) -> i64 {
        let node = self.intrinsic[stack];
        if (node.expand_w_weight | node.handed_out_child_count) != 0 {
            return self.hand_out_stack_widths(stack, inner_w);
        }
        let gap = i64::from(self.frame.elements()[stack].gap);
        inner_w - i64::from(node.used_child_w) - i64::from(node.child_count.saturating_sub(1)) * gap
    }

    // A row that a shrink to the minimum widths does not fit walks again, and a nested node of that walk also stays compacted
    // when hiding its optional elements lowers its minimum width alone
    // @INVARIANT The second walk does not lower a preferred width that the first walk left, so the used width of the row stays
    #[cold]
    #[inline(never)]
    fn compact_min_widths(&mut self, row: usize, room_w: i64) -> i64 {
        if !self.compact_row(row, true) {
            return room_w;
        }
        let mut room_w = 0;
        let mut child = self.intrinsic[row].first_child as usize;
        while child != 0 {
            if (self.frame.elements()[child].layout_flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == 0 {
                room_w += i64::from(self.intrinsic[child].pref_w) - i64::from(self.min_widths[child].min_w);
            }
            child = self.intrinsic[child].next_sibling as usize;
        }
        room_w
    }

    #[cold]
    #[inline(never)]
    fn compact_row(&mut self, row: usize, counts_min_gain: bool) -> bool {
        let mark = self.compact.marks[row];
        // The Pass 2 loop walks the minimum widths of a row once, so a row that the walk of an outer row rolled back walks
        // its own minimum widths, and its children that walk already finished stay out of it
        let done = if counts_min_gain { 0 } else { MARK_COMPACTED };
        if (mark & MARK_HAS_COMPACTABLE_CHILD) == 0
            || (mark & done) != 0
            || (self.frame.elements()[row].layout_flags & HOST_HIDDEN) != 0
        {
            return false;
        }
        if self.min_widths.is_empty() {
            self.measure_min_widths();
        }
        let undo_mark = self.compact.undo.len();
        let hidden_mark = self.compact.hidden.len();
        let mut visits = mem::take(&mut self.compact.visits);
        visits.clear();
        visits.push(self.start_compact_visit(row));
        let skipped = if counts_min_gain {
            MARK_MIN_DONE
        } else {
            MARK_COMPACTED | MARK_NO_GAIN
        };
        while let Some(&top) = visits.last() {
            let mut visit = top;
            let child = visit.next_child as usize;
            if child == 0 {
                visits.pop();
                self.finish_compact_visit(&visit, visits.is_empty(), counts_min_gain);
                if let Some(parent) = visits.last_mut() {
                    self.add_visible_child(parent, visit.node as usize);
                }
                continue;
            }
            visit.next_child = self.intrinsic[child].next_sibling;
            let child_mark = self.compact.marks[child];
            let last = visits.len() - 1;
            if (child_mark & MARK_OPTIONAL) != 0 {
                self.hide_subtree(child);
                visits[last] = visit;
            } else if (child_mark & (MARK_COMPACTABLE | skipped)) == MARK_COMPACTABLE {
                visits[last] = visit;
                visits.push(self.start_compact_visit(child));
            } else {
                self.add_visible_child(&mut visit, child);
                visits[last] = visit;
            }
        }
        self.compact.visits = visits;
        self.compact.undo.len() != undo_mark || self.compact.hidden.len() != hidden_mark
    }

    #[inline(never)]
    fn start_compact_visit(&self, node: usize) -> CompactVisit {
        CompactVisit {
            node: node as u32,
            next_child: self.intrinsic[node].first_child,
            undo_mark: self.compact.undo.len() as u32,
            hidden_mark: self.compact.hidden.len() as u32,
            ..CompactVisit::default()
        }
    }

    #[inline(never)]
    fn add_visible_child(&mut self, visit: &mut CompactVisit, child: usize) {
        let last = visit.last_visible as usize;
        if last == 0 {
            visit.first_visible = child as u32;
        } else if self.intrinsic[last].next_sibling != child as u32 {
            self.log_compact_undo(last);
            self.intrinsic[last].next_sibling = child as u32;
        }
        visit.last_visible = child as u32;
        visit.visible_count += 1;
        let parent_flags = self.frame.elements()[visit.node as usize].layout_flags;
        let element = self.frame.elements()[child];
        let pref_w = i64::from(self.intrinsic[child].pref_w);
        let min_w = i64::from(self.min_widths[child].min_w);
        if is_expanding_w(&element) && container_mode(parent_flags) == CONTAINER_ROW {
            let basis = read_size_bounds(&self.frame.ext_words, &element).calculate_basis(&element);
            visit.used_w += basis;
            visit.min_sum_w += if self.frame.is_in_table(child) {
                basis.max(min_w)
            } else {
                basis
            };
        } else {
            visit.used_w += pref_w;
            visit.min_sum_w += min_w;
        }
        visit.max_w = visit.max_w.max(pref_w);
        visit.min_max_w = visit.min_max_w.max(min_w);
    }

    #[inline(never)]
    fn finish_compact_visit(&mut self, visit: &CompactVisit, is_deciding_row: bool, counts_min_gain: bool) {
        let node = visit.node as usize;
        let last = visit.last_visible as usize;
        if last != 0 && self.intrinsic[last].next_sibling != 0 {
            self.log_compact_undo(last);
            self.intrinsic[last].next_sibling = 0;
        }
        let is_changed = self.compact.undo.len() != visit.undo_mark as usize
            || self.compact.hidden.len() != visit.hidden_mark as usize;
        let no_gain = if counts_min_gain { MARK_MIN_DONE } else { MARK_NO_GAIN };
        if !is_changed {
            if !is_deciding_row {
                self.mark_compact_result(node, no_gain);
            }
            return;
        }
        let element = self.frame.elements()[node];
        let flags = element.layout_flags;
        let is_row = container_mode(flags) == CONTAINER_ROW;
        let old = self.intrinsic[node];
        let gaps = i64::from(visit.visible_count.saturating_sub(1)) * i64::from(element.gap);
        let pad_h = i64::from(element.padding[1]) + i64::from(element.padding[3]);
        let content_w = if is_row {
            let max_extra_per_weight = self.child_width_maxima[node].max_extra_per_weight;
            let expand_extra = i64::from(old.expand_w_weight) * i64::from(max_extra_per_weight);
            visit.used_w + expand_extra + gaps
        } else if is_row_axis(flags) {
            visit.used_w + gaps
        } else {
            visit.max_w
        };
        let bounds = read_size_bounds(&self.frame.ext_words, &element);
        let pref_w = bounds.cut_width((content_w + pad_h).min(MAX_PX.into()));
        if !is_deciding_row && !counts_min_gain && pref_w >= i64::from(old.pref_w) {
            self.roll_back_compaction(visit.undo_mark as usize, visit.hidden_mark as usize);
            self.mark_compact_result(node, MARK_NO_GAIN);
            return;
        }
        self.log_compact_undo(node);
        self.intrinsic[node].first_child = visit.first_visible;
        self.intrinsic[node].child_count = visit.visible_count;
        self.intrinsic[node].used_child_w = visit.used_w.min(i32::MAX.into()) as i32;
        if is_deciding_row {
            return;
        }
        let child_min_w = if is_row { visit.min_sum_w } else { visit.min_max_w };
        self.intrinsic[node].pref_w = pref_w as i32;
        self.child_width_maxima[node].max_child_w = clamp_to_px(visit.max_w);
        let row_gaps = if is_row { gaps } else { 0 };
        let mut min_w = (child_min_w + row_gaps + pad_h).min(pref_w);
        if (flags & (LAYOUT_HOST_SIZED | LAYOUT_SCROLL_X)) != 0 {
            min_w = self.cut_min_width(node, min_w);
        }
        if pref_w >= i64::from(old.pref_w) && min_w >= i64::from(self.min_widths[node].min_w) {
            self.roll_back_compaction(visit.undo_mark as usize, visit.hidden_mark as usize);
            self.mark_compact_result(node, MARK_MIN_DONE);
            return;
        }
        self.min_widths[node] = MinWidthNode {
            min_w: clamp_to_px(min_w),
            child_min_w: clamp_to_px(child_min_w),
        };
        let compacted = if counts_min_gain {
            MARK_COMPACTED | MARK_MIN_DONE
        } else {
            MARK_COMPACTED
        };
        self.mark_compact_result(node, compacted);
    }

    // @INVARIANT The elements of a subtree follow its root in tree order, overlays and top layers included, which the
    // intrinsic nodes do not link. A visit records only the bits it sets, so its roll back keeps the bits of a visit it
    // holds
    #[inline(never)]
    fn hide_subtree(&mut self, root: usize) {
        let end = find_subtree_end(self.frame.elements(), root);
        for index in root..end {
            let flags = &mut self.frame.elements[index].0.layout_flags;
            if (*flags & HOST_HIDDEN) == 0 {
                *flags |= HOST_HIDDEN;
                self.compact.hidden.push(index as u32);
            }
        }
    }

    // @PERF A drain hands its drop a pointer into `self`, which LLVM reads as `self` escaping from every caller up to
    // `measure_widths`, and the Pass 2 loop of a frame with a track loaded `scratch` again after every store, 395 instructions
    // against 622. Popping one entry at a time keeps the loop as it was
    #[inline(never)]
    fn roll_back_compaction(&mut self, undo_mark: usize, hidden_mark: usize) {
        // The oldest copy of a node goes back last, so the node and its mark end as they were before the step
        while self.compact.undo.len() > undo_mark
            && let Some(undo) = self.compact.undo.pop()
        {
            let index = undo.index as usize;
            self.intrinsic[index] = undo.intrinsic;
            self.child_width_maxima[index] = undo.maxima;
            self.min_widths[index] = undo.min;
            self.compact.marks[index] = undo.mark;
        }
        while self.compact.hidden.len() > hidden_mark
            && let Some(index) = self.compact.hidden.pop()
        {
            self.frame.elements[index as usize].0.layout_flags &= !HOST_HIDDEN;
        }
    }

    #[inline(never)]
    fn log_compact_undo(&mut self, index: usize) {
        self.compact.undo.push(CompactUndo {
            index: index as u32,
            intrinsic: self.intrinsic[index],
            maxima: self.child_width_maxima[index],
            min: self.min_widths[index],
            mark: self.compact.marks[index],
        });
    }

    #[inline(never)]
    fn mark_compact_result(&mut self, node: usize, mark: u8) {
        self.compact.marks[node] |= mark;
        self.compact.solve_marked.push(node as u32);
    }

    // @PERF Stays cold and out of line, so the Pass 2 loop keeps its registers and its stack frame for the rows that
    // hand out no width, the lesson of `emit_image_primitives` in Pass 4
    #[cold]
    #[inline(never)]
    fn hand_out_permille_widths(&mut self, row: usize, inner_w: i64) -> i64 {
        let mut shared = RunningShare::new(inner_w, MAX_PERMILLE.into());
        // Keep `handed_w` in `i64` because many permille children can sum past `i32`.
        let mut handed_w = 0;
        let mut child = self.intrinsic[row].first_child as usize;
        while child != 0 {
            let element = self.frame.elements()[child];
            if (element.layout_flags & LAYOUT_WIDTH_PERMILLE) != 0 {
                let share = shared.take(element.width.min(MAX_PERMILLE).into());
                let width = read_size_bounds(&self.frame.ext_words, &element).cut_width(share);
                self.scratch[child].inner_w = clamp_to_px(width);
                handed_w += width;
            }
            child = self.intrinsic[child].next_sibling as usize;
        }
        handed_w
    }

    #[cold]
    #[inline(never)]
    fn hand_out_expanding_widths(&mut self, row: usize, free_w: i64) -> i64 {
        let mut is_shared_apart = false;
        let mut child = self.intrinsic[row].first_child as usize;
        while child != 0 && !is_shared_apart {
            let element = &self.frame.elements()[child];
            let (bounds, [w_weight, _]) = read_bounds_and_weights(&self.frame.ext_words, element);
            is_shared_apart = is_expanding_w(element) && (bounds.has_width_bound() || w_weight > 1);
            child = self.intrinsic[child].next_sibling as usize;
        }
        if !is_shared_apart {
            return 0;
        }
        self.hand_out_expanding_space(row, free_w.max(0))
    }

    // The expanding children of `row` share `free_w` by their weights up to their `max_w`, each from its basis, and the loop
    // of Pass 2 does not hand out their widths again
    #[cold]
    #[inline(never)]
    fn hand_out_expanding_space(&mut self, row: usize, free_w: i64) -> i64 {
        let handed_w = self.hand_out_free_space(
            self.intrinsic[row].first_child as usize,
            0,
            free_w,
            |solver, child| {
                let element = &solver.frame.elements()[child];
                if !is_expanding_w(element) {
                    return None;
                }
                let (bounds, [w_weight, _]) = read_bounds_and_weights(&solver.frame.ext_words, element);
                let basis = bounds.calculate_basis(element);
                let room = if bounds.max_w == i64::MAX {
                    free_w
                } else {
                    bounds.max_w.max(basis) - basis
                };
                Some((room, w_weight))
            },
            |solver, child, share| {
                let element = &solver.frame.elements()[child];
                let basis = read_size_bounds(&solver.frame.ext_words, element).calculate_basis(element);
                solver.scratch[child].inner_w = clamp_to_px(basis + share);
            },
        );
        self.scratch[row].remaining_expand_w_count = 0;
        handed_w
    }

    // @INVARIANT Every child ends at least as wide as its basis, and the widths of a line of two or more children add
    // up to at most `inner_w`, so `measure_wrap_line` finds these lines again from the final widths in Pass 3
    // and in `place_elements`
    #[cold]
    #[inline(never)]
    fn hand_out_line_widths(&mut self, row: usize, inner_w: i64) {
        let gap = i64::from(self.frame.elements()[row].gap);
        let mut line_start = self.intrinsic[row].first_child as usize;
        let mut next_basis = (line_start != 0).then(|| self.write_line_basis(line_start, inner_w, true));
        while let Some(mut line_w) = next_basis.take() {
            let mut next_line_start = self.intrinsic[line_start].next_sibling as usize;
            while next_line_start != 0 {
                let basis = self.write_line_basis(next_line_start, inner_w, true);
                if line_w + gap + basis > inner_w {
                    next_basis = Some(basis);
                    break;
                }
                line_w += gap + basis;
                next_line_start = self.intrinsic[next_line_start].next_sibling as usize;
            }
            let free = (inner_w - line_w).max(0);
            if free > 0 {
                self.hand_out_line_free_space(line_start, next_line_start, free);
            }
            line_start = next_line_start;
        }
    }

    // @INVARIANT With no child that expands or takes thousandths every child ends at its preferred width, cut at the inner width
    // when it alone passes it, so the sign of the free width decides the stack as the sum of the final widths does. Pass 2
    // writes the decision for every stack in every solve before Pass 3 reads it
    // @PERF Stays cold and out of line, so the Pass 2 loop keeps its registers for the elements that are no stack
    #[cold]
    #[inline(never)]
    fn decide_stack_lines(&mut self, stack: usize, inner_w: i64, free_w: i64) -> i64 {
        let IntrinsicNode {
            expand_w_weight,
            handed_out_child_count,
            ..
        } = self.intrinsic[stack];
        let free_w = if (expand_w_weight | handed_out_child_count) != 0 {
            self.hand_out_stack_widths(stack, inner_w)
        } else {
            free_w
        };
        let is_compacted = free_w < 0 && !self.frame.optionals.is_empty() && self.compact_row(stack, false);
        let child_count = self.intrinsic[stack].child_count;
        let free_w = if is_compacted {
            self.calculate_compacted_free_width(stack, inner_w)
        } else {
            free_w
        };
        let is_stacked = child_count > 1 && free_w < 0;
        self.scratch[stack].is_stacked = is_stacked;
        if is_stacked { free_w } else { free_w.max(0) }
    }

    // @INVARIANT A stack holds every child on one line when their bases and gaps fit its inner width, and each child alone on
    // a line when they do not, so Pass 3 and place find every line from the decision with no walk over the final widths. The
    // free width left on the one line goes back for the alignment of that line
    fn hand_out_stack_widths(&mut self, stack: usize, inner_w: i64) -> i64 {
        let gap = i64::from(self.frame.elements()[stack].gap);
        let first = self.intrinsic[stack].first_child as usize;
        let child_count = self.intrinsic[stack].child_count;
        let mut line_w = i64::from(child_count.saturating_sub(1)) * gap;
        let mut child = first;
        while child != 0 {
            line_w += self.write_line_basis(child, inner_w, false);
            child = self.intrinsic[child].next_sibling as usize;
        }
        let free = inner_w - line_w;
        if free >= 0 || child_count <= 1 {
            return free - self.hand_out_line_free_space(first, 0, free.max(0));
        }
        let mut child = first;
        while child != 0 {
            let next = self.intrinsic[child].next_sibling as usize;
            let flags = self.frame.elements()[child].layout_flags;
            if (flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == LAYOUT_EXPAND_W {
                let free = (inner_w - i64::from(self.scratch[child].inner_w)).max(0);
                self.hand_out_line_free_space(child, next, free);
            }
            child = next;
        }
        free
    }

    // The free width of a line goes to its expanding children by their weights, each up to its `max_w`, on top of the basis
    // that waits in its `inner_w`
    fn hand_out_line_free_space(&mut self, line_start: usize, line_end: usize, free: i64) -> i64 {
        self.hand_out_free_space(
            line_start,
            line_end,
            free,
            |solver, child| {
                let element = &solver.frame.elements()[child];
                if (element.layout_flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) != LAYOUT_EXPAND_W {
                    return None;
                }
                let (SizeBounds { max_w, .. }, [w_weight, _]) =
                    read_bounds_and_weights(&solver.frame.ext_words, element);
                let basis = i64::from(solver.scratch[child].inner_w);
                let room = if max_w == i64::MAX {
                    free
                } else {
                    max_w.max(basis) - basis
                };
                Some((room, w_weight))
            },
            |solver, child, share| {
                let w = i64::from(solver.scratch[child].inner_w) + share;
                solver.scratch[child].inner_w = clamp_to_px(w);
            },
        )
    }

    // The basis of an expanding child waits in its `inner_w` for the share of its line, so a line with no free width
    // leaves every such child at its basis
    fn write_line_basis(&mut self, child: usize, inner_w: i64, fills_line: bool) -> i64 {
        let element = self.frame.elements()[child];
        let flags = element.layout_flags;
        if (flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) != LAYOUT_EXPAND_W {
            return self.calculate_bounded_child_width(child, inner_w);
        }
        let bounds = read_size_bounds(&self.frame.ext_words, &element);
        // @INVARIANT Only paragraphs, text inputs, and wrapping or ellipsized text use full line width as their basis,
        // matching Pass 1 measuring zero text width for them. A row that wraps starts at the width of its content like
        // any other container.
        // In a stack they start at their preferred width and take the free width of the one line, so a button beside a field
        // stays on its line until the `min_w` of the field passes the room
        let fills_width = fills_width_from_parent(&element) || container_mode(flags) == CONTAINER_PARAGRAPH;
        let pref_w = i64::from(self.intrinsic[child].pref_w);
        let basis = if element.width > 0 || bounds.min_w > 0 {
            bounds.calculate_basis(&element)
        } else if fills_width && fills_line {
            inner_w.min(bounds.max_w)
        } else if pref_w > inner_w {
            self.calculate_overflowing_width(child, inner_w)
        } else {
            pref_w
        };
        let basis = self.clamp_to_column_min_w(child, basis);
        self.scratch[child].inner_w = clamp_to_px(basis);
        basis
    }

    // @INVARIANT The walk reaches the first expanding child of the column before the others, so every share lands
    // before any of them computes its inner height
    #[cold]
    #[inline(never)]
    fn hand_out_expanding_heights(&mut self, column: usize) {
        let free = i64::from(self.scratch[column].remaining_free_h);
        let handed_h = self.hand_out_free_space(
            self.intrinsic[column].first_child as usize,
            0,
            free,
            |solver, child| {
                let element = &solver.frame.elements()[child];
                if (element.layout_flags & LAYOUT_EXPAND_H) == 0 {
                    return None;
                }
                let (SizeBounds { max_h, .. }, [_, h_weight]) =
                    read_bounds_and_weights(&solver.frame.ext_words, element);
                let h = i64::from(solver.scratch[child].h);
                let room = if max_h == i64::MAX { free } else { max_h.max(h) - h };
                Some((room, h_weight))
            },
            |solver, child, share| {
                let h = i64::from(solver.scratch[child].h) + share;
                solver.scratch[child].h = clamp_to_px(h);
            },
        );
        self.scratch[column].remaining_expand_h_count = 0;
        self.scratch[column].remaining_free_h = clamp_to_px(free - handed_h);
    }

    // @INVARIANT Pass 3 reaches a row after every child of it, so the heights and the inner boxes of the children are final
    // here, and the line height of the children it keeps takes the baselines in
    #[cold]
    #[inline(never)]
    fn measure_child_baselines(&mut self, row: usize, metrics: &mut impl FontMetrics) {
        let flags = self.frame.elements()[row].layout_flags;
        let n = self.frame.elements.len();
        if self.baselines.len() < n {
            self.baselines.resize(n, 0);
        }
        let first = self.intrinsic[row].first_child;
        let mut child = first;
        while child != 0 {
            let index = child as usize;
            self.write_baseline(index, metrics);
            child = self.intrinsic[index].next_sibling;
        }
        if first != 0 && !breaks_greedy_lines(flags) {
            self.scratch[row].child_line_h = clamp_to_px(self.measure_baseline_line(first, 0).h());
        }
    }

    fn write_baseline(&mut self, index: usize, metrics: &mut impl FontMetrics) {
        let baseline = self.find_first_baseline(index, metrics);
        self.baselines[index] = clamp_to_px(baseline.unwrap_or(self.scratch[index].h.into()));
    }

    fn find_first_baseline(&self, index: usize, metrics: &mut impl FontMetrics) -> Option<i64> {
        let mut index = index;
        let mut top = 0;
        loop {
            let element = &self.frame.elements()[index];
            let flags = element.layout_flags;
            top += i64::from(element.padding[0]);
            if container_mode(flags) == CONTAINER_PARAGRAPH {
                return Some(top + self.find_paragraph_baseline(index)?);
            }
            if (element.text_len > 0 || is_text_input(flags)) && !is_pixels(flags) {
                let node = &self.scratch[index];
                let [inner_w, inner_h] = [node.inner_w, node.inner_h].map(i64::from);
                let size = self.find_text_size(index, metrics);
                let text = self.element_text(index);
                let line_h = i64::from(size.line_height());
                let max_lines = calculate_max_lines(element.font_size, inner_h, line_h);
                let text_top = calculate_text_top(text, size, flags, inner_w, inner_h, max_lines);
                return Some(top + text_top + i64::from(size.ascent()));
            }
            let first = self.intrinsic[index].first_child;
            if first == 0 {
                return None;
            }
            if is_baseline_row(flags) {
                let line_end = self.find_first_line_end(index, first);
                return Some(top + self.measure_baseline_line(first, line_end).baseline);
            }
            index = first as usize;
        }
    }

    fn find_first_line_end(&self, row: usize, first: u32) -> u32 {
        let element = &self.frame.elements()[row];
        match container_mode(element.layout_flags) {
            CONTAINER_WRAP_GREEDY | CONTAINER_WRAP_COLUMNS => {
                let inner_w = i64::from(self.scratch[row].inner_w);
                let gap = i64::from(element.gap);
                measure_wrap_line(&self.scratch, &self.intrinsic, first, inner_w, gap).next_line_start
            }
            CONTAINER_WRAP_STACK if self.scratch[row].is_stacked => self.intrinsic[first as usize].next_sibling,
            _ => 0,
        }
    }

    fn measure_baseline_line(&self, line_start: u32, line_end: u32) -> BaselineLine {
        let mut line = BaselineLine {
            baseline: 0,
            depth: i64::MIN,
        };
        let mut child = line_start;
        while child != line_end {
            let index = child as usize;
            let baseline = i64::from(self.baselines[index]);
            line.baseline = line.baseline.max(baseline);
            line.depth = line.depth.max(i64::from(self.scratch[index].h) - baseline);
            child = self.intrinsic[index].next_sibling;
        }
        line
    }

    // A wrapping row with `ALIGN_BASELINE` makes each line as tall as its baselines need, so Pass 3, the stretch and place
    // measure its lines through here
    fn measure_greedy_line<const ALIGNS_BASELINES: bool>(
        &self,
        row: usize,
        line_start: u32,
        inner_w: i64,
        gap: i64,
    ) -> WrapLine {
        let mut line = measure_wrap_line(&self.scratch, &self.intrinsic, line_start, inner_w, gap);
        if ALIGNS_BASELINES && (self.frame.elements()[row].layout_flags & CROSS_ALIGN_MASK) == BASELINE_CROSS {
            line.h = self.measure_baseline_line(line_start, line.next_line_start).h();
        }
        line
    }

    // @INVARIANT The cursor of a row on the baseline runs on its baseline, and each child sits with its baseline on it.
    // The first child moves the cursor down from the top of the inner box, and place sets the cursor again for each solve
    #[cold]
    #[inline(never)]
    fn place_on_row_baseline(&mut self, index: usize, row: usize) -> i32 {
        if index as u32 == self.intrinsic[row].first_child {
            let baseline = self.measure_baseline_line(index as u32, 0).baseline;
            let cursor_y = i64::from(self.scratch[row].cursor_y) + baseline;
            self.scratch[row].cursor_y = cursor_y.min(MAX_PX.into()) as i32;
        }
        -self.baselines[index]
    }

    // @INVARIANT On a line of a wrapping row with `ALIGN_BASELINE` the cursor runs on the baseline of the line and the line
    // height of the row keeps the depth below it, so the next line starts below the deepest child of this one. The depth
    // is below 0 when every child of the line ends above its baseline, and the line still ends where Pass 3 measured it
    #[cold]
    #[inline(never)]
    fn start_baseline_line(&mut self, row: usize, line_start: u32, line_end: u32) {
        let line = self.measure_baseline_line(line_start, line_end);
        let node = &mut self.scratch[row];
        node.cursor_y = (i64::from(node.cursor_y) + line.baseline).min(MAX_PX.into()) as i32;
        node.line_max_h = line.depth.clamp(-i64::from(MAX_PX), MAX_PX.into()) as i32;
    }

    // @PERF Stays cold and out of line, so the Pass 3 loop keeps its registers for the elements that are no stack
    #[cold]
    #[inline(never)]
    fn measure_stack_height(&self, stack: usize) -> i64 {
        let node = &self.scratch[stack];
        if !node.is_stacked {
            return i64::from(node.child_line_h);
        }
        let line_gap = read_line_gap(&self.frame.ext_words, &self.frame.elements()[stack]);
        let line_gaps = i64::from(self.intrinsic[stack].child_count.saturating_sub(1)) * line_gap;
        i64::from(node.used_child_h) + line_gaps
    }

    // @PERF Runs in the walk after Pass 3 at the first child of the row that expands in height, so the Pass 3 loop
    // pays nothing for it. A test in the loop kept the masked flags of every element alive and cost a store and a
    // reload per element
    // @INVARIANT The walk reaches the first child of the row that expands in height before the others and before any
    // of their descendants, so every stretch lands before any of them computes its inner height, and this helper
    // computes no inner height
    // @INVARIANT A child alone on a line is as tall as its line, so a stack of one child per line stretches nothing
    #[cold]
    #[inline(never)]
    fn stretch_to_line_heights(&mut self, row: usize) {
        let row_element = self.frame.elements()[row];
        let gap = i64::from(row_element.gap);
        let inner_w = i64::from(self.scratch[row].inner_w);
        let first = self.intrinsic[row].first_child;
        self.scratch[row].remaining_expand_h_count = 0;
        if container_mode(row_element.layout_flags) == CONTAINER_WRAP_STACK {
            if !self.scratch[row].is_stacked {
                let line_h = i64::from(self.scratch[row].child_line_h);
                self.stretch_line(first, 0, line_h);
            }
            return;
        }
        let mut child = first;
        while child != 0 {
            let line = self.measure_greedy_line::<true>(row, child, inner_w, gap);
            self.stretch_line(child, line.next_line_start, line.h);
            child = line.next_line_start;
        }
    }

    fn stretch_line(&mut self, line_start: u32, line_end: u32, line_h: i64) {
        let mut child = line_start;
        while child != line_end {
            let index = child as usize;
            let element = &self.frame.elements()[index];
            if (element.layout_flags & LAYOUT_EXPAND_H) != 0 {
                let h = i64::from(self.scratch[index].h).max(line_h);
                let h = read_size_bounds(&self.frame.ext_words, element).cut_height(h);
                self.scratch[index].h = clamp_to_px(h);
            }
            child = self.intrinsic[index].next_sibling;
        }
    }

    // @INVARIANT The greatest level whose shares, each the smaller of the room of a child and its weight times the level, fit
    // `free` leaves at most the sum of the residues, the room of a child above its share up to its weight and 0 for a child
    // at its room. A running sum over the residues hands that rest out, so no share passes its room and the last child with
    // a residue takes the last pixel, and a level at the rooms of every child leaves no residue to divide by.
    // With no room below `free` a share never passes `free`, so the residue is the weight, and equal weights give the
    // remainders to the last children, as the share of the loop of Pass 2 does
    fn hand_out_free_space(
        &mut self,
        first: usize,
        end: usize,
        free: i64,
        find_room: impl Fn(&Self, usize) -> Option<(i64, i64)>,
        mut add_share: impl FnMut(&mut Self, usize, i64),
    ) -> i64 {
        let calculate_fill = |solver: &Self, level: i64| {
            let mut fill = 0i128;
            let mut child = first;
            while child != end {
                if let Some((room, weight)) = find_room(solver, child) {
                    fill += i128::from(room.min(weight * level));
                }
                child = solver.intrinsic[child].next_sibling as usize;
            }
            fill
        };
        let mut count = 0;
        let mut weights = 0;
        let mut is_capped = false;
        let mut child = first;
        while child != end {
            if let Some((room, weight)) = find_room(self, child) {
                count += 1;
                weights += weight;
                is_capped |= room < free;
            }
            child = self.intrinsic[child].next_sibling as usize;
        }
        let mut level = 0;
        let mut level_fill = 0;
        let mut residues = weights;
        // @PERF With no room below `free` the greatest level is `free / weights`, so a line of children with no cap
        // walks twice. The search walked them `log2(free)` times, and 10,000 cards in the lines of a wrap row solved 6
        // % slower
        if is_capped {
            let mut highest = free;
            while level < highest {
                let probe = level + (highest - level + 1) / 2;
                let fill = calculate_fill(self, probe);
                if fill <= i128::from(free) {
                    level = probe;
                    level_fill = fill as i64;
                } else {
                    highest = probe - 1;
                }
            }
            residues = 0;
            let mut child = first;
            while child != end && level_fill < free {
                if let Some((room, weight)) = find_room(self, child) {
                    residues += (room - weight * level).clamp(0, weight);
                }
                child = self.intrinsic[child].next_sibling as usize;
            }
        } else {
            level = free / i64::max(weights, 1);
            level_fill = level * weights;
        }
        let mut left = free - level_fill;
        let mut handed = 0;
        let mut child = first;
        // @PERF With no cap and every weight 1 each share is the level, and a pixel left goes to each of the last children
        // once the pixels left reach the children left. The walk of the residues below cost the 10,000 cards that fill
        // wrap lines 1.4 %
        if !is_capped && weights == count {
            let mut children_left = count;
            while child != end {
                if find_room(self, child).is_some() {
                    let extra = i64::from(left >= children_left);
                    left -= extra;
                    children_left -= 1;
                    handed += level + extra;
                    add_share(self, child, level + extra);
                }
                child = self.intrinsic[child].next_sibling as usize;
            }
            return handed;
        }
        while child != end {
            if let Some((room, weight)) = find_room(self, child) {
                let share = room.min(weight * level);
                let residue = if is_capped {
                    (room - weight * level).clamp(0, weight)
                } else {
                    weight
                };
                // @PERF The pixels left never pass the residues left, so a residue of 1, the residue of every child without a
                // weight, takes its pixel once they are equal, the quotient below with no division. A division for every child
                // of a line with pixels left made the dashboard at 900 px 0.9 % slower
                let extra = if left <= 0 || residue == 0 {
                    0
                } else if residue == 1 {
                    i64::from(left >= residues)
                } else {
                    left * residue / residues
                };
                left -= extra;
                residues -= residue;
                handed += share + extra;
                add_share(self, child, share + extra);
            }
            child = self.intrinsic[child].next_sibling as usize;
        }
        handed
    }

    // @PERF Stays cold and out of line like `hand_out_permille_widths`, so the Pass 2 loop pays one check for a node
    // whose children fit
    // @INVARIANT The used width of Pass 1 and the minimum width of the children are cut when they are stored and hold
    // for their sign only, so the first walk adds the used width and the room of the children again in `i64`, with a
    // basis for an expanding child and a preferred width for every other child as Pass 1 does
    // @INVARIANT Every minimum width lies between 0 and the preferred width, so the rooms of the children with neither
    // flag add up to `room_w`, the running sum hands out exactly `loss_w`, which is 0 when `room_w` is 0, and no
    // loss passes the room of its child
    #[cold]
    #[inline(never)]
    fn hand_out_shrunk_widths(&mut self, row: usize, children_w: i64) {
        if self.frame.has_table_kind(row, TABLE_ROW) {
            return self.hand_out_table_widths(row);
        }
        if self.min_widths.is_empty() {
            self.measure_min_widths();
        }
        let children_w = if self.frame.optionals.is_empty() {
            children_w
        } else {
            let Some(children_w) = self.compact_deficit_row(row, children_w) else {
                return;
            };
            children_w
        };
        let first = self.intrinsic[row].first_child as usize;
        let mut used_w = 0;
        let mut room_w = 0;
        let mut child = first;
        while child != 0 {
            let element = &self.frame.elements()[child];
            let flags = element.layout_flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE);
            let pref_w = i64::from(self.intrinsic[child].pref_w);
            if flags == LAYOUT_EXPAND_W {
                used_w += read_size_bounds(&self.frame.ext_words, element).calculate_basis(element);
            } else {
                used_w += pref_w;
            }
            if flags == 0 {
                room_w += pref_w - i64::from(self.min_widths[child].min_w);
            }
            child = self.intrinsic[child].next_sibling as usize;
        }
        if used_w - children_w > room_w && !self.frame.optionals.is_empty() {
            room_w = self.compact_min_widths(row, room_w);
        }
        let mut lost = RunningShare::new((used_w - children_w).min(room_w), room_w);
        let mut child = first;
        while child != 0 {
            let flags = self.frame.elements()[child].layout_flags;
            if (flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == 0 {
                let pref_w = i64::from(self.intrinsic[child].pref_w);
                let min_w = i64::from(self.min_widths[child].min_w);
                self.scratch[child].inner_w = clamp_to_px(pref_w - lost.take(pref_w - min_w));
            }
            child = self.intrinsic[child].next_sibling as usize;
        }
    }

    // @PERF Runs for the first row in deficit after a Pass 1, so a frame whose rows all fit pays nothing for the
    // minimum widths. Written into Pass 1 they left a fresh frame of the 100,006 element dashboard 8 to 10 % slower
    // @INVARIANT The reverse walk hands every node its children's minimum width before visiting it. Unwrapped,
    // unclipped text and pixel buffers keep their preferred width (text, caret, and padding for leaves), as does a
    // direct paragraph child of a `LAYOUT_SCROLL_X` container. Wrapping text shrinks to 0 outside a table and to its
    // widest word inside one.
    #[cold]
    #[inline(never)]
    fn measure_min_widths(&mut self) {
        let n = self.frame.elements.len();
        self.min_widths.resize(n, MinWidthNode::default());
        for i in (0..n).rev() {
            self.measure_min_width(i, |_, child_min_w| child_min_w);
        }
    }

    #[inline(always)]
    pub(super) fn measure_min_width(&mut self, i: usize, measure_content: impl FnOnce(&mut Self, i64) -> i64) {
        let element = self.frame.elements()[i];
        let flags = element.layout_flags;
        let pref_w = i64::from(self.intrinsic[i].pref_w);
        let keeps_pref_w = keeps_preferred_width(&element) || self.frame.keeps_whole_lines(i);
        let mut min_w = if (flags & LAYOUT_WIDTH_PERMILLE) != 0 {
            0
        } else if element.width > 0 {
            element.width as i64
        } else if keeps_pref_w {
            pref_w
        } else {
            let pad_h = (element.padding[1] as i64) + (element.padding[3] as i64);
            let gaps = if container_mode(flags) == CONTAINER_ROW {
                i64::from(self.intrinsic[i].child_count.saturating_sub(1)) * (element.gap as i64)
            } else {
                0
            };
            // @INVARIANT A minimum width of the children cut at `MAX_PX` lies at or above the preferred width, so
            // the cut leaves the minimum width of the node as it is with the exact sum
            let child_min_w = i64::from(self.min_widths[i].child_min_w) + gaps;
            (measure_content(self, child_min_w) + pad_h).min(pref_w)
        };
        if (flags & (LAYOUT_HOST_SIZED | LAYOUT_SCROLL_X)) != 0 {
            min_w = self.cut_min_width(i, min_w);
        }
        let min_w = clamp_to_px(min_w);
        self.min_widths[i].min_w = min_w;
        if i > 0 && !is_overlay(flags) {
            let p = element.parent_index as usize;
            let p_flags = self.frame.elements()[p].layout_flags;
            let is_expand_w = (flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == LAYOUT_EXPAND_W;
            let child_min_w = &mut self.min_widths[p].child_min_w;
            if container_mode(p_flags) != CONTAINER_ROW {
                *child_min_w = (*child_min_w).max(min_w);
            } else if is_expand_w {
                let bounds = read_size_bounds(&self.frame.ext_words, &element);
                let basis = bounds.calculate_basis(&element);
                let least_w = if self.frame.is_in_table(i) {
                    basis.max(min_w.into())
                } else {
                    basis
                };
                let sum = i64::from(*child_min_w) + least_w;
                *child_min_w = clamp_to_px(sum);
            } else {
                *child_min_w = clamp_to_px(i64::from(*child_min_w) + i64::from(min_w));
            }
        }
    }

    // @INVARIANT Pass 1 ran on the lengths at full size, so the nodes keep those lengths and that preferred width, and the
    // minimum widths are measured with every element at full size before the first progress writes one of them. Nodes that
    // move no width write none, so their frame measures the minimum widths at its first row in deficit, like a frame with
    // no node
    // @SECURITY One walk of the tree finds the track of every node, with the nearest track of each name kept along the path
    // from the root, so a frame costs the same with one name and with 255, and with a flat tree and a deep chain
    #[cold]
    #[inline(never)]
    fn capture_cq_nodes(&mut self) {
        if self.frame.awaits_cq_nodes {
            self.frame.collect_cq_nodes();
        }
        let mut nodes = mem::take(&mut self.frame.cq_nodes);
        let frame = &self.frame;
        let elements = frame.logical_elements();
        // The blocks are read from the table Pass 0 checked, since a sizing block of another record converted over their
        // words leaves device pixels there
        let ext_words = frame.logical_ext_words();
        let read_mask = |index: usize| read_ext_mask(ext_words, elements[index].ext_index);
        let read_block = |index: usize, component: u32| {
            let at = elements[index].ext_index as usize - 1;
            &ext_words[at + count_ext_words_before(ext_words[at], component)..]
        };
        let CqWalk {
            first_children,
            next_siblings,
            sources,
            hidden_tracks,
            path,
        } = &mut *self.cq_walk;
        // The lists hold the overlays too, which the lists of Pass 1 leave out, and 0 ends a list since the root is no child
        first_children.clear();
        first_children.resize(elements.len(), 0);
        next_siblings.clear();
        next_siblings.resize(elements.len(), 0);
        for index in (1..elements.len()).rev() {
            if let Some(first_child) = first_children.get_mut(elements[index].parent_index as usize) {
                next_siblings[index] = *first_child;
                *first_child = index as u32;
            }
        }
        // The entry 0 is the nearest track of any name, and a track hides the one above it until the walk leaves it
        sources.clear();
        sources.resize(elements.len(), NO_TRACK);
        let mut nearest_tracks = [NO_TRACK; TRACK_NAMES];
        hidden_tracks.clear();
        path.clear();
        path.push(0);
        while let Some(entry) = path.pop() {
            let index = (entry & !LEAVES_TRACK) as usize;
            let mask = read_mask(index);
            let is_track = (mask & EXT_CQ_TRACK) != 0;
            let name = if is_track {
                usize::from(read_block(index, EXT_CQ_TRACK)[1] as u8)
            } else {
                0
            };
            if (entry & LEAVES_TRACK) != 0 {
                let [any, named] = hidden_tracks.pop().unwrap_or([NO_TRACK; 2]);
                nearest_tracks[name] = named;
                nearest_tracks[0] = any;
                continue;
            }
            if (mask & EXT_CQ_LERP) != 0 {
                let read = usize::from(read_block(index, EXT_CQ_LERP)[5] as u8);
                sources[index] = nearest_tracks[read];
            }
            if is_track {
                hidden_tracks.push([nearest_tracks[0], nearest_tracks[name]]);
                nearest_tracks[name] = index as u32;
                nearest_tracks[0] = index as u32;
                path.push(entry | LEAVES_TRACK);
            }
            let mut child = first_children[index];
            while child != 0 {
                path.push(child);
                child = next_siblings[child as usize];
            }
        }
        nodes.retain_mut(|node| {
            node.source = sources[node.index as usize];
            node.source != NO_TRACK
        });
        let mut moves_widths = false;
        for node in &mut nodes {
            let index = node.index as usize;
            let lengths = read_block(index, EXT_CQ_LERP);
            let bounds = read_block(node.source as usize, EXT_CQ_TRACK)[0];
            node.track_floor = bounds as u16;
            node.track_ceil = (bounds >> 16) as u16;
            let element = &frame.elements()[index];
            // A width or a height follows a track only where the element sets it in pixels, since 0 lets the content set it,
            // a width in thousandths is a share of the parent and a length of the View follows the View
            let view = frame.find_view_sized(index).map_or([0; 2], |sized| sized.permille);
            let has_width = element.width != 0 && (element.layout_flags & LAYOUT_WIDTH_PERMILLE) == 0 && view[0] == 0;
            let mut flags = (lengths[3] >> CQ_LERP_FLAGS_SHIFT) as u8;
            if !has_width {
                flags &= !CQ_LERP_WIDTH;
            }
            if element.height == 0 || view[1] != 0 {
                flags &= !CQ_LERP_HEIGHT;
            }
            node.flags = flags;
            node.full = CqLengths::from_element(element);
            let scale_permille = frame.calculate_block_scale(index);
            node.floor = CqLengths::from_floor_block(lengths, node.flags, scale_permille, &node.full);
            node.full_pref_w = self.intrinsic[index].pref_w;
            // @PERF Decided at the capture, as a test in every solve made the solve of 10,000 fluid cards 1.1 to 1.3 % slower
            let follows_aspect = is_pixels(element.layout_flags) && element.width == 0;
            node.moves_width = (flags & CQ_WIDTH_FLAGS) != 0 || (follows_aspect && (flags & CQ_LERP_HEIGHT) != 0);
            moves_widths |= node.moves_width;
        }
        nodes.sort_unstable_by_key(|node| (node.parent, node.index));
        let element_count = elements.len();
        self.frame.cq_nodes = nodes;
        self.frame.cq_font_px_26_6.clear();
        self.frame.cq_font_px_26_6.resize(element_count, 0);
        // Pass 2 measures the minimum widths of a frame with a table itself
        if moves_widths && self.frame.tables.list.is_empty() {
            self.measure_min_widths();
        }
    }

    // @PERF Stays out of line, so `solve` carries only the decisions
    // @PERF The loop reads the parent and the flags of an element first and its paddings and shadow after the parent clip,
    // and an overlay, a sticky element, the child of a spread and the start of a line run out of line, so the registers keep
    // the cursor work
    // of a row, a column and a line. With the whole element copied at the top of the loop, all of it inline and the fields
    // of the scratch in the order rustc chose, the place and emit row of the dashboard was 4 % slower
    #[inline(never)]
    fn place_elements<const ALIGNS_BASELINES: bool>(&mut self, placed: PlaceKey) {
        let view_rect = placed.view_rect;
        let n = self.frame.elements.len();
        self.visible_indices.clear();
        self.paint_order.clear();
        self.shown_layer_count = 0;
        if !self.frame.top_layers.is_empty() {
            self.paragraphs.clear_anchor_rects();
        }
        // @PERF The loop places the elements between the top layers and each top layer goes out of it, so a frame with no top
        // layer runs one loop over all its elements. A test of a top layer inside the loop made the place and emit row of the
        // dashboard 15 % slower
        let mut start = 0;
        for at in 0..=self.frame.top_layers.len() {
            let end = (self.frame.top_layers.get(at)).map_or(n, |layer| layer.index as usize);
            if self.frame.inline_kinds.is_empty() {
                self.place_range::<ALIGNS_BASELINES>(start..end, view_rect);
            } else {
                self.place_paragraph_range::<ALIGNS_BASELINES>(start..end, view_rect);
            }
            if end < n {
                self.place_layer_element::<ALIGNS_BASELINES>(end, view_rect);
            }
            start = end + 1;
        }
        if !self.frame.stickies.is_empty() || self.shown_layer_count > 0 {
            self.order_paint();
        }
    }

    // Places the element `i` and gives it its clip. A top layer takes its place outside its anchor and the clip of the View
    #[inline(always)]
    fn place_element<const ALIGNS_BASELINES: bool, const IS_TOP_LAYER: bool, const IS_IN_LINE: bool>(
        &mut self,
        i: usize,
        view_rect: ClipRect,
    ) {
        let UiElement {
            parent_index,
            layout_flags: flags,
            ..
        } = self.frame.elements()[i];
        let parent_no_select = i > 0 && self.scratch[parent_index as usize].no_select;
        // @INVARIANT A text input and everything inside it stay out of the page selection, because the field has a
        // separate caret and selection
        self.scratch[i].no_select =
            (flags & (LAYOUT_NO_SELECT | HOST_HIDDEN)) != 0 || is_text_input(flags) || parent_no_select;

        let parent_clip = if i == 0 {
            self.scratch[0].x = view_rect.min_x.clamp(-MAX_PX, MAX_PX);
            self.scratch[0].y = view_rect.min_y.clamp(-MAX_PX, MAX_PX);
            view_rect
        } else {
            let p = parent_index as usize;
            let p_flags = self.frame.elements()[p].layout_flags;
            if IS_TOP_LAYER {
                self.place_top_layer(i, p, view_rect)
            } else {
                // @PERF One test of the placement field sends an overlay and a sticky element out of the loop
                if (flags & (PLACEMENT_MASK | HOST_HIDDEN)) != 0 {
                    self.place_positioned::<ALIGNS_BASELINES>(i, p, p_flags);
                } else if IS_IN_LINE {
                    self.place_in_line(i, p);
                } else if container_mode(p_flags) == CONTAINER_WRAP_MASONRY {
                    // @INVARIANT The cursor step of the masonry parent placed this child, because the parent comes
                    // first in index order
                } else if is_main_spread(p_flags) {
                    self.place_spread_child::<ALIGNS_BASELINES>(i, p, p_flags);
                } else {
                    self.place_flow_child::<ALIGNS_BASELINES>(i, p, p_flags);
                }
                self.calculate_content_clip(p)
            }
        };

        if self.frame.has_flow_offset(i) {
            self.apply_flow_offset(i);
        }

        let UiElement {
            padding: [pad_top, _, pad_bottom, pad_left],
            shadow_blur,
            ..
        } = self.frame.elements()[i];
        let mut start_x = self.scratch[i].x + i32::from(pad_left);
        let mut start_y = self.scratch[i].y + i32::from(pad_top);

        let mode = container_mode(flags);
        // @INVARIANT Measure leaves the expand counts and the free space after the expanding children took their shares. The
        // last share takes all that is left, and a helper that hands out capped shares leaves what no child had room for, so
        // a line with expanding children aligns by 0 or by what their caps left
        // @PERF One test of the field keeps a container at `ALIGN_START` away from the reads of the field, which on every
        // element made the place and emit row of the dashboard 4 % slower. The scroll shares the test, so the loop tests
        // no more than it did before the scroll
        // @INVARIANT The lead of an alignment comes from a free room of 0 or more, so the content a scroll container
        // overflows with starts at its start, as `safe center` does in CSS
        // @INVARIANT Every element with a scroll bit has one record, which a binary search out of line finds, so the loop
        // carries no scroll state from one element to the next. The flow children follow the offset and an overlay child
        // keeps its place. A start below `-2 * MAX_PX` stops there, so containers nested deep with huge content and
        // scrolled to their ends stay inside `i32`
        if (flags & (MAIN_ALIGN_MASK | SCROLL_BITS | LAYOUT_HOST_VIRTUAL)) != 0 {
            if mode == CONTAINER_ROW && self.scratch[i].remaining_expand_w_count == 0 {
                start_x += calculate_main_lead(flags, self.scratch[i].remaining_free_w.max(0));
            } else if mode == CONTAINER_COL && self.scratch[i].remaining_expand_h_count == 0 {
                start_y += calculate_main_lead(flags, self.scratch[i].remaining_free_h);
            }
            if (flags & (SCROLL_BITS | LAYOUT_HOST_VIRTUAL)) != 0 {
                let offset = self.frame.find_scroll_offset(i);
                start_x = (start_x - offset[0]).max(-2 * MAX_PX);
                start_y = (start_y - offset[1]).max(-2 * MAX_PX);
            }
        }
        self.scratch[i].cursor_x = start_x.min(MAX_PX);
        self.scratch[i].cursor_y = start_y.min(MAX_PX);
        if mode == CONTAINER_WRAP_MASONRY {
            self.place_masonry_children(i, i64::from(start_x), i64::from(start_y));
        }

        let LayoutNodeScratch { x, y, w, h, .. } = self.scratch[i];
        // @INVARIANT The box of an element clips against its parent clip and its shadow against `find_shadow_clip`, while
        // its glyphs, its children and its hit test clip against its `clip_rect`
        let self_clip = parent_clip.intersect(ClipRect::from_rect(x, y, w, h));
        self.scratch[i].clip_rect = self_clip;

        // @INVARIANT The visible list holds every element with a clip that is not empty, every element whose shadow
        // meets the clip of its shadow, every run whose vertical padding or shadow shows past its paragraph and the
        // containers above such an element, so emit and the hit tests find all they need
        if !self_clip.is_empty() {
            self.visible_indices.push(i as u32);
        } else if IS_IN_LINE
            && (pad_top | pad_bottom | u16::from(shadow_blur)) != 0
            && self.frame.has_inline_kind(i, PARAGRAPH_RUN)
        {
            self.list_shown_run(i, view_rect);
        } else if shadow_blur > 0 {
            self.list_shown_shadow(i, view_rect);
        }
    }

    // @PERF Stays out of line, so the loop keeps the registers it had before the top layers
    #[inline(never)]
    fn place_range<const ALIGNS_BASELINES: bool>(&mut self, range: Range<usize>, view_rect: ClipRect) {
        for i in range {
            self.place_element::<ALIGNS_BASELINES, false, false>(i, view_rect);
        }
    }

    #[cold]
    #[inline(never)]
    fn place_paragraph_range<const ALIGNS_BASELINES: bool>(&mut self, range: Range<usize>, view_rect: ClipRect) {
        let end = range.end;
        let mut start = range.start;
        for i in range {
            if self.frame.has_inline_kind(i, PARAGRAPH_CHILD) {
                if start < i {
                    self.place_range::<ALIGNS_BASELINES>(start..i, view_rect);
                }
                self.place_element::<ALIGNS_BASELINES, false, true>(i, view_rect);
                start = i + 1;
            }
        }
        self.place_range::<ALIGNS_BASELINES>(start..end, view_rect);
    }

    #[cold]
    #[inline(never)]
    fn place_layer_element<const ALIGNS_BASELINES: bool>(&mut self, index: usize, view_rect: ClipRect) {
        self.place_element::<ALIGNS_BASELINES, true, false>(index, view_rect);
    }

    // @PERF Stays out of line, so `solve` carries only the decisions
    // @PERF The primitives are written straight into the mapped ring slot, one at a time and never read back, for the
    // five reasons at `Renderer::open_slot`. A change that buffers the primitives before the slot or reads the slot back
    // brings the cost back.
    #[inline(never)]
    fn emit_primitives<M: FontMetrics, G: GlyphBitmaps>(
        &mut self,
        view_rect: ClipRect,
        selection: Option<TextSelection>,
        focused_field: Option<FocusedField>,
        hot_index: Option<usize>,
        is_pressed: bool,
        scale_permille: u16,
        scrolls: &ScrollStates,
        fonts: &mut Fonts<M, G>,
        out_primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        let mut written = 0usize;
        let mut dropped = 0usize;
        let mut remaining_pixels = MAX_DRAWN_VIEW_AREAS * u64::from(view_rect.width()) * u64::from(view_rect.height());
        let mut open_top = 0u32;
        self.open_scrolls.clear();
        let n = self.frame.elements.len();
        let caret_w = i64::from(to_device_size(CARET_WIDTH_PX, scale_permille));
        let preedit_underline_h = i64::from(to_device_size(PREEDIT_UNDERLINE_PX, scale_permille));
        let selected_range = selection.and_then(|selection| selection.to_range(n));
        let selection_color = self.theme.selection;
        if let Some(hot_index) = hot_index {
            self.collect_hover_chain(hot_index);
        }

        // @PERF One test per call swaps in the paint order of a frame with sticky elements, so the loop tests nothing more.
        // With the order moved into a local `Vec` the test binary, which unwinds, gave the function a cleanup that frees it,
        // so Windows kept `rbp` as the frame pointer and the loop state went to the stack, and the hit test and emit row of
        // the dashboard was 3 to 5 % slower
        let is_reordered = !self.paint_order.is_empty();
        if is_reordered {
            mem::swap(&mut self.paint_order, &mut self.visible_indices);
        }
        for position in 0..self.visible_indices.len() {
            let i = self.visible_indices[position] as usize;
            let mut element = self.frame.elements()[i];
            // @INVARIANT Elements come in tree order or in the paint order, which keeps every subtree in one run and moves a
            // sticky subtree only past whole runs of its siblings. So the subtree of the innermost open scroll container ends
            // at the first later element whose parent comes before it. With no container open the compare is against 0 and
            // never holds, so the loop pays one compare per element
            // @INVARIANT A top layer comes after every element it covers in the paint order, so the borders and the thumbs
            // of every container still open draw before it, the root included, and it takes the View as its parent clip, as
            // the root does
            let is_layer = is_top_layer(element.layout_flags);
            if element.parent_index < open_top || is_layer {
                open_top = self.close_scroll_containers(
                    if is_layer { CLOSES_ALL } else { element.parent_index },
                    view_rect,
                    scrolls,
                    out_primitives,
                    &mut written,
                    &mut dropped,
                    &mut remaining_pixels,
                );
            }
            if element.ext_index != 0 && hot_index.is_some() {
                self.apply_paint(i, is_pressed, &mut element);
            }
            let flags = element.layout_flags;
            if (flags & SCROLL_BITS) != 0 {
                open_top = self.open_scroll_container(i, &mut element);
            }
            let LayoutNodeScratch {
                x,
                y,
                w,
                h,
                clip_rect: self_clip,
                ..
            } = self.scratch[i];
            let is_text_input = is_text_input(flags);
            let focus = focused_field.filter(|field| is_text_input && field.id == element.id);

            let shows_pixels = is_pixels(flags);
            let has_visible_box = shows_pixels
                || (element.bg_color & 0xFF) != 0
                || (element.border_width > 0 && (element.border_color & 0xFF) != 0)
                || element.shadow_blur > 0;
            // @INVARIANT A listed box meets its parent clip, or its shadow meets its shadow clip, or it is a run listed
            // for its vertical padding, or it holds an element listed for its shadow or its vertical padding and draws
            // nothing under its clip
            if has_visible_box && (written == out_primitives.len() || remaining_pixels == 0) {
                dropped += 1;
            } else if has_visible_box {
                let parent_clip = if i == 0 || is_layer {
                    view_rect
                } else {
                    self.calculate_content_clip(element.parent_index as usize)
                };
                if shows_pixels {
                    self.emit_image_primitives(
                        i,
                        &element,
                        parent_clip,
                        view_rect,
                        out_primitives,
                        &mut written,
                        &mut dropped,
                        &mut remaining_pixels,
                    );
                    continue;
                }
                if self.frame.has_inline_kind(i, PARAGRAPH_RUN) {
                    self.emit_fragment_boxes(
                        i,
                        &element,
                        view_rect,
                        out_primitives,
                        &mut written,
                        &mut dropped,
                        &mut remaining_pixels,
                    );
                } else {
                    let border_sides = read_border_sides(&self.frame.ext_words, &element);
                    // @INVARIANT The clip of a shadow differs from the parent clip only when the containers it passes hold the
                    // box whole, so the box draws the same pixels under either clip
                    let clip = if element.shadow_blur > 0 {
                        self.find_shadow_clip(i, view_rect)
                    } else {
                        parent_clip
                    };
                    let primitive = build_box_primitive(element, border_sides, x, y, w, h, clip, PRIM_KIND_BOX);
                    // @PERF A box without a blur covers its own clip, the box inside its parent clip, so it charges that clip
                    // with two subtractions where the quad of `vs_main` costs a box about 40 instructions
                    let charge = if element.shadow_blur > 0 {
                        primitive.calculate_drawn_area()
                    } else {
                        let [clip_w, clip_h] = [self_clip.max_x - self_clip.min_x, self_clip.max_y - self_clip.min_y];
                        u64::from(clip_w as u32) * u64::from(clip_h as u32)
                    };
                    remaining_pixels = remaining_pixels.saturating_sub(charge);
                    out_primitives[written] = primitive;
                    written += 1;
                }
            }

            if (element.text_len > 0 || focus.is_some())
                && !is_pixels(flags)
                && (element.text_color & 0xFF) != 0
                && !self_clip.is_empty()
            {
                let text = self.element_text(i);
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
                let text_clip = if self.frame.inline_kinds.is_empty() {
                    self.calculate_content_clip(i)
                } else {
                    self.find_text_clip(i)
                };
                let text_color = element.text_color;
                let decorations = element.font_size & FONT_DECORATION_BITS;
                let box_kind = GpuPrimitive::pack_kind_and_offset(PRIM_KIND_BOX, 0);

                let Fonts { metrics, glyphs } = &mut *fonts;
                let mut unwritten_glyphs = 0;
                // @PERF Each primitive of the text charges the square of its font size or the largest ink baked at that size,
                // counted once for the element, and its lines write into the slot cut where the budget ends, so the loop of
                // the glyphs is the loop it was before the budget. A charge in that loop made the hit test and emit of the
                // dashboard 18 to 39 % slower, and a charge for each line 3 %. A selection, a line under or through the text
                // and a caret charge their area too
                let font_size = resolve_font_size(element.font_size);
                let em = u64::from(font_size & FONT_PX_MASK);
                let glyph_pixels = (em * em).max(glyphs.largest_ink_area(font_size)).max(1);
                let free_slots = (out_primitives.len() - written) as u64;
                let text_room = if glyph_pixels.saturating_mul(free_slots) <= remaining_pixels {
                    out_primitives.len()
                } else {
                    written + remaining_pixels.div_ceil(glyph_pixels).min(free_slots) as usize
                };
                let text_from = written;
                let mut drawn_marks = 0u64;
                let text_primitives = &mut out_primitives[..text_room];
                self.for_each_visible_element_line(i, metrics, |size, line| {
                    let mut is_slot_full = written == text_primitives.len();
                    let mut write = |rect, color, kind_and_offset| {
                        let drawn = write_flat_primitive(
                            text_primitives,
                            &mut written,
                            &mut dropped,
                            text_clip,
                            rect,
                            color,
                            kind_and_offset,
                        );
                        (written == text_primitives.len(), drawn)
                    };
                    let line_end = line.byte_offset + line.text.len();
                    let measure_span = |size: &mut M::Size, bytes: &Range<usize>| {
                        let start = bytes.start.max(line.byte_offset);
                        let end = bytes.end.min(line.end_byte());
                        (start < end).then(|| {
                            let [start_x, end_x] = match line.ellipsis {
                                Some(ellipsis) if end > line_end => {
                                    let start_x = if start >= line_end {
                                        ellipsis.x
                                    } else {
                                        line.measure_to(size, start)
                                    };
                                    [start_x, ellipsis.end_x]
                                }
                                _ => [line.measure_to(size, start), line.measure_to(size, end)],
                            };
                            (line.start_x + start_x, end_x - start_x)
                        })
                    };
                    let selection_span = (selected_bytes.as_ref()).and_then(|bytes| measure_span(size, bytes));
                    if let Some((box_x, box_w)) = selection_span {
                        let selection_box = ClipRect::from_rect_i64(box_x, line.top_y, box_w, line.line_h);
                        drawn_marks += write(selection_box, selection_color, box_kind).1;
                    }

                    let baseline_y = line.top_y + line.ascent;
                    let mut pen_x_26_6 = i64::from(line.phase);
                    let ellipsis = if line.ellipsis.is_some() { ELLIPSIS } else { "" };
                    for part in [line.text, ellipsis] {
                        for ch in part.chars() {
                            let phase = ((pen_x_26_6 >> 4) & 3) as u8;
                            let pen_x = line.start_x + (pen_x_26_6 >> 6);
                            pen_x_26_6 += i64::from(size.measure_advance_26_6(ch));
                            // @INVARIANT The ink of a glyph stays within one em of its advance box. A glyph whose box lies
                            // an em past the clip of its text draws nothing, so Pass 4 rasterizes it into no page
                            let em = i64::from(line.font_size & FONT_PX_MASK);
                            if pen_x - em >= i64::from(text_clip.max_x)
                                || line.start_x + (pen_x_26_6 >> 6) + em <= i64::from(text_clip.min_x)
                            {
                                continue;
                            }
                            // @SECURITY A glyph past a full slot or past the pixel budget is not drawn, so Pass 4 rasterizes
                            // none of the text past it
                            if is_slot_full {
                                unwritten_glyphs += 1;
                                continue;
                            }
                            let Some(m) = glyphs.find_glyph(ch, line.font_size, phase) else {
                                unwritten_glyphs += 1;
                                continue;
                            };
                            let gx = pen_x + (m.bearing_x as i64);
                            let gy = baseline_y - (m.bearing_y as i64);

                            // @INVARIANT A glyph beside the clip of its text draws nothing, and a visible line crosses that
                            // clip, so the box of every glyph written lies near the clip and inside `i32`
                            let is_beside_clip = gx >= i64::from(text_clip.max_x)
                                || gx + i64::from(m.width) <= i64::from(text_clip.min_x);
                            if m.width > 0 && m.height > 0 && !is_beside_clip {
                                let glyph_box =
                                    ClipRect::from_rect(gx as i32, gy as i32, m.width.into(), m.height.into());
                                let glyph_kind =
                                    GpuPrimitive::pack_kind_and_offset(PRIM_KIND_GLYPH_GRAY, m.atlas_offset);
                                is_slot_full = write(glyph_box, text_color, glyph_kind).0;
                            }
                        }
                    }
                    let line_w = line.fragment_w.unwrap_or((pen_x_26_6 + 63) >> 6);
                    if decorations != 0 && line_w > 0 {
                        let lines = [
                            (FONT_UNDERLINE, size.underline()),
                            (FONT_STRIKETHROUGH, size.strikethrough()),
                        ];
                        for (_, decoration) in lines.iter().filter(|(bit, _)| decorations & bit != 0) {
                            let top = baseline_y + i64::from(decoration.top);
                            let thickness = i64::from(decoration.thickness);
                            let rect = ClipRect::from_rect_i64(line.start_x, top, line_w, thickness);
                            drawn_marks += write(rect, text_color, box_kind).1;
                        }
                    }

                    let preedit_span = preedit.as_ref().and_then(|bytes| measure_span(size, bytes));
                    if let Some((box_x, box_w)) = preedit_span {
                        let underline_y = line.top_y + line.line_h - preedit_underline_h;
                        let underline = ClipRect::from_rect_i64(box_x, underline_y, box_w, preedit_underline_h);
                        drawn_marks += write(underline, text_color, box_kind).1;
                    }

                    if let Some(byte) = caret
                        && line.byte_offset == caret_line_start
                    {
                        let mut caret_x = line.start_x + line.measure_to(size, byte.min(line_end));
                        if (flags & LAYOUT_TEXT_WRAP) != 0 {
                            let edge = self.calculate_caret_edge(i, caret_w);
                            let is_past_edge = byte > line_end && find_trailing_spaces_end(text, line_end) > line_end;
                            caret_x = if is_past_edge { edge } else { caret_x.min(edge) };
                        }
                        let caret_box = ClipRect::from_rect_i64(caret_x, line.top_y, caret_w, line.line_h);
                        drawn_marks += write(caret_box, text_color, box_kind).1;
                        caret_rect = Some(caret_box);
                    }
                });
                // @SECURITY A glyph with more ink than any before it at this size, baked inside this text, raises the charge of
                // every primitive of the text, so the primitives past the budget at the raised charge are taken back as dropped
                let charged_pixels = (em * em).max(glyphs.largest_ink_area(font_size)).max(1);
                if charged_pixels > glyph_pixels {
                    let kept = remaining_pixels
                        .div_ceil(charged_pixels)
                        .min((written - text_from) as u64) as usize;
                    dropped += written - text_from - kept;
                    written = text_from + kept;
                }
                let text_pixels = (written - text_from) as u64 * charged_pixels;
                remaining_pixels = remaining_pixels.saturating_sub(text_pixels).saturating_sub(drawn_marks);
                // A glyph with no room in the atlas or in the slot counts as dropped, so the solve is never kept and the next
                // frame draws it
                dropped += unwritten_glyphs;
                if focus.is_some() {
                    self.solved_caret = caret_rect;
                }
            }
        }
        if is_reordered {
            mem::swap(&mut self.paint_order, &mut self.visible_indices);
        }
        // @INVARIANT The root closes after every element, so its scrollbar and its border lie over every overlay of the page
        while let Some(open) = self.open_scrolls.pop() {
            self.write_scroll_closing(
                open,
                view_rect,
                scrolls,
                out_primitives,
                &mut written,
                &mut dropped,
                &mut remaining_pixels,
            );
        }

        LayoutSolveResult {
            emitted_primitives: written,
            dropped_primitives: dropped,
            is_past_pixel_budget: remaining_pixels == 0 && dropped > 0,
            ..LayoutSolveResult::default()
        }
    }

    // An overlay takes its place from its anchors. A sticky element takes the place of the flow first, so it leaves its room
    // in the flow there, and then moves to stay inside the scrollport, before any child reads its box
    #[cold]
    #[inline(never)]
    fn place_positioned<const ALIGNS_BASELINES: bool>(&mut self, index: usize, parent: usize, p_flags: u32) {
        let flags = self.frame.elements()[index].layout_flags;
        if (flags & HOST_HIDDEN) != 0 {
            self.place_hidden_node(index, parent);
            return;
        }
        if is_overlay(flags) {
            self.place_overlay(index, parent);
            return;
        }
        if container_mode(p_flags) == CONTAINER_WRAP_MASONRY {
            // @INVARIANT The cursor step of the masonry parent placed this child, because the parent comes first in index order
        } else if is_main_spread(p_flags) {
            self.place_spread_child::<ALIGNS_BASELINES>(index, parent, p_flags);
        } else {
            self.place_flow_child::<ALIGNS_BASELINES>(index, parent, p_flags);
        }
        self.stick_to_scrollport(index, parent);
    }

    // A hidden element keeps a box of 0 by 0 at the origin of its parent, so its clip is empty and a reader of its point
    // reads the same point at every solve
    #[cold]
    #[inline(never)]
    fn place_hidden_node(&mut self, index: usize, parent: usize) {
        let [x, y] = [self.scratch[parent].x, self.scratch[parent].y];
        let node = &mut self.scratch[index];
        [node.x, node.y] = [x, y];
        [node.w, node.h, node.inner_w, node.inner_h] = [0; 4];
    }

    #[cold]
    #[inline(never)]
    fn place_overlay(&mut self, index: usize, parent: usize) {
        let UiElement {
            layout_flags: flags,
            ext_index,
            ..
        } = self.frame.elements()[index];
        let [pad_top, _, _, pad_left] = self.frame.elements()[parent].padding;
        let node = &self.scratch[index];
        let parent_node = &self.scratch[parent];
        let free_w = (parent_node.inner_w - node.w).max(0);
        let free_h = (parent_node.inner_h - node.h).max(0);
        let anchor_x = if (flags & ANCHOR_CENTER_INLINE) != 0 {
            free_w / 2
        } else if (flags & ANCHOR_INLINE_END) != 0 {
            free_w
        } else {
            0
        };
        let anchor_y = if (flags & ANCHOR_CENTER_BLOCK) != 0 {
            free_h / 2
        } else if (flags & ANCHOR_BLOCK_END) != 0 {
            free_h
        } else {
            0
        };
        let mut x = parent_node.x + i32::from(pad_left) + anchor_x;
        let mut y = parent_node.y + i32::from(pad_top) + anchor_y;
        if ext_index != 0 {
            [x, y] = self.add_overlay_offset(index, parent, [x, y]);
        }
        self.scratch[index].x = x.min(MAX_PX);
        self.scratch[index].y = y.min(MAX_PX);
    }

    // @INVARIANT Pass 0 accepts container modes up to `CONTAINER_TABLE`, `mark_tables` rewrites tables to
    // `CONTAINER_COL`, and placement dispatches masonry and paragraph children earlier, so any remaining non-column,
    // non-row parent is a wrapping row, columns, or stack.
    #[inline(always)]
    fn place_flow_child<const ALIGNS_BASELINES: bool>(&mut self, index: usize, parent: usize, p_flags: u32) {
        let p_gap = i32::from(self.frame.elements()[parent].gap);
        let p_mode = container_mode(p_flags);
        let LayoutNodeScratch { w: cw, h: ch, .. } = self.scratch[index];
        if p_mode == CONTAINER_COL {
            let cross_off = if (p_flags & CROSS_ALIGN_MASK) != 0 {
                calculate_cross_offset::<ALIGNS_BASELINES>(p_flags, self.scratch[parent].inner_w - cw)
            } else {
                0
            };
            self.scratch[index].x = self.scratch[parent].cursor_x + cross_off;
            self.scratch[index].y = self.scratch[parent].cursor_y;
            self.scratch[parent].cursor_y = (self.scratch[parent].cursor_y + ch + p_gap).min(MAX_PX);
        } else if p_mode == CONTAINER_ROW {
            let cross_off = if (p_flags & CROSS_ALIGN_MASK) == 0 {
                0
            } else if !ALIGNS_BASELINES || (p_flags & CROSS_ALIGN_MASK) != BASELINE_CROSS {
                calculate_cross_offset::<false>(p_flags, self.scratch[parent].inner_h - ch)
            } else {
                self.place_on_row_baseline(index, parent)
            };
            self.scratch[index].x = self.scratch[parent].cursor_x;
            self.scratch[index].y = self.scratch[parent].cursor_y + cross_off;
            self.scratch[parent].cursor_x = (self.scratch[parent].cursor_x + cw + p_gap).min(MAX_PX);
        } else {
            let child = index as u32;
            let is_first_line = child == self.intrinsic[parent].first_child;
            if is_first_line || child == self.scratch[parent].next_line_start {
                self.start_wrap_line::<ALIGNS_BASELINES>(parent, child, is_first_line);
            } else {
                self.scratch[parent].cursor_x = (self.scratch[parent].cursor_x + p_gap).min(MAX_PX);
            }
            let cross_off = if (p_flags & CROSS_ALIGN_MASK) == 0 {
                0
            } else if !ALIGNS_BASELINES || (p_flags & CROSS_ALIGN_MASK) != BASELINE_CROSS {
                calculate_cross_offset::<false>(p_flags, self.scratch[parent].line_max_h - ch)
            } else {
                -self.baselines[index]
            };
            self.scratch[index].x = self.scratch[parent].cursor_x;
            self.scratch[index].y = self.scratch[parent].cursor_y + cross_off;
            self.scratch[parent].cursor_x = (self.scratch[parent].cursor_x + cw).min(MAX_PX);
        }
    }

    // @INVARIANT A row and a column count the children of a spread in their `next_line_start`, which only the line of a wrapping
    // row reads. `align_wrap_line` keeps the free width, the count and the next child of a spread line in the free
    // width, the expand count and the free height of the row. After Pass 3 only `calculate_stack_line` reads one of
    // them in a wrapping row, the free width of a stack on one line, which Pass 2 stores at 0 or above, the value its
    // line keeps there
    #[cold]
    #[inline(never)]
    fn place_spread_child<const ALIGNS_BASELINES: bool>(&mut self, index: usize, parent: usize, p_flags: u32) {
        self.place_flow_child::<ALIGNS_BASELINES>(index, parent, p_flags);
        let mode = container_mode(p_flags);
        let is_first = index as u32 == self.intrinsic[parent].first_child;
        let node = &mut self.scratch[parent];
        let (free, count, k) = if mode == CONTAINER_ROW || mode == CONTAINER_COL {
            let k = if is_first { 0 } else { node.next_line_start };
            node.next_line_start = k + 1;
            let free = if mode == CONTAINER_ROW {
                node.remaining_free_w
            } else {
                node.remaining_free_h
            };
            (free, self.intrinsic[parent].child_count, k)
        } else {
            let k = node.remaining_free_h as u32;
            node.remaining_free_h += 1;
            (node.remaining_free_w, node.remaining_expand_w_count, k)
        };
        let offset = calculate_spread_offset(free, count, k);
        let child = &mut self.scratch[index];
        if mode == CONTAINER_COL {
            child.y = (child.y + offset).min(MAX_PX);
        } else {
            child.x = (child.x + offset).min(MAX_PX);
        }
    }

    // @PERF Runs once per line out of the loop of `place_elements` and takes its three arguments in registers. Three slices
    // of the solver as arguments went through the stack, and inlined into the loop the line start made the place and emit
    // row of the dashboard 6 % slower
    #[inline(never)]
    fn start_wrap_line<const ALIGNS_BASELINES: bool>(&mut self, row: usize, line_start: u32, is_first_line: bool) {
        let row_element = &self.frame.elements()[row];
        let flags = row_element.layout_flags;
        let pad_left = i32::from(row_element.padding[3]);
        let inner_w = i64::from(self.scratch[row].inner_w);
        let line = if breaks_greedy_lines(flags) {
            let gap = i64::from(row_element.gap);
            self.measure_greedy_line::<ALIGNS_BASELINES>(row, line_start, inner_w, gap)
        } else {
            calculate_stack_line(&self.scratch, &self.intrinsic, row, line_start)
        };
        if !is_first_line {
            let line_gap = read_line_gap(&self.frame.ext_words, &self.frame.elements()[row]);
            let line_end = i64::from(self.scratch[row].line_max_h) + line_gap;
            let cursor_y = i64::from(self.scratch[row].cursor_y) + line_end;
            self.scratch[row].cursor_y = cursor_y.min(MAX_PX.into()) as i32;
        }
        // A line is at most as wide as the inner width or alone on its line, so its free width lies between 0 and `MAX_PX`
        let free = (inner_w - line.w).max(0) as i32;
        let inner_x = self.scratch[row].x + pad_left;
        // @PERF The scroll shares the test of the alignment, so a line of a wrap that neither aligns nor scrolls tests no more
        // than it did before the scroll
        let start_x = if (flags & (MAIN_ALIGN_MASK | LAYOUT_SCROLL_X)) != 0 {
            self.calculate_wrap_line_start(row, line_start, &line, free, inner_x)
        } else {
            inner_x
        };
        let node = &mut self.scratch[row];
        node.cursor_x = start_x.min(MAX_PX);
        // The height of a line is the tallest stored height in it
        node.line_max_h = line.h as i32;
        node.next_line_start = line.next_line_start;
        if ALIGNS_BASELINES && (flags & CROSS_ALIGN_MASK) == BASELINE_CROSS {
            self.start_baseline_line(row, line_start, line.next_line_start);
        }
    }

    fn place_masonry_children(&mut self, parent: usize, origin_x: i64, origin_y: i64) -> i64 {
        let first = self.intrinsic[parent].first_child as usize;
        if first == 0 {
            return 0;
        }
        let gap = self.frame.elements()[parent].gap as i64;
        let inner_w = i64::from(self.scratch[parent].inner_w);
        let stride = (i64::from(self.scratch[first].w) + gap).max(1);
        let columns = ((inner_w + gap) / stride).clamp(1, MAX_MASONRY_COLS as i64);
        let element = self.frame.elements()[parent];
        let line_gap = read_line_gap(&self.frame.ext_words, &element);
        // A spread masonry keeps its columns one stride apart at the start
        let offset_x = if (element.layout_flags & MAIN_ALIGN_MASK) != 0 {
            let used_columns = columns.min(i64::from(self.intrinsic[parent].child_count));
            let free = (inner_w + gap - used_columns * stride).clamp(0, MAX_PX.into()) as i32;
            i64::from(calculate_main_lead(element.layout_flags, free))
        } else {
            0
        };
        // The column heights stay `i64` because a tall masonry runs past `MAX_PX`, and only the position of each
        // card is cut when it is stored
        let mut heights = [0i64; MAX_MASONRY_COLS];
        let mut child = first;
        while child != 0 {
            let column = (0..columns as usize).min_by_key(|&column| heights[column]).unwrap_or(0);
            let x = origin_x + offset_x + column as i64 * stride;
            self.scratch[child].x = x.min(MAX_PX.into()) as i32;
            self.scratch[child].y = (origin_y + heights[column]).min(MAX_PX.into()) as i32;
            heights[column] += i64::from(self.scratch[child].h) + line_gap;
            child = self.intrinsic[child].next_sibling as usize;
        }
        heights.into_iter().max().unwrap_or(0) - line_gap
    }

    // @INVARIANT Pass 0 keeps an offset inside `MAX_OFFSET_PX` or `MAX_OFFSET_PERMILLE`, and 10,000 thousandths reach ten inner
    // widths of the parent, so the position is cut to the bounds of a cursor
    #[cold]
    #[inline(never)]
    fn add_overlay_offset(&self, index: usize, parent: usize, position: [i32; 2]) -> [i32; 2] {
        let parent_node = &self.scratch[parent];
        let offset = self.read_offset_block(index, [parent_node.inner_w, parent_node.inner_h]);
        [HORIZONTAL, VERTICAL].map(|axis| {
            let at = i64::from(position[axis]) + offset[axis];
            at.clamp(-2 * i64::from(MAX_PX), MAX_PX.into()) as i32
        })
    }

    #[cold]
    #[inline(never)]
    fn apply_flow_offset(&mut self, index: usize) {
        let LayoutNodeScratch { x, y, .. } = self.scratch[index];
        let place = self.add_flow_offset(index, [x, y]);
        let node = &mut self.scratch[index];
        [node.x, node.y] = place;
    }

    fn add_flow_offset(&self, index: usize, [x, y]: [i32; 2]) -> [i32; 2] {
        if !self.frame.has_flow_offset(index) {
            return [x, y];
        }
        let LayoutNodeScratch { w, h, .. } = self.scratch[index];
        let offset = self.read_offset_block(index, [w, h]);
        [i64::from(x) + offset[0], i64::from(y) + offset[1]]
            .map(|at| at.clamp(-2 * i64::from(MAX_PX), MAX_PX.into()) as i32)
    }

    fn read_offset_block(&self, index: usize, base: [i32; 2]) -> [i64; 2] {
        let ext_words = &self.frame.ext_words;
        let ext_index = self.frame.elements()[index].ext_index;
        let mask = read_ext_mask(ext_words, ext_index);
        if (mask & EXT_OFFSET) == 0 {
            return [0; 2];
        }
        let block = ext_index as usize - 1 + count_ext_words_before(mask, EXT_OFFSET);
        let permille_bits = [EXT_OFFSET_X_PERMILLE, EXT_OFFSET_Y_PERMILLE];
        let scale_permille = i64::from(self.frame.calculate_block_scale(index));
        [HORIZONTAL, VERTICAL].map(|axis| {
            let offset = i64::from(ext_words[block + axis] as i32);
            if (mask & permille_bits[axis]) != 0 {
                i64::from(base[axis]) * offset / i64::from(MAX_PERMILLE)
            } else {
                let px = (offset * scale_permille).div_euclid(DEFAULT_SCALE_PERMILLE.into());
                px.clamp((-MAX_OFFSET_PX).into(), MAX_OFFSET_PX.into())
            }
        })
    }

    // @INVARIANT The preedit goes into a copy of the field text at the caret, so Passes 1 to 4 lay it out while
    // the guest buffer and the snapshot keep their text
    fn compose_preedit(&mut self, focus: FocusedField, preedit: &str) -> FocusedField {
        if preedit.is_empty() {
            return focus;
        }
        let Some(index) = self.find_field_index(focus.id) else {
            return focus;
        };
        let text = self.element_text(index);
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

    // @PERF Kept cold and out of line so the Pass 4 loop preserves registers and stack layout for non-pixel elements.
    // Inlined into the loop, dragging 100,006-element dashboards measured 1.1 to 2.6% slower alongside two DOOM views,
    // and 0.7 to 4.8% slower with four dashboards.
    // A picture draws its box through a slot that samples nothing until `place_images` hands it its GPU image. Its shadow
    // goes before it when the slot holds both, so a full slot drops the shadow and keeps the picture
    #[cold]
    #[inline(never)]
    fn emit_image_primitives(
        &mut self,
        index: usize,
        element: &UiElement,
        parent_clip: ClipRect,
        view_rect: ClipRect,
        out_primitives: &mut [GpuPrimitive],
        written: &mut usize,
        dropped: &mut usize,
        remaining_pixels: &mut u64,
    ) {
        if let Some(block) = self.find_color_block(index) {
            self.emit_color_field(
                index,
                element,
                block,
                parent_clip,
                out_primitives,
                written,
                dropped,
                remaining_pixels,
            );
            return;
        }
        let LayoutNodeScratch { x, y, w, h, .. } = self.solved_nodes()[index];
        let [size_word, mode] = self.frame.read_image_block(index);
        let dest = self.calculate_image_dest(index, element, size_word, mode);
        let opacity = u8::MAX - (mode >> IMAGE_TRANSPARENCY_SHIFT) as u8;
        if element.shadow_blur > 0 && *written + 1 < out_primitives.len() {
            let shadow = UiElement {
                bg_color: (IMAGE_SHADOW_ALPHA * u32::from(opacity) + 127) / 255,
                ..*element
            };
            let shadow_clip = self.find_shadow_clip(index, view_rect);
            let shadow = build_box_primitive(shadow, 0, x, y, w, h, shadow_clip, PRIM_KIND_SHADOW);
            *remaining_pixels = remaining_pixels.saturating_sub(shadow.calculate_drawn_area());
            out_primitives[*written] = shadow;
            *written += 1;
        } else if element.shadow_blur > 0 {
            *dropped += 1;
        }
        let border_sides = read_border_sides(&self.frame.ext_words, element);
        let primitive = build_box_primitive(*element, border_sides, x, y, w, h, parent_clip, PRIM_KIND_IMAGE);
        *remaining_pixels = remaining_pixels.saturating_sub(primitive.calculate_drawn_area());
        let is_nearest = (mode & IMAGE_PIXELATED) != 0;
        out_primitives[*written] = GpuPrimitive {
            shadow_blur: GpuPrimitive::pack_image_dest(dest),
            kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, IMAGE_SLOT_NONE),
            border_width_and_sides: primitive.border_width_and_sides
                | GpuPrimitive::pack_image_fields(dest, opacity, is_nearest),
            ..primitive
        };
        let start = self.frame.snap_text_offsets[index] as usize;
        let pixels = start..start + element.text_len as usize;
        // @SECURITY A host frame does not copy pixels or read a header, so its picture finds neither bytes nor an
        // encoded picture here, does not get a GPU image and draws its box
        let has_pixels = (self.frame.rgba_scratch.get(pixels.clone())).is_some_and(|bytes| !bytes.is_empty());
        let is_raw = is_raw_pixels(size_word, mode);
        let is_encoded =
            !is_raw && (self.frame.encoded_pictures.get(start)).is_some_and(|picture| picture.size_word != 0);
        if is_encoded {
            let drawn = &mut self.encoded_draws[start];
            *drawn = [0, 1].map(|axis| drawn[axis].max(dest[axis]).max(1));
            self.image_placements.push(ImagePlacement {
                primitive_index: *written,
                source: PlacedPicture::Encoded { picture: start as u32 },
            });
        } else if is_raw && has_pixels {
            self.image_placements.push(ImagePlacement {
                primitive_index: *written,
                source: PlacedPicture::Raw {
                    pixels,
                    offset: element.text_offset,
                    buffer_size: [size_word as u16, (size_word >> 16) as u16],
                },
            });
        } else if is_raw {
            *dropped += 1;
        }
        *written += 1;
    }

    #[cold]
    #[inline(never)]
    fn emit_color_field(
        &mut self,
        index: usize,
        element: &UiElement,
        [rgba, part]: [u32; 2],
        parent_clip: ClipRect,
        out_primitives: &mut [GpuPrimitive],
        written: &mut usize,
        dropped: &mut usize,
        remaining_pixels: &mut u64,
    ) {
        let field = self.calculate_content_rect(index);
        let [w, h] = [field.max_x - field.min_x, field.max_y - field.min_y];
        // @SECURITY The shader divides the place of a fragment by the size of the field
        if w <= 0 || h <= 0 {
            return;
        }
        let hsv = resolve_hsv(&self.color_memory, element.id.wrapping_sub(part.into()), rgba);
        let hue_rgba = Hsv {
            saturation: MAX_PERMILLE,
            value: MAX_PERMILLE,
            ..hsv
        }
        .to_rgba();
        let opaque = rgba | 0xFF;
        let place = find_place(hsv, rgba, part);
        let (field_color, handle_color) = match part {
            COLOR_FIELD_SQUARE => (hue_rgba, opaque),
            COLOR_FIELD_HUE => (0, hue_rgba),
            _ => (opaque, opaque),
        };
        let painted = UiElement {
            bg_color: field_color,
            border_width: 0,
            shadow_blur: 0,
            ..*element
        };
        let scale_permille = self.frame.scale_permille();
        let to_px = |px: u32| to_device_size(px, scale_permille).min(u8::MAX.into()) as u8;
        let size = (2 * u32::from(element.padding[3])).min(u8::MAX.into()) as u8;
        let handle = UiElement {
            bg_color: handle_color,
            border_color: COLOR_HANDLE_BORDER,
            border_width: to_px(COLOR_HANDLE_BORDER_PX),
            shadow_blur: to_px(COLOR_HANDLE_BLUR_PX),
            corner_radius: u16::from(size) / 2,
            ..UiElement::default()
        };
        let size = i32::from(size);
        let find_start = |start: i32, side: i32, place: u16| {
            let along = i64::from(side) * i64::from(place) / i64::from(MAX_PERMILLE);
            clamp_to_i32(i64::from(start) + along - i64::from(size / 2))
        };
        let [x, y] = [
            find_start(field.min_x, w, place[0]),
            find_start(field.min_y, h, place[1]),
        ];
        let primitives = [
            GpuPrimitive {
                kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_COLOR_FIELD, part),
                ..build_box_primitive(painted, 0, field.min_x, field.min_y, w, h, parent_clip, PRIM_KIND_BOX)
            },
            build_box_primitive(handle, 0, x, y, size, size, parent_clip, PRIM_KIND_BOX),
        ];
        for primitive in primitives {
            if *written == out_primitives.len() || *remaining_pixels == 0 {
                *dropped += 1;
                return;
            }
            *remaining_pixels = remaining_pixels.saturating_sub(primitive.calculate_drawn_area());
            out_primitives[*written] = primitive;
            *written += 1;
        }
    }

    // A box that every container up to the nearest scroll container holds whole casts its shadow up to that container or the
    // View, as a CSS `box-shadow` does, and a box that one of them cuts keeps its shadow inside its parent
    // @PERF The place loop passes the index and the function finds the parent clip again. A clip passed from the loop was
    // stored to the stack for every element and made the place and emit row of the dashboard 10 % slower
    #[cold]
    #[inline(never)]
    fn find_shadow_clip(&self, index: usize, view_rect: ClipRect) -> ClipRect {
        let elements = self.frame.elements();
        let read_box = |at: usize| {
            let LayoutNodeScratch { x, y, w, h, .. } = self.scratch[at];
            ClipRect::from_rect(x, y, w, h)
        };
        // @INVARIANT A top layer clips at the View while it shows, and a layer that hides lists no shadow
        let layer_clip = |at: usize| {
            if self.scratch[at].clip_rect.is_empty() {
                ClipRect::default()
            } else {
                view_rect
            }
        };
        if is_top_layer(elements[index].layout_flags) {
            return layer_clip(index);
        }
        let shadowed = read_box(index);
        let mut at = index;
        while at != 0 {
            at = elements[at].parent_index as usize;
            if (elements[at].layout_flags & SCROLL_BITS) != 0 {
                return self.scratch[at].clip_rect;
            }
            if !read_box(at).contains_rect(shadowed) {
                return self.calculate_content_clip(elements[index].parent_index as usize);
            }
            if is_top_layer(elements[at].layout_flags) {
                return layer_clip(at);
            }
        }
        view_rect
    }

    // @PERF A shadow outside the View is dropped before the walk up its containers, so a long list scrolled away pays one
    // test for each element with a shadow
    // @INVARIANT An element listed for its shadow or its padding comes after the containers between it and its nearest
    // listed ancestor, so every listed element has a listed parent, which the paint order of the sticky elements and
    // the scroll closings need
    #[cold]
    #[inline(never)]
    fn list_shown_shadow(&mut self, index: usize, view_rect: ClipRect) {
        let LayoutNodeScratch { x, y, w, h, .. } = self.scratch[index];
        if w <= 0 || h <= 0 {
            return;
        }
        let pad = i32::from(self.frame.elements()[index].shadow_blur) * 2;
        let shadow_box = ClipRect::from_rect(x - pad, y - pad, w + pad * 2, h + pad * 2);
        if view_rect.intersect(shadow_box).is_empty()
            || (self.find_shadow_clip(index, view_rect))
                .intersect(shadow_box)
                .is_empty()
        {
            return;
        }
        self.list_with_containers(index);
    }

    fn list_with_containers(&mut self, index: usize) {
        let first = self.visible_indices.len();
        let last_listed = self.visible_indices.last().copied();
        let mut at = index;
        while at != 0 {
            at = self.frame.elements()[at].parent_index as usize;
            if last_listed.is_some_and(|last| at as u32 <= last) {
                break;
            }
            self.visible_indices.push(at as u32);
        }
        self.visible_indices[first..].reverse();
        self.visible_indices.push(index as u32);
    }

    fn calculate_image_dest(&self, index: usize, element: &UiElement, size_word: u32, mode: u32) -> [u32; 2] {
        let LayoutNodeScratch { w, h, .. } = self.solved_nodes()[index];
        let content = [
            w - i32::from(element.padding[1]) - i32::from(element.padding[3]),
            h - i32::from(element.padding[0]) - i32::from(element.padding[2]),
        ];
        let content = content.map(|side| i64::from(side.max(0)));
        let size = self.frame.build_image_size(index, size_word, mode);
        size.calculate_dest(mode & IMAGE_FIT_MASK, content)
    }

    // The clip of an ancestor of a picture the solve left out is the clip of its parent cut by its box and grown by one size
    // on each axis it scrolls, with the rectangle of the View above the root, and its stop clip the same grown by one size
    // and a half. An ancestor takes its clips once per solve, top down from the nearest one this solve already wrote, so a
    // solve pays its left out pictures and their ancestors. A path slot whose file is not here has the size of the guest or
    // 0, and a box without area meets a clip by its point, so a gallery whose pictures all start at 0 by 0 fetches what the
    // View shows.
    // An ancestor box without area counts one pixel on that axis, so a wrapper that fits a picture of 0 by 0 lets it fetch.
    // A top layer takes the View above it while it shows and an empty clip while it hides, as its draw does, and a picture
    // a compaction hid takes no slot
    #[cold]
    #[inline(never)]
    fn collect_margin_pictures(&mut self, view_rect: ClipRect) {
        let mut margin_pictures = mem::take(&mut self.margin_pictures);
        let mut wanted = mem::take(&mut self.wanted_path_slots);
        let mut kept = mem::take(&mut self.kept_path_slots);
        let mut clips = mem::take(&mut self.margin_clips);
        let mut walk = mem::take(&mut self.margin_walk);
        self.margin_solve += 1;
        let solve = self.margin_solve;
        #[cfg(test)]
        let mut clip_count = 0;
        let elements = self.frame.elements();
        if clips.len() < elements.len() {
            clips.resize(elements.len(), MarginClip::default());
        }
        let nodes = self.solved_nodes();
        let read_box = |index: usize| {
            let LayoutNodeScratch { x, y, w, h, .. } = nodes[index];
            ClipRect::from_rect(x, y, w, h)
        };
        let read_clips_above = |clips: &[MarginClip], index: usize| match index {
            0 => [view_rect; 2],
            _ if is_top_layer(elements[index].layout_flags) => {
                if self.frame.find_top_layer(index).is_some_and(|layer| layer.is_shown) {
                    [view_rect; 2]
                } else {
                    [ClipRect::default(); 2]
                }
            }
            _ => {
                let above = clips[elements[index].parent_index as usize];
                [above.clip, above.stop]
            }
        };
        let meets = |clip: ClipRect, picture_box: ClipRect| {
            if picture_box.is_empty() {
                clip.contains(picture_box.min_x, picture_box.min_y)
            } else {
                !clip.intersect(picture_box).is_empty()
            }
        };
        for &EncodedLeaf { element, picture } in &self.frame.encoded_leaves {
            let slot = self.frame.encoded_pictures[picture as usize];
            let is_drawn = self.encoded_draws[picture as usize] != [0; 2];
            if is_drawn {
                if slot.is_path {
                    kept.push(picture);
                }
                continue;
            }
            let is_pending_path = slot.is_pending_path();
            if slot.size_word == 0 && !is_pending_path {
                continue;
            }
            let index = element as usize;
            if (elements[index].layout_flags & HOST_HIDDEN) != 0 {
                continue;
            }
            walk.clear();
            let mut child = index;
            while child != 0 && !is_top_layer(elements[child].layout_flags) {
                let parent = elements[child].parent_index as usize;
                if clips[parent].solve == solve {
                    break;
                }
                walk.push(parent as u32);
                child = parent;
            }
            for &ancestor in walk.iter().rev() {
                let ancestor = ancestor as usize;
                let [clip_above, stop_above] = read_clips_above(&clips, ancestor);
                let LayoutNodeScratch { x, y, w, h, .. } = nodes[ancestor];
                let ancestor_box = ClipRect::from_rect(x, y, w.max(1), h.max(1));
                let flags = elements[ancestor].layout_flags;
                clips[ancestor] = MarginClip {
                    clip: grow_scrolled(clip_above.intersect(ancestor_box), flags, 2),
                    stop: grow_scrolled(stop_above.intersect(ancestor_box), flags, 3),
                    solve,
                };
            }
            #[cfg(test)]
            {
                clip_count += walk.len();
            }
            let picture_box = read_box(index);
            let [clip, stop] = read_clips_above(&clips, index);
            if slot.is_path && meets(stop, picture_box) {
                kept.push(picture);
            }
            let is_in_margin = if is_pending_path {
                meets(clip, picture_box)
            } else {
                !clip.intersect(picture_box).is_empty()
            };
            if !is_in_margin {
                continue;
            }
            let shown = match index {
                0 => view_rect,
                _ => nodes[elements[index].parent_index as usize].clip_rect,
            };
            let distance = calculate_distance(shown, picture_box);
            if is_pending_path {
                wanted.push(MarginPicture {
                    picture,
                    drawn: [0; 2],
                    distance,
                });
                continue;
            }
            let [size_word, mode] = self.frame.read_image_block(index);
            let dest = self.calculate_image_dest(index, &elements[index], size_word, mode);
            margin_pictures.push(MarginPicture {
                picture,
                drawn: dest.map(|side| side.max(1)),
                distance,
            });
        }
        // A picture that several elements show keeps the nearest of them
        margin_pictures.sort_unstable_by_key(|margin| (margin.picture, margin.distance));
        margin_pictures.dedup_by_key(|margin| margin.picture);
        margin_pictures.sort_unstable_by_key(|margin| (margin.distance, margin.picture));
        wanted.sort_unstable_by_key(|margin| (margin.picture, margin.distance));
        wanted.dedup_by_key(|margin| margin.picture);
        wanted.sort_unstable_by_key(|margin| (margin.distance, margin.picture));
        kept.sort_unstable();
        kept.dedup();
        self.margin_pictures = margin_pictures;
        self.wanted_path_slots = wanted;
        self.kept_path_slots = kept;
        self.margin_clips = clips;
        self.margin_walk = walk;
        #[cfg(test)]
        {
            self.margin_clip_count = clip_count;
        }
    }

    // @PERF Stays cold and out of line like `emit_image_primitives`, so the emit loop keeps its registers for the
    // elements with no paint
    #[cold]
    #[inline(never)]
    fn apply_paint(&mut self, index: usize, is_pressed: bool, element: &mut UiElement) {
        let record_start = element.ext_index as usize - 1;
        let mask = self.frame.ext_words[record_start];
        if (mask & (EXT_HOVER_PAINT | EXT_ACTIVE_PAINT)) == 0 {
            return;
        }
        if self.owners.is_empty() {
            self.collect_owners();
        }
        let owner = self.owners[index];
        if self.hover_chain.binary_search_by(|probe| owner.cmp(probe)).is_err() {
            return;
        }
        let record = &self.frame.ext_words[record_start..];
        if (mask & EXT_ACTIVE_PAINT) != 0
            && self.hover_chain[0] == owner
            && self.frame.elements()[owner as usize].id != 0
        {
            self.is_hot_pressable = true;
        }
        let has_hover = (mask & EXT_HOVER_PAINT) != 0;
        let scale_permille = self.frame.calculate_block_scale(index);
        // The lengths at rest and at full size, which only an element that follows a track holds apart
        let cq_lengths = if (mask & EXT_CQ_LERP) != 0 {
            let node = self.frame.find_cq_node(index);
            node.map(|node| [CqLengths::from_element(element), node.full])
        } else {
            None
        };
        if has_hover {
            let fields = mask >> EXT_HOVER_FIELDS_SHIFT;
            paint_fields(element, fields, &record[1..], scale_permille, cq_lengths);
        }
        if is_pressed && (mask & EXT_ACTIVE_PAINT) != 0 {
            let start = if has_hover { 1 + EXT_PAINT_BLOCK_WORDS } else { 1 };
            let fields = mask >> EXT_ACTIVE_FIELDS_SHIFT;
            paint_fields(element, fields, &record[start..], scale_permille, cq_lengths);
        }
    }

    // @INVARIANT Pass 0 keeps every parent before its children, so one forward loop hands each element that does not take
    // the pointer the owner of its parent
    #[cold]
    #[inline(never)]
    fn collect_owners(&mut self) {
        for (i, element) in self.frame.elements().iter().enumerate() {
            let owner = if takes_pointer(element) {
                i as u32
            } else if i == 0 {
                NO_OWNER
            } else {
                self.owners[element.parent_index as usize]
            };
            self.owners.push(owner);
        }
    }

    // @INVARIANT The walk climbs to lower indices, so the chain falls and the paint finds an owner on it by a binary search
    // It ends at a top layer as `collect_hover_ids` does, so the paint of the Host and `ui.is_hovered` of a guest agree
    // @PERF Stays out of line, so the branches of `takes_pointer` stay out of `emit_primitives`. With it inlined the two hit test
    // and emit rows of the dashboard were 1 to 2 % slower
    #[inline(never)]
    fn collect_hover_chain(&mut self, hot_index: usize) {
        self.hover_chain.clear();
        let mut index = hot_index;
        loop {
            let element = &self.frame.elements()[index];
            if element.id == DISABLED_ID {
                return;
            }
            if takes_pointer(element) {
                self.hover_chain.push(index as u32);
            }
            if index == 0 || is_top_layer(element.layout_flags) {
                return;
            }
            index = element.parent_index as usize;
        }
    }

    // @INVARIANT The box inside the padding clips the text, the caret and the children of a field, while its
    // clip_rect stays the outer box, so a press on the padding still finds the field
    fn calculate_content_clip(&self, index: usize) -> ClipRect {
        let element = &self.frame.elements()[index];
        let scratch = &self.scratch[index];
        if !is_text_input(element.layout_flags) {
            return scratch.clip_rect;
        }
        let inner_box = ClipRect::from_rect(
            scratch.x + i32::from(element.padding[3]),
            scratch.y + i32::from(element.padding[0]),
            scratch.inner_w,
            scratch.inner_h,
        );
        scratch.clip_rect.intersect(inner_box)
    }

    // The last x inside the box of a field that wraps where its whole caret shows, since the clip of the field cuts it past
    // that edge.
    #[cold]
    #[inline(never)]
    fn calculate_caret_edge(&self, index: usize, caret_w: i64) -> i64 {
        let LayoutNodeScratch { x, inner_w, .. } = self.scratch[index];
        let text_left = i64::from(x) + i64::from(self.frame.elements()[index].padding[3]);
        text_left + (i64::from(inner_w) - caret_w).max(0)
    }

    // @INVARIANT While `follows_caret` holds the scroll keeps the caret inside the field, no scroll leaves empty
    // space after the end of the text, and the glyphs are laid out from byte 0 of the line, so their subpixel
    // phases stay the same at every scroll
    fn solve_field_scroll(&mut self, index: usize, focus: FocusedField, metrics: &mut impl FontMetrics) -> SolvedField {
        let element = self.frame.elements()[index];
        let scratch = self.scratch[index];
        let [inner_w, inner_h] = [scratch.inner_w, scratch.inner_h].map(i64::from);
        let mut lines = mem::take(&mut self.field_lines);
        let text = self.element_text(index);
        let size = self.find_text_size(index, metrics);
        let caret = text.floor_char_boundary(focus.caret);
        let mut solved = SolvedField {
            index,
            ..SolvedField::default()
        };
        if (element.layout_flags & LAYOUT_TEXT_WRAP) == 0 {
            let caret_x = i64::from(measure_unwrapped_text(size, &text[..caret], true).w);
            let text_w = i64::from(measure_unwrapped_text(size, text, true).w);
            let caret_w = to_device_size(CARET_WIDTH_PX, self.frame.scale_permille());
            let visible_w = (inner_w - i64::from(caret_w)).max(0);
            let mut scroll_x = i64::from(focus.scroll_x);
            if focus.follows_caret {
                scroll_x = scroll_x.clamp(caret_x - visible_w, caret_x);
            }
            solved.max_scroll_x = (text_w - visible_w).max(0);
            solved.scroll_x = scroll_x.clamp(0, solved.max_scroll_x);
            return solved;
        }
        for_each_text_line(text, size, Some(inner_w), false, |_, line, _, offset| {
            lines.push(offset..offset + line.len());
            ControlFlow::Continue(())
        });
        let caret_line = lines.iter().rposition(|line| line.start <= caret).unwrap_or(0);
        solved.caret_line_start = lines.get(caret_line).map_or(0, |line| line.start);
        let line_h = i64::from(size.line_height());
        let caret_y = caret_line as i64 * line_h;
        let mut scroll_y = i64::from(focus.scroll_y);
        if focus.follows_caret {
            scroll_y = scroll_y.max(caret_y + line_h - inner_h).min(caret_y);
        }
        solved.max_scroll_y = (lines.len() as i64 * line_h - inner_h).max(0);
        solved.scroll_y = scroll_y.clamp(0, solved.max_scroll_y);
        self.field_lines = lines;
        solved
    }

    fn find_text_size<'m, M: FontMetrics>(&self, index: usize, metrics: &'m mut M) -> &'m mut M::Size {
        self.frame.find_text_size(index, metrics)
    }

    fn for_each_visible_element_line<M: FontMetrics>(
        &self,
        index: usize,
        metrics: &mut M,
        mut on_line: impl FnMut(&mut M::Size, ElementLine<'_>),
    ) {
        if self.frame.has_inline_kind(index, PARAGRAPH_FLOW) {
            self.for_each_visible_fragment(index, metrics, &mut on_line);
            return;
        }
        let element = self.frame.elements()[index];
        let flags = element.layout_flags;
        let scratch = self.solved_nodes()[index];
        let clip = self.calculate_content_clip(index);
        if clip.is_empty() {
            return;
        }
        let font_size = resolve_font_size(element.font_size);
        let size = self.find_text_size(index, metrics);
        let line_h = i64::from(size.line_height());
        let ascent = i64::from(size.ascent());
        let inner_w = i64::from(scratch.inner_w);
        let inner_h = i64::from(scratch.inner_h);
        let wrap_limit = ((flags & LAYOUT_TEXT_WRAP) != 0).then_some(inner_w);
        let [halves_h, _] = calculate_text_halves_hv(flags);

        let text = self.element_text(index);
        let field = self.solved_field.filter(|field| field.index == index);
        let max_lines = if field.is_none() {
            calculate_max_lines(element.font_size, inner_h, line_h)
        } else {
            i64::MAX
        };
        let cuts = max_lines != i64::MAX;
        let ellipsis_26_6: i64 = if cuts {
            (ELLIPSIS.chars())
                .map(|ch| i64::from(size.measure_advance_26_6(ch)))
                .sum()
        } else {
            0
        };
        let base_y_offset = calculate_text_top(text, size, flags, inner_w, inner_h, max_lines);
        let scroll_offset = if (flags & SCROLL_BITS) != 0 {
            let record = self.frame.find_scroll_record(index);
            record.map_or([0; 2], |at| self.frame.scroll_containers[at].offset)
        } else {
            [0; 2]
        };
        let scroll_x = i64::from(scroll_offset[0]) + field.map_or(0, |field| field.scroll_x);
        let scroll_y = i64::from(scroll_offset[1]) + field.map_or(0, |field| field.scroll_y);
        let text_origin_x = i64::from(scratch.x) + (element.padding[3] as i64) - scroll_x;
        let text_origin_y = i64::from(scratch.y) + (element.padding[0] as i64) - scroll_y + base_y_offset;

        let mut line_index = 0i64;
        for_each_text_line(
            text,
            size,
            wrap_limit,
            halves_h != 0,
            |size, line_str, line_w_px, byte_offset| {
                if line_index == max_lines {
                    return ControlFlow::Break(());
                }
                let top_y = text_origin_y + line_index * line_h;
                let bottom_y = top_y + line_h;
                line_index += 1;

                if top_y >= clip.max_y as i64 {
                    return ControlFlow::Break(());
                }
                if bottom_y <= clip.min_y as i64 {
                    return ControlFlow::Continue(());
                }

                let full_len = line_str.len();
                let (line_str, ellipsis) = if cuts {
                    let line_end = byte_offset + line_str.len();
                    let is_last = line_index == max_lines && text[line_end..].chars().any(|ch| !ch.is_whitespace());
                    let hidden_end = if is_last { text.len() } else { line_end };
                    cut_line(size, line_str, inner_w, ellipsis_26_6, is_last, hidden_end)
                } else {
                    (line_str, None)
                };
                let drawn_w = match ellipsis {
                    Some(ellipsis) => ellipsis.end_x,
                    None if line_str.len() < full_len => i64::from(measure_unwrapped_text(size, line_str, true).w),
                    None => line_w_px,
                };
                let start_x = if halves_h != 0 {
                    text_origin_x + (((inner_w - drawn_w).max(0) * halves_h) >> 1)
                } else {
                    text_origin_x
                };
                on_line(
                    size,
                    ElementLine {
                        text: line_str,
                        byte_offset,
                        start_x,
                        top_y,
                        line_h,
                        ascent,
                        font_size,
                        ellipsis,
                        phase: 0,
                        fragment_w: None,
                    },
                );
                ControlFlow::Continue(())
            },
        );
    }
}

impl TextSink for &mut LayoutSolver {
    fn borrow_text(&mut self, element: &mut UiElement, text: &str) -> bool {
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
                TextPart::Char(character) => self.frame.text_scratch.push(character),
                TextPart::U32(value) => {
                    let _ = write!(self.frame.text_scratch, "{value}");
                }
                TextPart::I32(value) => {
                    let _ = write!(self.frame.text_scratch, "{value}");
                }
            }
        }
        element.text_offset = start as u32;
        element.text_len = (self.frame.text_scratch.len() - start) as u32;
        true
    }
}

impl ElementSink for &mut LayoutSolver {
    type Key = ();

    fn write_element(&mut self, mut element: UiElement) -> bool {
        if self.frame.elements.is_empty() {
            element.parent_index = u32::MAX;
        }
        let mask = read_ext_mask(&self.frame.ext_words, element.ext_index);
        if (mask & (EXT_SIZING | EXT_IMAGE)) != 0
            || (element.layout_flags & LEAF_KIND_MASK) == PIXELS_LEAF
            || is_top_layer(element.layout_flags)
        {
            element.layout_flags |= LAYOUT_HOST_SIZED;
        }
        if let Some(block) = find_layout_block(&self.frame.ext_words, element.ext_index, EXT_SIZING) {
            let view = self.frame.ext_words[block + 3];
            let index = self.frame.elements.len();
            if view != 0
                && let Some(sized) = ViewSized::from_element(index, &element, view)
            {
                self.frame.view_sized.push(sized);
            }
        }
        if (mask & EXT_VIRTUAL_LIST) != 0 {
            element.layout_flags |= LAYOUT_HOST_VIRTUAL;
            self.frame
                .record_virtual_list(element.parent_index, element.ext_index as usize);
        }
        if (mask & EXT_MORE) != 0 {
            let index = self.frame.elements.len();
            self.frame.record_link(index, &element);
        }
        if (element.layout_flags & (SCROLL_BITS | STICKY_BITS | LAYOUT_OPTIONAL)) != 0 {
            self.frame.record_marked_element(&mut element);
        }
        resolve_side(&mut element);
        self.frame.aligns_baselines |= (element.layout_flags & CROSS_ALIGN_MASK) == BASELINE_CROSS;
        self.frame.has_cut_tooltips |= (element.a11y_flags & A11Y_TOOLTIP_WHEN_CUT) != 0;
        self.frame.awaits_paragraphs |= container_mode(element.layout_flags) == CONTAINER_PARAGRAPH;
        self.frame.awaits_tables |= container_mode(element.layout_flags) == CONTAINER_TABLE;
        self.frame.elements.push(CacheAlignedElement(element));
        self.frame.snap_text_offsets.push(element.text_offset);
        true
    }

    fn read_element_link(&self, index: u32, _count: u32) -> (u32, u32) {
        let element = &self.frame.elements()[index as usize];
        (element.parent_index, element.layout_flags)
    }

    fn borrow_picture(&mut self, _element: &mut UiElement, _bytes: &[u8]) -> bool {
        true
    }

    fn ext_table(&self) -> &[u32] {
        &self.frame.ext_words
    }

    fn find_ext_index(&self, record: &[u32]) -> u32 {
        self.frame.ext_index.find(&self.frame.ext_words, record)
    }

    fn write_ext(&mut self, record: &[u32]) -> u32 {
        let ext_index = self.find_ext_index(record);
        if ext_index != 0 {
            return ext_index;
        }
        let table = &mut self.frame.ext_words;
        if table.len() + record.len() > MAX_EXT_WORDS as usize {
            return 0;
        }
        table.extend_from_slice(record);
        // @PERF A frame of the host sink learns here that it holds lengths or cursor hints, once for each record, so
        // `write_element` keeps the body `Ui::emit` takes inline. With a push of the node there, every element of the
        // chrome paid a call and the frame of the Shell measured 3 % slower
        let mask = record.first().copied().unwrap_or(0);
        self.frame.awaits_cq_nodes |= (mask & EXT_CQ_LERP) != 0;
        self.frame.has_cursor_hints |= (mask & EXT_CURSOR_MASK) != 0;
        self.frame.has_flow_offsets |= (mask & EXT_OFFSET) != 0;
        let ext_index = (self.frame.ext_words.len() - record.len()) as u32 + 1;
        self.frame.ext_index.insert(record, ext_index);
        ext_index
    }

    fn mark_root(&mut self, _element_count: u32) {}
}

impl HostSink for &mut LayoutSolver {
    fn mark_device_px_element(&mut self, index: u32) {
        self.frame.device_px_elements.push(index);
    }

    fn record_text_input(&mut self, index: u32, capacity: u32) {
        let element = self.frame.elements()[index as usize];
        if !is_text_input_id(element.id) {
            return;
        }
        self.frame.text_inputs.push(TextInput {
            id: element.id,
            index: index as usize,
            guest_len: element.text_len,
            capacity,
            is_multiline: (element.layout_flags & LAYOUT_TEXT_WRAP) != 0,
            is_masked: false,
            is_read_only: false,
            text_start: element.text_offset,
            text_len: element.text_len,
        });
    }
}

pub fn measure_text_width(metrics: &mut impl FontMetrics, text: &str, font_size: u16) -> i32 {
    let size = metrics.find_size(resolve_font_size(font_size));
    measure_unwrapped_text(size, text, true).w
}

/// The lines a wrapped text takes in a box `width` device pixels wide, with the line breaks of the solve.
pub fn count_wrapped_lines(metrics: &mut impl FontMetrics, text: &str, font_size: u16, width: i32) -> usize {
    let size = metrics.find_size(resolve_font_size(font_size));
    count_text_lines(text, size, Some(i64::from(width))) as usize
}

/// The face and the size a solve draws `font_size` at, with the default size for a size of 0. The underline, the
/// strikethrough and the ellipsis bits pick no face, so they stay out.
pub fn resolve_font_size(font_size: u16) -> u16 {
    let px = match font_size & FONT_PX_MASK {
        0 => DEFAULT_FONT_PX,
        px => px,
    };
    (font_size & FONT_FACE_BITS) | px
}

// @INVARIANT A text input and a top layer of the placement 5 have an id other than 0, which Pass 0 checks for a guest
// and the shell keeps for its frames, so an element with the id 0 takes the pointer only by a bit. The panel of a modal
// takes it, so a press on its text is no press on the backdrop. `collect_owners` asks this for every element of the
// frame, so the two cheap tests come first
#[inline(always)]
pub(crate) const fn takes_pointer(element: &UiElement) -> bool {
    if (element.a11y_flags & (A11Y_TAKES_POINTER | A11Y_MODAL)) != 0 {
        return true;
    }
    if element.id == 0 {
        return false;
    }
    let flags = element.layout_flags;
    element.id == DISABLED_ID || is_text_input(flags) || (flags & PLACEMENT_MASK) == TOP_LAYER
}

fn find_nearest_char_boundary(
    size: &mut impl SizeMetrics,
    text: &str,
    target_26_6: i64,
    picks_glyph_cell: bool,
) -> usize {
    let mut pen_x_26_6 = 0i64;
    for (index, ch) in text.char_indices() {
        let next_pen = pen_x_26_6 + i64::from(size.measure_advance_26_6(ch));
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
        return text.char_indices().next_back().map_or(0, |(index, _)| index);
    }
    text.len()
}

#[inline(always)]
fn cut_line<'a>(
    size: &mut impl SizeMetrics,
    line: &'a str,
    inner_w: i64,
    ellipsis_26_6: i64,
    is_last: bool,
    hidden_end: usize,
) -> (&'a str, Option<LineEllipsis>) {
    let limit_26_6 = inner_w * 64;
    let room_26_6 = limit_26_6 - ellipsis_26_6;
    let mut pen_26_6 = 0i64;
    let mut end = 0;
    let mut end_pen_26_6 = 0;
    let mut fitting_end = 0;
    let mut chars_before_ellipsis = 0;
    let mut overflows = false;
    for (index, ch) in line.char_indices() {
        pen_26_6 += i64::from(size.measure_advance_26_6(ch));
        if pen_26_6 > limit_26_6 {
            overflows = true;
            break;
        }
        if !ch.is_whitespace() {
            fitting_end = index + ch.len_utf8();
        }
        if pen_26_6 <= room_26_6 && !ch.is_whitespace() {
            end = index + ch.len_utf8();
            end_pen_26_6 = pen_26_6;
            chars_before_ellipsis += 1;
        }
    }
    if !overflows && !is_last {
        return (line, None);
    }
    // A box too narrow for three characters and the ellipsis keeps the whole characters it holds, so a narrow tab shows
    // letters
    if chars_before_ellipsis < MIN_CHARS_BEFORE_ELLIPSIS && !line.trim().is_empty() {
        return (&line[..fitting_end], None);
    }
    let ellipsis = LineEllipsis {
        x: (end_pen_26_6 + 63) >> 6,
        end_x: (end_pen_26_6 + ellipsis_26_6 + 63) >> 6,
        hidden_end,
    };
    (&line[..end], Some(ellipsis))
}

// First glyph pen starts at `start_x` plus `phase` (26.6 subpixel offset). Paragraph fragments supply an explicit `fragment_w`.
#[rustfmt::skip]
struct ElementLine<'a> {
    text        : &'a str,
    byte_offset : usize,
    start_x     : i64,
    top_y       : i64,
    line_h      : i64,
    ascent      : i64,
    font_size   : u16,
    ellipsis    : Option<LineEllipsis>,
    phase       : u8,
    fragment_w  : Option<i64>,
}

impl ElementLine<'_> {
    fn find_byte_at(&self, size: &mut impl SizeMetrics, text: &str, x: i64, picks_glyph_cell: bool) -> usize {
        match self.ellipsis {
            Some(ellipsis) if x >= ellipsis.x && picks_glyph_cell => {
                let hidden = text[..ellipsis.hidden_end].trim_end_matches(['\r', '\n']);
                (hidden.char_indices().next_back()).map_or(self.byte_offset, |(index, _)| index)
            }
            Some(ellipsis) if x >= ellipsis.x => ellipsis.hidden_end,
            _ => {
                let x_26_6 = i64::from(clamp_to_i32(x)) * 64 - i64::from(self.phase);
                let offset = find_nearest_char_boundary(size, self.text, x_26_6, picks_glyph_cell);
                self.byte_offset + offset
            }
        }
    }

    // Horizontal distance from `start_x` to `byte` on this line. Paragraph fragments round down to match the next fragment's
    // start edge without gaps or overlap, while other lines round up.
    fn measure_to(&self, size: &mut impl SizeMetrics, byte: usize) -> i64 {
        let prefix = &self.text[..byte - self.byte_offset];
        match self.fragment_w {
            Some(w) if prefix.len() == self.text.len() => w,
            Some(_) => {
                let advances = prefix.chars().map(|ch| i64::from(size.measure_advance_26_6(ch)));
                (i64::from(self.phase) + advances.sum::<i64>()) >> 6
            }
            None => measure_unwrapped_text(size, prefix, true).w.into(),
        }
    }

    fn end_byte(&self) -> usize {
        self.ellipsis
            .map_or(self.byte_offset + self.text.len(), |ellipsis| ellipsis.hidden_end)
    }
}

#[derive(Copy, Clone)]
struct LineEllipsis {
    x: i64,
    end_x: i64,
    hidden_end: usize,
}

// Target text element for a press or drag. `is_on_line` is true when the pointer falls on its paragraph line, allowing
// text inside an inline box to match above and below the text's own vertical bounds.
struct SelectableText {
    index: usize,
    is_on_line: bool,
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

#[rustfmt::skip]
#[derive(Copy, Clone, Default)]
struct SolvedField {
    index            : usize,
    scroll_x         : i64,
    scroll_y         : i64,
    max_scroll_x     : i64,
    max_scroll_y     : i64,
    caret_line_start : usize,
}

struct ComposedField {
    index: usize,
    text: String,
    preedit: Range<usize>,
}

struct ImagePlacement {
    primitive_index: usize,
    source: PlacedPicture,
}

// The grown clip of an element for the decode margin and its stop clip for the fetches of paths, with the call of
// `collect_margin_pictures` that wrote them
#[derive(Copy, Clone, Default)]
struct MarginClip {
    clip: ClipRect,
    stop: ClipRect,
    solve: u64,
}

// An element of a frame that shows the encoded picture `picture`, which Pass 0 notes for the decode margin
#[derive(Copy, Clone)]
struct EncodedLeaf {
    element: u32,
    picture: u32,
}

enum PlacedPicture {
    Raw {
        pixels: Range<usize>,
        offset: u32,
        buffer_size: [u16; 2],
    },
    Encoded {
        picture: u32,
    },
}

struct BaselineLine {
    baseline: i64,
    depth: i64,
}

impl BaselineLine {
    fn h(&self) -> i64 {
        self.baseline + self.depth
    }
}

struct WrapLine {
    w: i64,
    h: i64,
    next_line_start: u32,
}

#[derive(Copy, Clone, PartialEq, Eq)]
struct PlaceKey {
    view_rect: ClipRect,
    scroll_epoch: u64,
    shown_anchor: Option<u32>,
    shown_line: u32,
}

// @INVARIANT Pass 0 bounds elements to the Frame Arena and copied text to `MAX_TEXT_BYTES`, so child counts, indices,
// and line counts all fit in `u32`. Root `0` has no parent and every child has index > 0, so `0` terminates child lists.
// @PERF Passes 2 to 4 read this node of every element in every solve, so its widths stay `i32` and an element takes
// 32 bytes. Widened to `i64` the node takes 40 bytes again
#[rustfmt::skip]
#[derive(Copy, Clone, Default)]
struct IntrinsicNode {
    pref_w                 : i32,
    used_child_w           : i32,
    child_count            : u32,
    expand_w_weight        : u32,
    text_lines             : u32,
    first_child            : u32,
    next_sibling           : u32,
    handed_out_child_count : u32,
}

// @PERF Pass 1 writes the maxima of every parent of a new frame, so they stay `i32` like the widths they come from
// and a parent takes 8 bytes
#[derive(Copy, Clone, Default)]
struct ChildWidthMaxima {
    max_child_w: i32,
    max_extra_per_weight: i32,
}

// The minimum widths stay `i32` like the preferred widths they are cut from. The sum over the children of a row
// stops at `MAX_PX`, and `hand_out_shrunk_widths` adds the exact room again
#[derive(Copy, Clone, Default)]
struct MinWidthNode {
    min_w: i32,
    child_min_w: i32,
}

#[rustfmt::skip]
#[derive(Copy, Clone)]
struct CompactUndo {
    index     : u32,
    intrinsic : IntrinsicNode,
    maxima    : ChildWidthMaxima,
    min       : MinWidthNode,
    mark      : u8,
}

#[rustfmt::skip]
#[derive(Copy, Clone, Default)]
struct CompactVisit {
    node          : u32,
    next_child    : u32,
    first_visible : u32,
    last_visible  : u32,
    visible_count : u32,
    undo_mark     : u32,
    hidden_mark   : u32,
    used_w        : i64,
    max_w         : i64,
    min_sum_w     : i64,
    min_max_w     : i64,
}

#[rustfmt::skip]
#[derive(Default)]
struct CompactState {
    marks        : Vec<u8>,
    undo         : Vec<CompactUndo>,
    hidden       : Vec<u32>,
    solve_marked : Vec<u32>,
    visits       : Vec<CompactVisit>,
    fixups       : Vec<CompactFixup>,
}

impl CompactState {
    fn is_dirty(&self) -> bool {
        !(self.undo.is_empty() && self.hidden.is_empty() && self.solve_marked.is_empty())
    }

    fn clear(&mut self) {
        self.marks.clear();
        self.undo.clear();
        self.hidden.clear();
        self.solve_marked.clear();
        self.visits.clear();
        self.fixups.clear();
    }
}

#[rustfmt::skip]
#[derive(Default)]
struct CqWalk {
    first_children : Vec<u32>,
    next_siblings  : Vec<u32>,
    sources        : Vec<u32>,
    hidden_tracks  : Vec<[u32; 2]>,
    path           : Vec<u32>,
}

#[derive(Copy, Clone)]
struct CompactFixup {
    row: u32,
    free_w: i32,
}

#[rustfmt::skip]
#[derive(Copy, Clone, Default)]
struct CqLengths {
    width         : u16,
    height        : u16,
    padding       : [u16; 4],
    gap           : u16,
    font_size     : u16,
    corner_radius : u16,
    shadow_blur   : u8,
}

impl CqLengths {
    fn from_element(element: &UiElement) -> Self {
        Self {
            width: element.width,
            height: element.height,
            padding: element.padding,
            gap: element.gap,
            font_size: element.font_size,
            corner_radius: element.corner_radius,
            shadow_blur: element.shadow_blur,
        }
    }

    // Each length converts like the same field of `UiElement`, and a length with no flag keeps its full size, so the lerp
    // leaves it as it is
    fn from_floor_block(block: &[u32], flags: u8, scale_permille: u16, full: &Self) -> Self {
        let has = |flag: u8| (flags & flag) != 0;
        let to_length = |px: u32| to_device_px(px & 0xFFFF, scale_permille).min(u16::MAX.into()) as u16;
        let to_size = |px: u32| to_device_size(px & 0xFFFF, scale_permille).min(u16::MAX.into()) as u16;
        let blur = (block[3] >> 16) & 0xFF;
        Self {
            width: if has(CQ_LERP_WIDTH) {
                to_size(block[4])
            } else {
                full.width
            },
            height: if has(CQ_LERP_HEIGHT) {
                to_size(block[4] >> 16)
            } else {
                full.height
            },
            padding: if has(CQ_LERP_PADDING) {
                [block[0], block[0] >> 16, block[1], block[1] >> 16].map(to_length)
            } else {
                full.padding
            },
            gap: if has(CQ_LERP_GAP) {
                to_length(block[2])
            } else {
                full.gap
            },
            font_size: if has(CQ_LERP_FONT_SIZE) {
                to_device_font_size((block[2] >> 16) as u16, scale_permille)
            } else {
                full.font_size
            },
            corner_radius: if has(CQ_LERP_RADIUS) {
                to_length(block[3])
            } else {
                full.corner_radius
            },
            shadow_blur: if has(CQ_LERP_SHADOW) {
                to_device_size(blur, scale_permille).min(u8::MAX.into()) as u8
            } else {
                full.shadow_blur
            },
        }
    }

    // The width and the height are written only on an axis the track moves, so a length of the View keeps what the last
    // resize wrote
    fn write_into(&self, flags: u8, element: &mut UiElement) {
        if (flags & CQ_LERP_WIDTH) != 0 {
            element.width = self.width;
        }
        if (flags & CQ_LERP_HEIGHT) != 0 {
            element.height = self.height;
        }
        element.padding = self.padding;
        element.gap = self.gap;
        element.font_size = self.font_size;
        element.corner_radius = self.corner_radius;
        element.shadow_blur = self.shadow_blur;
    }
}

#[rustfmt::skip]
#[derive(Copy, Clone, Default)]
struct CqNode {
    index       : u32,
    parent      : u32,
    source      : u32,
    track_floor : u16,
    track_ceil  : u16,
    flags       : u8,
    moves_width : bool,
    full        : CqLengths,
    floor       : CqLengths,
    full_pref_w : i32,
    progress    : u32,
}

impl CqNode {
    fn new(index: usize, parent: u32) -> Self {
        Self {
            index: index as u32,
            parent,
            ..Self::default()
        }
    }

    // The font keeps the bits of its face and its lines and takes the whole size nearest to its `26.6` size
    fn calculate_lengths(&self, font_px_26_6: u32) -> CqLengths {
        let lerp = |floor: u16, full: u16| calculate_cq_length(floor.into(), full.into(), self.progress) as u16;
        let [floor, full] = [self.floor, self.full];
        let font_px = (font_px_26_6 + 32) >> 6;
        CqLengths {
            width: lerp(floor.width, full.width),
            height: lerp(floor.height, full.height),
            padding: [0, 1, 2, 3].map(|side| lerp(floor.padding[side], full.padding[side])),
            gap: lerp(floor.gap, full.gap),
            font_size: (full.font_size & !FONT_PX_MASK) | font_px as u16,
            corner_radius: lerp(floor.corner_radius, full.corner_radius),
            shadow_blur: lerp(floor.shadow_blur.into(), full.shadow_blur.into()) as u8,
        }
    }

    // A font of 0 at full size moves from the default size
    fn calculate_font_px_26_6(&self) -> u32 {
        let font_px_26_6 = |font_size: u16| u32::from(resolve_font_size(font_size) & FONT_PX_MASK) << 6;
        let [floor, full] = [self.floor.font_size, self.full.font_size].map(font_px_26_6);
        calculate_cq_length(floor, full, self.progress)
    }
}

// The width and the height of the pixels of a picture, which are its logical size, and that size in device pixels with
// each side converted like any length
struct ImageSize {
    src: [i64; 2],
    natural: [i64; 2],
}

impl ImageSize {
    fn new(size_word: u32, scale_permille: u16) -> Self {
        let src = [size_word & 0xFFFF, size_word >> 16];
        Self {
            src: src.map(i64::from),
            natural: src.map(|px| to_device_size(px, scale_permille).into()),
        }
    }

    // Each natural side converts like a length, which the aspect can put one pixel off
    fn calculate_side(&self, given: i64, axis: usize) -> i64 {
        if given == self.natural[axis] {
            return self.natural[1 - axis];
        }
        self.calculate_aspect_side(given, axis)
    }

    // A broken picture and a picture of the host sink without a header read 0 by 0 pixels
    fn calculate_aspect_side(&self, given: i64, axis: usize) -> i64 {
        let [src, other] = [self.src[axis], self.src[1 - axis]];
        if src == 0 {
            return self.natural[1 - axis];
        }
        (2 * given * other + src) / (2 * src)
    }

    // Both sides come from the aspect alone, so a box with one side from `calculate_side` draws contain and cover at its
    // size, and a natural side next to a side of the box puts no contain past the box and no cover short of it
    fn calculate_dest(&self, fit: u32, content: [i64; 2]) -> [u32; 2] {
        let natural = self.natural;
        let by_width = [content[0], self.calculate_aspect_side(content[0], 0)];
        let by_height = [self.calculate_aspect_side(content[1], 1), content[1]];
        let fits_width = by_height[0] == content[0];
        let contain = if by_width[1] > content[1] || fits_width {
            by_height
        } else {
            by_width
        };
        let dest = match fit {
            _ if content == natural => natural,
            IMAGE_FIT_COVER if by_width[1] < content[1] || fits_width => by_height,
            IMAGE_FIT_COVER => by_width,
            IMAGE_FIT_FILL => content,
            IMAGE_FIT_NONE => natural,
            IMAGE_FIT_SCALE_DOWN if natural[0] <= contain[0] && natural[1] <= contain[1] => natural,
            _ => contain,
        };
        dest.map(|side| side.clamp(1, MAX_IMAGE_DEST.into()) as u32)
    }
}

#[derive(Copy, Clone)]
struct SizeBounds {
    min_w: i64,
    max_w: i64,
    min_h: i64,
    max_h: i64,
}

impl SizeBounds {
    fn read_sizing_block(ext_words: &[u32], ext_index: u32) -> Self {
        let Some(block) = find_layout_block(ext_words, ext_index, EXT_SIZING) else {
            return NO_SIZE_BOUNDS;
        };
        Self::read_block(ext_words, block)
    }

    fn read_block(ext_words: &[u32], block: usize) -> Self {
        let [width_word, height_word] = [ext_words[block], ext_words[block + 1]];
        let read_most = |word: u32| match word >> 16 {
            0 => i64::MAX,
            most => i64::from(most),
        };
        Self {
            min_w: i64::from(width_word & 0xFFFF),
            max_w: read_most(width_word),
            min_h: i64::from(height_word & 0xFFFF),
            max_h: read_most(height_word),
        }
    }

    // The least wins over the most, so a guest that writes `min > max` gets its least and no panic
    fn cut_width(self, w: i64) -> i64 {
        w.min(self.max_w).max(self.min_w)
    }

    fn cut_height(self, h: i64) -> i64 {
        h.min(self.max_h).max(self.min_h)
    }

    fn calculate_basis(self, element: &UiElement) -> i64 {
        self.cut_width(i64::from(element.width))
    }

    fn has_width_bound(self) -> bool {
        self.min_w > 0 || self.max_w != i64::MAX
    }
}

#[derive(Default)]
struct UnwrappedText {
    w: i32,
    line_count: u32,
}

/// An element whose width or height follows the View, with 0 on an axis the element sets itself.
#[derive(Copy, Clone)]
struct ViewSized {
    index: u32,
    permille: [u16; 2],
}

impl ViewSized {
    // A width the element writes in pixels or in thousandths of its parent takes the place of its view width, and a height
    // takes the place of its view height, since a style baked with a view length can take a length on top of it
    #[cold]
    #[inline(never)]
    fn from_element(index: usize, element: &UiElement, view: u32) -> Option<Self> {
        let sets_width = element.width != 0 || (element.layout_flags & LAYOUT_WIDTH_PERMILLE) != 0;
        let permille = [
            if sets_width { 0 } else { view as u16 },
            if element.height != 0 { 0 } else { (view >> 16) as u16 },
        ];
        (permille != [0; 2]).then_some(Self {
            index: index as u32,
            permille,
        })
    }

    fn clear_lengths(self, element: &mut UiElement) {
        if self.permille[0] != 0 {
            element.width = 0;
        }
        if self.permille[1] != 0 {
            element.height = 0;
        }
    }
}

struct CapturedLeaf {
    text_len: u32,
    host_flags: u32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct FrameLink {
    index: u32,
    target: LinkTarget,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum LinkTarget {
    Valid { start: u32, len: u32 },
    Invalid(TargetError),
}

/// A distinct path of the pictures of a frame, with the slot its leaves share in `encoded_pictures`. A path Pass 0 kept is
/// the start and the length of its bytes in the text of the frame, and the refused paths of one kind share one entry.
#[derive(Copy, Clone)]
struct PathPicture {
    slot: u32,
    target: Result<[u32; 2], TargetError>,
}

/// The mask of a record Pass 0 checked, with word 3 of its sizing block, the lengths of the View, or 0 when it lacks the block.
#[derive(Copy, Clone)]
struct CheckedRecord {
    mask: u32,
    view: u32,
}

/// The body of Pass 0 that `GuestArena::read_elements` runs on each element, with the parts of `CapturedFrame` it fills.
/// The maps and the refused slots of the paths are scratch of one Pass 0, empty until a frame names a path.
#[rustfmt::skip]
struct Pass0Visitor<'a> {
    ext_words          : &'a [u32],
    snap_text_offsets  : &'a mut Vec<u32>,
    text_bytes         : &'a mut Vec<u8>,

    rgba_scratch       : &'a mut Vec<u8>,
    encoded_pictures   : &'a mut Vec<EncodedPicture>,
    encoded_leaves     : &'a mut Vec<EncodedLeaf>,
    path_pictures      : &'a mut Vec<PathPicture>,
    refused_path_slots : [Option<u32>; 3],
    path_slots_by_key  : HashMap<[u32; 2], u32>,
    paths_by_hash      : HashMap<u64, u32>,
    images             : &'a mut EncodedImages,

    text_inputs        : &'a mut Vec<TextInput>,
    scroll_containers  : &'a mut Vec<ScrollContainer>,
    stickies           : &'a mut Vec<StickyNode>,
    top_layers         : &'a mut Vec<TopLayer>,
    virtual_lists      : &'a mut Vec<VirtualList>,
    view_sized         : &'a mut Vec<ViewSized>,
    optionals          : &'a mut Vec<u32>,
    links              : &'a mut Vec<FrameLink>,

    readable_tail      : u32,
    dropped_text_bytes : usize,
    has_invalid_text   : bool,

    awaits_cq_nodes    : bool,
    has_cursor_hints   : bool,
    has_fit_content    : bool,
    has_flow_offsets   : bool,
}

impl ElementVisitor for Pass0Visitor<'_> {
    type Error = LayoutError;

    fn start(&mut self, count: usize) {
        self.snap_text_offsets.clear();
        self.snap_text_offsets.resize(count, 0);
    }

    #[inline(always)]
    fn visit(&mut self, arena: &GuestArena, index: usize, element: &mut UiElement) -> Result<(), LayoutError> {
        // @INVARIANT Root (`i == 0`) must have `parent_index == u32::MAX` and every node `i > 0` must satisfy
        // `parent_index < i`, so the tree is a topological DAG without cycles
        if index == 0 {
            if element.parent_index != u32::MAX {
                cold_path();
                return Err(LayoutError::InvalidRootParent(element.parent_index));
            }
        } else if (element.parent_index as usize) >= index {
            cold_path();
            return Err(LayoutError::InvalidParentIdx {
                index,
                parent_index: element.parent_index,
            });
        }

        let ext_index = element.ext_index;
        if ext_index != 0 {
            let Some(record) = read_valid_ext_record(self.ext_words, ext_index as usize, element.layout_flags) else {
                cold_path();
                return Err(LayoutError::from_ext_record(self.ext_words, index, element));
            };
            let mask = record.mask;
            if (mask & EXT_OFFSET) != 0 && (element.layout_flags & PLACEMENT_MASK) == 0 {
                if index == 0 {
                    cold_path();
                    return Err(LayoutError::from_ext_record(self.ext_words, index, element));
                }
                self.has_flow_offsets = true;
            }
            // @PERF A record with a lengths block, a cursor hint, a virtual block or an image block is checked inside the
            // branch of the sizing block, so a record with paints only passes one test here, as it did before the lengths
            if (mask & (EXT_SIZING | EXT_CQ_LERP | EXT_CURSOR_MASK | EXT_VIRTUAL_LIST | EXT_IMAGE | EXT_MORE)) != 0 {
                if (mask & EXT_MORE) != 0 {
                    self.capture_more_blocks(arena, index, element)?;
                }
                if (mask & (EXT_SIZING | EXT_IMAGE)) != 0 {
                    // @SECURITY The bit the Host sets here would hide the same bit of the guest from the walk that finds
                    // the first unsupported element, so the guest bit fails the element now
                    if (element.layout_flags & LAYOUT_HOST_SIZED) != 0 {
                        cold_path();
                        return Err(LayoutError::from_unsupported_element(index, element));
                    }
                    element.layout_flags |= LAYOUT_HOST_SIZED;
                }
                if record.view != 0
                    && let Some(sized) = ViewSized::from_element(index, element, record.view)
                {
                    self.view_sized.push(sized);
                }
                self.awaits_cq_nodes |= (mask & EXT_CQ_LERP) != 0;
                self.has_cursor_hints |= (mask & EXT_CURSOR_MASK) != 0;
                // @PERF The image block is checked out of the loop with the virtual block. Its check inside the loop made
                // Pass 0 of 10,000 cards 4.2 % slower and of 200 lists of 50 rows 8.0 %, frames that hold neither block
                if (mask & (EXT_VIRTUAL_LIST | EXT_IMAGE)) != 0 {
                    self.capture_image_and_virtual_blocks(arena, index, element, record)?;
                }
            }
        }

        // @PERF One test sends a text input, a picture, a scroll container, a sticky element and an optional one out of the
        // loop, so an element with none of them pays one test
        if (element.layout_flags & MARKED_ELEMENT_BITS) != 0
            && let Some(leaf) = self.capture_marked_element(arena, index, element)?
        {
            element.text_len = leaf.text_len;
            element.layout_flags |= leaf.host_flags;
        } else if element.text_len > 0 {
            self.copy_element_text(arena, index, element)?;
        }
        Ok(())
    }
}

impl Pass0Visitor<'_> {
    #[inline(always)]
    fn copy_element_text(&mut self, arena: &GuestArena, index: usize, element: &UiElement) -> Result<(), LayoutError> {
        let start = self.text_bytes.len();
        let copied = arena.append_slice(
            element.text_offset,
            element.text_len,
            self.readable_tail,
            MAX_TEXT_BYTES,
            self.text_bytes,
        );
        if let Err(error) = copied {
            cold_path();
            return Err(match error {
                AppendError::InvalidRange => LayoutError::TextSliceOutOfBounds {
                    index,
                    offset: element.text_offset,
                    len: element.text_len,
                },
                AppendError::OutputFull => LayoutError::TextScratchOverflow,
            });
        }
        // @INVARIANT `append_slice` copies exactly `text_len` bytes, so the element keeps its `text_len`
        self.snap_text_offsets[index] = start as u32;
        self.has_invalid_text |= is_continuation_byte_at(self.text_bytes, start);
        Ok(())
    }

    // @SECURITY The block is checked on every element, and only a link of the Host keeps its target. A target outside the
    // memory of the guest fails the frame as a text does, while a target that is empty, too long or not UTF-8 marks the
    // link invalid, since the targets of a chat come from what people post
    #[cold]
    #[inline(never)]
    fn capture_more_blocks(
        &mut self,
        arena: &GuestArena,
        index: usize,
        element: &UiElement,
    ) -> Result<(), LayoutError> {
        let record = &self.ext_words[element.ext_index as usize - 1..];
        if (read_mask2(record) & EXT_KEEPS_SCROLL) != 0 && (index == 0 || (element.layout_flags & SCROLL_BITS) == 0) {
            return Err(LayoutError::from_ext_record(self.ext_words, index, element));
        }
        let Some([offset, len]) = read_link_block(record) else {
            return Ok(());
        };
        if (len >> 16) != 0 {
            return Err(LayoutError::from_ext_record(self.ext_words, index, element));
        }
        let invalid = find_target_len_error(len);
        let out_of_bounds = LayoutError::LinkSliceOutOfBounds { index, offset, len };
        if !is_host_link(element) {
            let is_readable =
                invalid.is_some() || arena.read_prefix(offset, len, self.readable_tail, &mut []).is_some();
            return if is_readable { Ok(()) } else { Err(out_of_bounds) };
        }
        let copied = match invalid {
            Some(invalid) => Err(invalid),
            None => copy_target(
                arena,
                [offset, len],
                self.readable_tail,
                self.text_bytes,
                &mut self.dropped_text_bytes,
                out_of_bounds,
            )?,
        };
        let target = copied.map_or_else(LinkTarget::Invalid, |[start, len]| LinkTarget::Valid { start, len });
        self.links.push(FrameLink {
            index: index as u32,
            target,
        });
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn capture_image_and_virtual_blocks(
        &mut self,
        arena: &GuestArena,
        index: usize,
        element: &mut UiElement,
        checked: CheckedRecord,
    ) -> Result<(), LayoutError> {
        let CheckedRecord { mask, view } = checked;
        let flags = element.layout_flags;
        if (mask & EXT_IMAGE) != 0 {
            // @SECURITY An image block sizes and draws the pixels of a picture, so a block on any other element fails the
            // frame
            if (flags & LEAF_KIND_MASK) != PIXELS_LEAF {
                return Err(LayoutError::from_ext_record(self.ext_words, index, element));
            }
            let block = element.ext_index as usize - 1 + count_ext_words_before(mask, EXT_IMAGE);
            self.check_alt(arena, index, [self.ext_words[block + 2], self.ext_words[block + 3]])?;
            if (mask & EXT_VIRTUAL_LIST) == 0 {
                return Ok(());
            }
        }
        if (flags & LAYOUT_HOST_VIRTUAL) != 0 {
            let written = UiElement {
                layout_flags: flags & !LAYOUT_HOST_SIZED,
                ..*element
            };
            return Err(LayoutError::from_unsupported_element(index, &written));
        }
        let record = element.ext_index as usize - 1;
        let sets_height = element.height != 0
            || (flags & (LAYOUT_EXPAND_H | LAYOUT_HEIGHT_PERMILLE)) != 0
            || (view >> 16) != 0
            || ((mask & EXT_SIZING) != 0 && self.ext_words[record + count_ext_words_before(mask, EXT_SIZING) + 1] != 0);
        let refused_bits = SCROLL_BITS | LEAF_KIND_MASK | MAIN_ALIGN_MASK;
        if index == 0
            || (flags & CONTAINER_MODE_MASK) != CONTAINER_COL
            || (flags & refused_bits) != 0
            || element.text_len > 0
            || sets_height
        {
            return Err(LayoutError::from_ext_record(self.ext_words, index, element));
        }
        element.layout_flags |= LAYOUT_HOST_VIRTUAL;
        let block = record + count_ext_words_before(mask, EXT_VIRTUAL_LIST);
        self.virtual_lists.push(VirtualList {
            index: index as u32,
            above_h: self.ext_words[block],
            below_h: self.ext_words[block + 1],
            ..VirtualList::default()
        });
        Ok(())
    }

    // @SECURITY The frame does not retain `alt` text, and its bytes still count against `MAX_TEXT_BYTES` so many images
    // sharing one long slice cannot force Pass 0 to read gigabytes
    fn check_alt(&mut self, arena: &GuestArena, index: usize, [offset, len]: [u32; 2]) -> Result<(), LayoutError> {
        if len == 0 {
            return Ok(());
        }
        let start = self.text_bytes.len();
        copy_target(
            arena,
            [offset, len],
            self.readable_tail,
            self.text_bytes,
            &mut self.dropped_text_bytes,
            LayoutError::AltSliceOutOfBounds { index, offset, len },
        )?
        .map_err(|_| LayoutError::InvalidAltUtf8 { index })?;
        drop_text_copy(self.text_bytes, &mut self.dropped_text_bytes, start);
        Ok(())
    }

    // Returns the length of the text a leaf keeps and the bits the Host sets on it, or `None` for a scroll container, a
    // sticky element or a top layer, whose text the loop copies
    // @INVARIANT A leaf has no children to scroll and a text input scrolls its text by itself, so a leaf with a scroll fails
    // the frame. The stick to the bottom pins the vertical scroll, so an element with it and no vertical scroll fails too.
    // A sticky element stays in the flow and sticks to an edge, so a sticky bit with a center anchor fails the frame, and
    // with the bit of an overlay it is a top layer or the placement 3, which fails. The root is placed as the root, so its
    // sticky bits need no record
    #[cold]
    #[inline(never)]
    fn capture_marked_element(
        &mut self,
        arena: &GuestArena,
        index: usize,
        element: &mut UiElement,
    ) -> Result<Option<CapturedLeaf>, LayoutError> {
        let UiElement {
            id,
            layout_flags: flags,
            ext_index,
            text_offset: offset,
            text_len: len,
            a11y_flags,
            ..
        } = *element;
        // The error names the flags the guest wrote, without the bits Pass 0 set for a sizing block and a virtual block
        let refusal = LayoutError::UnsupportedLayoutFlags {
            index,
            flags: flags & !(LAYOUT_HOST_SIZED | LAYOUT_HOST_VIRTUAL),
        };
        if (flags & LAYOUT_OPTIONAL) != 0 {
            if index == 0 || (flags & REFUSED_OPTIONAL_BITS) != 0 {
                return Err(refusal);
            }
            element.layout_flags &= !LAYOUT_OPTIONAL;
            self.optionals.push(index as u32);
        }
        // @INVARIANT A top layer takes `LAYOUT_HOST_SIZED` once every check of its visit passed, its text copied here too,
        // so an error of its visit names the flags the guest wrote
        let layer_bit = if is_top_layer(flags) { LAYOUT_HOST_SIZED } else { 0 };
        let leaf_kind = flags & LEAF_KIND_MASK;
        if (leaf_kind == PIXELS_LEAF || layer_bit != 0) && (flags & LAYOUT_HOST_SIZED) != 0 {
            let mask = read_ext_mask(self.ext_words, ext_index);
            // @SECURITY The visit sets the bit of a picture or a top layer without a sizing or an image block here, so a
            // guest bit there fails now, as the branch of the ext record fails it for a record with one of the two
            if (mask & (EXT_SIZING | EXT_IMAGE)) == 0 {
                return Err(LayoutError::UnsupportedLayoutFlags { index, flags });
            }
        }
        if (flags & STICKY_BITS) != 0 {
            if is_overlay(flags) {
                self.capture_top_layer(index, element, &refusal)?;
            } else if (flags & (ANCHOR_CENTER_INLINE | ANCHOR_CENTER_BLOCK)) != 0 {
                return Err(refusal);
            } else if index != 0 {
                self.stickies.push(StickyNode {
                    index: index as u32,
                    ..StickyNode::default()
                });
            }
        }
        let sticks_to_bottom = (flags & LAYOUT_STICK_TO_BOTTOM) != 0;
        if (flags & SCROLL_BITS) != 0 || sticks_to_bottom {
            if leaf_kind != 0 || (sticks_to_bottom && (flags & LAYOUT_SCROLL_Y) == 0) {
                return Err(refusal);
            }
            self.has_fit_content |= is_fit_content_box(flags);
            self.scroll_containers.push(ScrollContainer {
                index: index as u32,
                id,
                sticks_to_bottom,
                keeps_scroll: has_keeps_scroll(self.ext_words, ext_index),
                ..ScrollContainer::default()
            });
        }
        if leaf_kind == TEXT_INPUT_LEAF {
            let kept_len = self.capture_text_input(arena, index, id, offset, len, flags, a11y_flags)?;
            return Ok(Some(CapturedLeaf {
                text_len: kept_len,
                host_flags: layer_bit,
            }));
        }
        if leaf_kind == PIXELS_LEAF {
            if let Some([_, part]) = find_color_block(self.ext_words, ext_index) {
                if len != 0 {
                    let reason = ExtRefusal::ColorField { part };
                    return Err(LayoutError::InvalidElementExt { index, reason });
                }
                // @INVARIANT A leaf without pixels reads its size from the encoded picture at this place, so a place past
                // every picture gives the part a natural size of 0 by 0 and the size its element sets
                self.snap_text_offsets[index] = u32::MAX;
                return Ok(Some(CapturedLeaf {
                    text_len: 0,
                    host_flags: LAYOUT_HOST_SIZED,
                }));
            }
            let block = find_layout_block(self.ext_words, ext_index, EXT_IMAGE);
            let [size_word, mode] = block.map_or([0; 2], |block| [self.ext_words[block], self.ext_words[block + 1]]);
            if is_raw_pixels(size_word, mode) {
                self.copy_rgba_pixels(arena, index, size_word, offset, len)?;
            } else {
                let picture = if (mode & IMAGE_SOURCE_MASK) != 0 {
                    self.capture_path_image(arena, index, offset, len)?
                } else {
                    self.capture_encoded_image(arena, index, offset, len)?
                };
                // The index of the picture in `encoded_pictures` takes the place of the offset of a copy in the scratch
                self.snap_text_offsets[index] = picture;
                self.encoded_leaves.push(EncodedLeaf {
                    element: index as u32,
                    picture,
                });
            }
            return Ok(Some(CapturedLeaf {
                text_len: len,
                host_flags: LAYOUT_HOST_SIZED,
            }));
        }
        if layer_bit != 0 {
            if len > 0 {
                self.copy_element_text(arena, index, element)?;
            }
            return Ok(Some(CapturedLeaf {
                text_len: len,
                host_flags: layer_bit,
            }));
        }
        Ok(None)
    }

    // @SECURITY A top layer closes by its id, so a layer of the placement 5 with an id of 0 or `DISABLED_ID` fails the frame.
    // The side of an `INSIDE` layer has no meaning apart from `LAYER_AT_CONTEXT_POINT` on the placement 5, and the root
    // has no anchor, so both fail with `refusal`
    fn capture_top_layer(
        &mut self,
        index: usize,
        element: &UiElement,
        refusal: &LayoutError,
    ) -> Result<(), LayoutError> {
        let flags = element.layout_flags;
        let is_hover = is_hover_layer(flags);
        let is_inside_with_side = (flags & LAYER_ALIGN_MASK) == LAYER_ALIGN_INSIDE
            && (flags & LAYER_SIDE_MASK) != LAYER_SIDE_BLOCK_END
            && (is_hover || !is_at_context_point(flags));
        if !is_top_layer(flags) || index == 0 || is_inside_with_side {
            return Err(refusal.clone());
        }
        let reason = match element.id {
            _ if is_hover => None,
            0 => Some(IdRefusal::Zero),
            DISABLED_ID => Some(IdRefusal::Disabled),
            _ => None,
        };
        if let Some(reason) = reason {
            return Err(LayoutError::InvalidTopLayer { index, reason });
        }
        self.top_layers
            .push(TopLayer::new(index, element.parent_index, is_hover));
        Ok(())
    }

    fn capture_encoded_image(
        &mut self,
        arena: &GuestArena,
        index: usize,
        offset: u32,
        len: u32,
    ) -> Result<u32, LayoutError> {
        let readable_tail = self.readable_tail;
        let pictures = &mut *self.encoded_pictures;
        let captured = (self.images).capture(arena, offset, len, readable_tail, pictures);
        captured.map_err(|error| match error {
            AppendError::InvalidRange => LayoutError::EncodedImageOutOfBounds { index, offset, len },
            AppendError::OutputFull => LayoutError::EncodedImageOverflow,
        })
    }

    // @SECURITY A slice outside the memory of the guest fails the frame as the slice of a file does, while a path that is
    // empty, past `MAX_ROUTE_BYTES` or not UTF-8 takes the broken slot its kind shares, since a path is often built
    // from what a server hands out. A path past `MAX_ROUTE_BYTES` is checked without a copy, and a copy of a path the
    // frame holds counts as dropped, so a path or a link copies only while the kept text and the dropped copies stay
    // under `MAX_TEXT_BYTES`
    #[cold]
    #[inline(never)]
    fn capture_path_image(
        &mut self,
        arena: &GuestArena,
        index: usize,
        offset: u32,
        len: u32,
    ) -> Result<u32, LayoutError> {
        let out_of_bounds = LayoutError::EncodedImageOutOfBounds { index, offset, len };
        let start = self.text_bytes.len();
        let (key_slot, target) = match find_target_len_error(len) {
            Some(TargetError::TooLong) if !arena.is_readable(offset, len, self.readable_tail) => {
                return Err(out_of_bounds);
            }
            Some(refusal) => (None, Err(refusal)),
            None => match self.path_slots_by_key.entry([offset, len]) {
                Entry::Occupied(key_slot) => return Ok(*key_slot.get()),
                Entry::Vacant(key_slot) => {
                    let copied = copy_target(
                        arena,
                        [offset, len],
                        self.readable_tail,
                        self.text_bytes,
                        &mut self.dropped_text_bytes,
                        out_of_bounds,
                    )?;
                    (Some(key_slot), copied)
                }
            },
        };
        let pictures = &mut *self.encoded_pictures;
        let paths = &mut *self.path_pictures;
        let paths_by_hash = &mut self.paths_by_hash;
        let slot = match target {
            Err(refusal) => *self.refused_path_slots[refusal as usize]
                .get_or_insert_with(|| push_path_slot(pictures, paths, Err(refusal))),
            Ok(target) => match paths_by_hash.entry(hash_path(&self.text_bytes[start..])) {
                Entry::Vacant(held) => {
                    held.insert(paths.len() as u32);
                    push_path_slot(pictures, paths, Ok(target))
                }
                Entry::Occupied(held) => {
                    let held = paths[*held.get() as usize];
                    if let Ok([held_start, held_len]) = held.target
                        && self.text_bytes[held_start as usize..(held_start + held_len) as usize]
                            == self.text_bytes[start..]
                    {
                        drop_text_copy(self.text_bytes, &mut self.dropped_text_bytes, start);
                        held.slot
                    } else {
                        push_path_slot(pictures, paths, Ok(target))
                    }
                }
            },
        };
        if let Some(key_slot) = key_slot {
            key_slot.insert(slot);
        }
        Ok(slot)
    }

    // @PERF Stays out of line so the Pass 0 loop keeps its size for the elements that hold no pixels. Inlined, Pass 0 of
    // 100,000 elements with no pixels measured 13 % slower. It takes the fields it reads by value, since a
    // reference to the element of the loop would put every element on the stack.
    #[inline(never)]
    fn copy_rgba_pixels(
        &mut self,
        arena: &GuestArena,
        index: usize,
        size_word: u32,
        offset: u32,
        len: u32,
    ) -> Result<(), LayoutError> {
        // @SECURITY The length is exactly `src_w * src_h * 4` with neither side 0, so the upload into a GPU image of that size
        // copies every pixel and does not read past the snapshot. The size word 0 of an encoded picture goes elsewhere.
        let src_w = size_word & 0xFFFF;
        let src_h = size_word >> 16;
        let expected_bytes = (src_w as u64) * (src_h as u64) * 4;
        if src_w == 0 || src_h == 0 || expected_bytes != (len as u64) {
            cold_path();
            return Err(LayoutError::from_pixels_element(index, size_word, offset, len));
        }
        let start = self.rgba_scratch.len();
        // @SECURITY The snapshot of one frame holds at most `MAX_FRAME_ARENA_BYTES` bytes of pixels, so a `.nak` that
        // aliases 10,000 elements onto one 4 MB buffer cannot turn Pass 0 into gigabytes of memcpy.
        let copied = arena.append_slice(
            offset,
            len,
            self.readable_tail,
            MAX_FRAME_ARENA_BYTES as usize,
            self.rgba_scratch,
        );
        match copied {
            Ok(()) => {
                self.snap_text_offsets[index] = start as u32;
                Ok(())
            }
            Err(AppendError::InvalidRange) => {
                cold_path();
                Err(LayoutError::from_pixels_element(index, size_word, offset, len))
            }
            Err(AppendError::OutputFull) => {
                cold_path();
                Err(LayoutError::PixelScratchOverflow)
            }
        }
    }

    // @PERF Stays out of line like `copy_rgba_pixels`, so the copy of a text input and its record stay out of the Pass 0
    // loop of the texts. Returns the length of the frame text of the field, which for a password is its bullets.
    #[inline(never)]
    fn capture_text_input(
        &mut self,
        arena: &GuestArena,
        index: usize,
        id: u64,
        address: u32,
        capacity: u32,
        flags: u32,
        a11y_flags: u16,
    ) -> Result<u32, LayoutError> {
        let is_multiline = (flags & LAYOUT_TEXT_WRAP) != 0;
        let is_masked = (a11y_flags & A11Y_PASSWORD) != 0;
        let text_bytes = &mut *self.text_bytes;
        let start = text_bytes.len();
        let copied = if id != 0 && !(is_masked && is_multiline) {
            arena.append_text_input(address, capacity, MAX_TEXT_BYTES, text_bytes)
        } else {
            Err(AppendError::InvalidRange)
        };
        if let Err(error) = copied {
            cold_path();
            return Err(match error {
                AppendError::InvalidRange => LayoutError::InvalidTextInput {
                    index,
                    reason: find_text_input_refusal(arena, id, address, capacity, is_masked && is_multiline),
                },
                AppendError::OutputFull => LayoutError::TextScratchOverflow,
            });
        }
        let guest_len = (text_bytes.len() - start) as u32;
        self.snap_text_offsets[index] = start as u32;
        self.has_invalid_text |= is_continuation_byte_at(text_bytes, start);
        // A field of one line drops the line breaks its guest wrote, like an input of a browser, so its text and its copy
        // stay on one line. The check comes first, so a character that a line break cuts fails the frame.
        let is_valid = is_multiline || str::from_utf8(&text_bytes[start..]).is_ok();
        if !is_multiline && is_valid {
            remove_line_breaks(text_bytes, start);
        }
        self.has_invalid_text |= !is_valid;
        let text_len = text_bytes.len() - start;
        // A disabled field is drawn and does not take the focus, so any number of them share the id
        if id != DISABLED_ID {
            self.text_inputs.push(TextInput {
                id,
                index,
                guest_len,
                capacity,
                is_multiline,
                is_masked,
                is_read_only: (a11y_flags & A11Y_READ_ONLY) != 0,
                text_start: start as u32,
                text_len: text_len as u32,
            });
        }
        if !is_masked || !is_valid {
            return Ok(text_len as u32);
        }
        // @SECURITY The frame text of a password is its bullets, so every reader of the frame text in the Host draws, hit
        // tests, selects and inspects them, and only the field copy reads the text the guest wrote before them
        let char_count = (text_bytes[start..].iter())
            .filter(|&&byte| (byte & 0xC0) != 0x80)
            .count();
        let mask_len = char_count * MASK_CHAR.len_utf8();
        if mask_len > MAX_TEXT_BYTES - text_bytes.len() {
            cold_path();
            return Err(LayoutError::TextScratchOverflow);
        }
        self.snap_text_offsets[index] = text_bytes.len() as u32;
        let mut encoded = [0; 4];
        let mask = MASK_CHAR.encode_utf8(&mut encoded).as_bytes();
        for _ in 0..char_count {
            text_bytes.extend_from_slice(mask);
        }
        Ok(mask_len as u32)
    }
}

// @SECURITY A reserved output bit fails the frame, so a guest built for a later Host does not run here with a part
// of its output dropped. The viewport comes from the context the Host kept, since a guest can write a false one into the
// arena, and a range that leaves out the viewport would run `render()` on every frame
fn validate_frame_output(context: &FrameContext, viewport: [u16; 2]) -> Result<(), LayoutError> {
    if (context.output_flags & !FRAME_OUTPUT_ACTIVE_BITS) != 0 {
        cold_path();
        return Err(LayoutError::InvalidFrameOutput);
    }
    for (axis, [min, end]) in read_valid_ranges(context).into_iter().enumerate() {
        if !is_in_valid_range(viewport[axis], min, end) {
            cold_path();
            return Err(LayoutError::ViewportOutsideValidRange {
                axis,
                min,
                end,
                viewport: viewport[axis],
            });
        }
    }
    Ok(())
}

fn read_valid_ranges(context: &FrameContext) -> [[u16; 2]; 2] {
    [
        [context.valid_w_min, context.valid_w_end],
        [context.valid_h_min, context.valid_h_end],
    ]
}

// The visible and the hidden frame read the title through this one rule
#[inline(always)]
fn capture_frame_title(
    arena: &GuestArena,
    context: &FrameContext,
    readable_tail: u32,
    out: &mut String,
) -> Result<(), LayoutError> {
    out.clear();
    if context.title_len != 0 || context.title_offset != 0 {
        capture_title(arena, context, readable_tail, out)?;
    }
    Ok(())
}

// @PERF Stays out of line, so the Pass 0 of a frame with no title keeps its body
// @SECURITY The whole range of the title is checked before a byte is read, so a guest cannot point the Host at memory
// outside its readable sections by writing a long length
#[inline(never)]
fn capture_title(
    arena: &GuestArena,
    context: &FrameContext,
    readable_tail: u32,
    out: &mut String,
) -> Result<(), LayoutError> {
    let [offset, len] = [context.title_offset, u32::from(context.title_len)];
    // An empty title holds the offset 0, as an empty ext table does
    if len == 0 {
        cold_path();
        return Err(LayoutError::TitleOutOfBounds { offset, len });
    }
    let mut bytes = [0; MAX_TITLE_BYTES];
    let Some(copied) = arena.read_prefix(offset, len, readable_tail, &mut bytes) else {
        cold_path();
        return Err(LayoutError::TitleOutOfBounds { offset, len });
    };
    let text = match str::from_utf8(&bytes[..copied]) {
        Ok(text) => text,
        Err(error) if copied < len as usize && error.error_len().is_none() => {
            str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => {
            cold_path();
            return Err(LayoutError::InvalidTitleUtf8);
        }
    };
    let kept = text.chars().filter(|&ch| !is_forbidden_metadata_char(ch));
    out.extend(kept);
    Ok(())
}

// @SECURITY A record lies whole inside the table, its mask names a component, a `mask2` names a block and holds only known
// bits, the reserved bits of its sizing, lengths and track blocks are 0, its lengths of the View are at most
// `MAX_VIEW_PERMILLE`, a lengths block moves at least one length and a font in `1..=FONT_PX_MASK`, a track has a floor
// below its ceil, its offsets lie inside their
// bounds and its cursor hint is at most `MAX_CURSOR`, so every block it names is read inside the copy, a length of the
// View stays inside the View, a progress never divides by 0, an offset moves an overlay or a sticky element by at most
// `MAX_OFFSET_PX` or ten times its base, the inner size of the parent of an overlay and the content box of the scroll
// container of a sticky element, and a hint names a cursor the Host knows
// @PERF A record with paints only is checked here by its two paint bits, and a record with any other bit goes whole to
// `read_valid_layout_record`, so the Pass 0 loop holds no code for the layout blocks. With the words of every component
// counted in the loop, the two `cq` blocks made the Pass 0 of the dashboard 4 % slower
fn read_valid_ext_record(ext_words: &[u32], ext_index: usize, layout_flags: u32) -> Option<CheckedRecord> {
    let mask = *ext_words.get(ext_index - 1)?;
    if (mask & !EXT_PAINT_BITS) != 0 {
        return read_valid_layout_record(ext_words, ext_index - 1, mask, layout_flags);
    }
    let paints = usize::from((mask & EXT_HOVER_PAINT) != 0) + usize::from((mask & EXT_ACTIVE_PAINT) != 0);
    let end = ext_index + EXT_PAINT_BLOCK_WORDS * paints;
    (paints != 0 && end <= ext_words.len()).then_some(CheckedRecord { mask, view: 0 })
}

// The check reads word 3 of the sizing block, so the loop of Pass 0 reads the lengths of the View without a load
#[cold]
#[inline(never)]
fn read_valid_layout_record(ext_words: &[u32], start: usize, mask: u32, layout_flags: u32) -> Option<CheckedRecord> {
    check_layout_record(ext_words, start, mask, layout_flags).ok()
}

// An offset reads an axis in thousandths only with its offset block there, and a weight shares the free length of the
// axis its element expands on
fn check_layout_record(
    ext_words: &[u32],
    start: usize,
    mask: u32,
    layout_flags: u32,
) -> Result<CheckedRecord, ExtRefusal> {
    let ends_past = ExtRefusal::EndsPastTable {
        ext_index: start as u32 + 1,
        words: ext_words.len() as u32,
    };
    let Some(words) = count_ext_record_words(&ext_words[start..]) else {
        return Err(ends_past);
    };
    if (mask & EXT_COMPONENTS) == 0 {
        return Err(ExtRefusal::WithoutBlock { mask });
    }
    let Some(record) = ext_words.get(start..start + words) else {
        return Err(ends_past);
    };
    if (mask & EXT_MORE) != 0 {
        let mask2 = record[count_first_mask_words(mask)];
        if mask2 == 0 {
            return Err(ExtRefusal::EmptyMask2);
        }
        if (mask2 & !EXT_MORE_BITS) != 0 {
            return Err(ExtRefusal::UnknownMask2(mask2));
        }
        if read_label_block(record) == Some([0, 0]) {
            return Err(ExtRefusal::LabelTargetZero);
        }
        // @SECURITY Pass 4 and the Shell match on the part, and the solver sizes the element as a picture without pixels
        if let Some([_, part]) = read_color_block(record)
            && (part > COLOR_FIELD_ALPHA || (layout_flags & LEAF_KIND_MASK) != PIXELS_LEAF || (mask & EXT_IMAGE) != 0)
        {
            return Err(ExtRefusal::ColorField { part });
        }
    }
    let cursor = (mask & EXT_CURSOR_MASK) >> EXT_CURSOR_SHIFT;
    if cursor > u32::from(MAX_CURSOR) {
        return Err(ExtRefusal::Cursor(cursor));
    }
    let mut view = 0;
    if (mask & EXT_SIZING) != 0 {
        let block = count_ext_words_before(mask, EXT_SIZING);
        view = record[block + 3];
        let max_view = u32::from(MAX_VIEW_PERMILLE);
        let w_weight = (record[block + 2] >> EXT_SIZING_W_WEIGHT_SHIFT) & 0xFF;
        let h_weight = record[block + 2] >> EXT_SIZING_H_WEIGHT_SHIFT;
        if w_weight != 0 && (layout_flags & LAYOUT_EXPAND_W) == 0 {
            return Err(ExtRefusal::WeightWithoutExpand {
                is_height: false,
                weight: w_weight,
            });
        }
        if h_weight != 0 && (layout_flags & LAYOUT_EXPAND_H) == 0 {
            return Err(ExtRefusal::WeightWithoutExpand {
                is_height: true,
                weight: h_weight,
            });
        }
        if (view & 0xFFFF) > max_view {
            return Err(ExtRefusal::ViewLength {
                is_height: false,
                permille: view & 0xFFFF,
            });
        }
        if (view >> 16) > max_view {
            return Err(ExtRefusal::ViewLength {
                is_height: true,
                permille: view >> 16,
            });
        }
    }
    if (mask & EXT_CQ_LERP) != 0 {
        let block = count_ext_words_before(mask, EXT_CQ_LERP);
        let flags = record[block + 3] >> CQ_LERP_FLAGS_SHIFT;
        let has = |flag: u8| (flags & u32::from(flag)) != 0;
        let font_px = record[block + 2] >> 16;
        let [width, height] = [record[block + 4] & 0xFFFF, record[block + 4] >> 16];
        if !has(CQ_LERP_LENGTH_FLAGS) {
            return Err(ExtRefusal::LengthsWithoutFlag);
        }
        if (record[block + 5] >> 8) != 0 {
            return Err(ExtRefusal::LengthsHighBits(record[block + 5]));
        }
        if has(CQ_LERP_FONT_SIZE) && !(1..=u32::from(FONT_PX_MASK)).contains(&font_px) {
            return Err(ExtRefusal::LengthsFontSize(font_px));
        }
        if has(CQ_LERP_WIDTH) && width == 0 {
            return Err(ExtRefusal::LengthsSizeZero { is_height: false });
        }
        if has(CQ_LERP_HEIGHT) && height == 0 {
            return Err(ExtRefusal::LengthsSizeZero { is_height: true });
        }
    }
    if (mask & EXT_CQ_TRACK) != 0 {
        let block = count_ext_words_before(mask, EXT_CQ_TRACK);
        let [floor, ceil] = [record[block] & 0xFFFF, record[block] >> 16];
        if floor >= ceil {
            return Err(ExtRefusal::TrackBounds { floor, ceil });
        }
        if (record[block + 1] >> 8) != 0 {
            return Err(ExtRefusal::TrackHighBits(record[block + 1]));
        }
    }
    if (mask & EXT_VIRTUAL_LIST) != 0 {
        let block = count_ext_words_before(mask, EXT_VIRTUAL_LIST);
        for (is_below, px) in [(false, record[block]), (true, record[block + 1])] {
            if px > MAX_VIRTUAL_PX {
                return Err(ExtRefusal::VirtualLength { is_below, px });
            }
        }
    }
    if (mask & EXT_IMAGE) != 0 {
        let block = count_ext_words_before(mask, EXT_IMAGE);
        let mode = record[block + 1];
        // A path size with one side 0 gives no aspect for the other side to follow, and the reserved sources fail
        let source = (mode & IMAGE_SOURCE_MASK) >> IMAGE_SOURCE_SHIFT;
        if (mode & !(IMAGE_MODE_BITS | IMAGE_SOURCE_MASK)) != 0 {
            return Err(ExtRefusal::ImageModeBits(mode));
        }
        if (mode & IMAGE_FIT_MASK) > IMAGE_FIT_NONE {
            return Err(ExtRefusal::ImageFit(mode & IMAGE_FIT_MASK));
        }
        if source > IMAGE_SOURCE_PATH {
            return Err(ExtRefusal::ImageSource(source));
        }
        let size_word = record[block];
        if source == IMAGE_SOURCE_PATH && ((size_word & 0xFFFF) == 0) != ((size_word >> 16) == 0) {
            return Err(ExtRefusal::ImagePathSize(record[block]));
        }
    }
    let axes = [(false, EXT_OFFSET_X_PERMILLE), (true, EXT_OFFSET_Y_PERMILLE)];
    if (mask & EXT_OFFSET) == 0 {
        if let Some((is_y, _)) = axes.into_iter().find(|&(_, permille_bit)| (mask & permille_bit) != 0) {
            return Err(ExtRefusal::PermilleWithoutOffset { is_y });
        }
        return Ok(CheckedRecord { mask, view });
    }
    let block = count_ext_words_before(mask, EXT_OFFSET);
    for (is_y, permille_bit) in axes {
        let value = record[block + usize::from(is_y)] as i32;
        let is_permille = (mask & permille_bit) != 0;
        let most = if is_permille {
            MAX_OFFSET_PERMILLE
        } else {
            MAX_OFFSET_PX
        };
        if value.unsigned_abs() > most.unsigned_abs() {
            return Err(ExtRefusal::OffsetRange {
                is_y,
                is_permille,
                value,
            });
        }
    }
    Ok(CheckedRecord { mask, view })
}

// Names the first rule that the ext record of `element` breaks, in the order of `read_valid_ext_record` and then of the
// visit of Pass 0, which checks the place of an offset, a link block, an image block and a virtual block after the record
fn find_ext_refusal(ext_words: &[u32], index: usize, element: &UiElement) -> ExtRefusal {
    let ext_index = element.ext_index as usize;
    let flags = element.layout_flags;
    let words = ext_words.len() as u32;
    let Some(&mask) = ext_words.get(ext_index - 1) else {
        return ExtRefusal::StartsPastTable {
            ext_index: ext_index as u32,
            words,
        };
    };
    let mut view = 0;
    if (mask & !EXT_PAINT_BITS) != 0 {
        match check_layout_record(ext_words, ext_index - 1, mask, flags) {
            Ok(checked) => view = checked.view,
            Err(refusal) => return refusal,
        }
    } else {
        let paints = usize::from((mask & EXT_HOVER_PAINT) != 0) + usize::from((mask & EXT_ACTIVE_PAINT) != 0);
        if paints == 0 {
            return ExtRefusal::WithoutBlock { mask };
        }
        if ext_index + EXT_PAINT_BLOCK_WORDS * paints > ext_words.len() {
            return ExtRefusal::EndsPastTable {
                ext_index: ext_index as u32,
                words,
            };
        }
    }
    let record = &ext_words[ext_index - 1..];
    if (mask & EXT_OFFSET) != 0 && (flags & PLACEMENT_MASK) == 0 && index == 0 {
        return ExtRefusal::RootOffset;
    }
    if (read_mask2(record) & EXT_KEEPS_SCROLL) != 0 {
        if index == 0 {
            return ExtRefusal::KeepsScrollOnRoot;
        }
        if (flags & SCROLL_BITS) == 0 {
            return ExtRefusal::KeepsScrollOnOtherElement;
        }
    }
    if let Some([_, len]) = read_link_block(record)
        && (len >> 16) != 0
    {
        return ExtRefusal::LinkFlags(len >> 16);
    }
    if (mask & EXT_IMAGE) != 0 && (flags & LEAF_KIND_MASK) != PIXELS_LEAF {
        return ExtRefusal::ImageOnOtherElement;
    }
    if (mask & EXT_VIRTUAL_LIST) == 0 {
        return ExtRefusal::Unnamed;
    }
    if index == 0 {
        return ExtRefusal::VirtualOnRoot;
    }
    if (flags & CONTAINER_MODE_MASK) != CONTAINER_COL {
        return ExtRefusal::VirtualOnOtherContainer;
    }
    if (flags & SCROLL_BITS) != 0 {
        return ExtRefusal::VirtualScrolls;
    }
    if (flags & LEAF_KIND_MASK) != 0 {
        return ExtRefusal::VirtualOnLeaf;
    }
    if (flags & MAIN_ALIGN_MASK) != 0 {
        return ExtRefusal::VirtualMainAlign;
    }
    if element.text_len > 0 {
        return ExtRefusal::VirtualWithText;
    }
    if element.height != 0 {
        return ExtRefusal::VirtualHeight(element.height);
    }
    if (flags & LAYOUT_EXPAND_H) != 0 {
        return ExtRefusal::VirtualExpandH;
    }
    if (flags & LAYOUT_HEIGHT_PERMILLE) != 0 {
        return ExtRefusal::VirtualHeightPermille;
    }
    if (view >> 16) != 0 {
        return ExtRefusal::VirtualViewH(view >> 16);
    }
    if (mask & EXT_SIZING) != 0 {
        let min_max_h = record[count_ext_words_before(mask, EXT_SIZING) + 1];
        if min_max_h != 0 {
            return ExtRefusal::VirtualMinMaxH {
                min_h: min_max_h as u16,
                max_h: (min_max_h >> 16) as u16,
            };
        }
    }
    ExtRefusal::Unnamed
}

fn has_keeps_scroll(ext_words: &[u32], ext_index: u32) -> bool {
    ext_index != 0 && (read_mask2(&ext_words[ext_index as usize - 1..]) & EXT_KEEPS_SCROLL) != 0
}

fn find_color_block(ext_words: &[u32], ext_index: u32) -> Option<[u32; 2]> {
    read_color_block(&ext_words[ext_index.checked_sub(1)? as usize..])
}

fn is_host_link(element: &UiElement) -> bool {
    element.role == ROLE_LINK
        && element.id != 0
        && element.id != DISABLED_ID
        && (element.a11y_flags & A11Y_TAKES_POINTER) != 0
}

fn find_target_len_error(len: u32) -> Option<TargetError> {
    match len {
        0 => Some(TargetError::Empty),
        len if len as usize > MAX_ROUTE_BYTES => Some(TargetError::TooLong),
        _ => None,
    }
}

// Link targets, paths, and `alt` text all count against `MAX_TEXT_BYTES`, including copies later dropped from
// `text_bytes`
fn copy_target(
    arena: &GuestArena,
    [offset, len]: [u32; 2],
    readable_tail: u32,
    text_bytes: &mut Vec<u8>,
    dropped_text_bytes: &mut usize,
    out_of_bounds: LayoutError,
) -> Result<Result<[u32; 2], TargetError>, LayoutError> {
    let start = text_bytes.len();
    let budget = MAX_TEXT_BYTES.saturating_sub(*dropped_text_bytes);
    let copied = arena.append_slice(offset, len, readable_tail, budget, text_bytes);
    copied.map_err(|error| match error {
        AppendError::InvalidRange => out_of_bounds,
        AppendError::OutputFull => LayoutError::TextScratchOverflow,
    })?;
    if str::from_utf8(&text_bytes[start..]).is_err() {
        drop_text_copy(text_bytes, dropped_text_bytes, start);
        return Ok(Err(TargetError::NotUtf8));
    }
    Ok(Ok([start as u32, len]))
}

fn drop_text_copy(text_bytes: &mut Vec<u8>, dropped_text_bytes: &mut usize, start: usize) {
    *dropped_text_bytes += text_bytes.len() - start;
    text_bytes.truncate(start);
}

fn is_raw_pixels(size_word: u32, mode: u32) -> bool {
    size_word != 0 && (mode & IMAGE_SOURCE_MASK) == 0
}

fn push_path_slot(
    pictures: &mut Vec<EncodedPicture>,
    paths: &mut Vec<PathPicture>,
    target: Result<[u32; 2], TargetError>,
) -> u32 {
    let slot = pictures.len() as u32;
    pictures.push(EncodedPicture {
        size_word: 0,
        is_path: true,
        id: EncodedId::BROKEN,
    });
    paths.push(PathPicture { slot, target });
    slot
}

// A crafted collision costs a second slot for a path, so the hash does not take a key
fn hash_path(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

#[inline(always)]
fn read_ext_mask(ext_words: &[u32], ext_index: u32) -> u32 {
    match ext_index {
        0 => 0,
        ext_index => ext_words[ext_index as usize - 1],
    }
}

// @SECURITY Pass 0 refuses a `LAYOUT_HOST_SIZED` the guest wrote and sets it on a picture and on a record with a sizing
// block. A block is found behind the mask of a record Pass 0 checked whole, and a picture without a record finds none
fn find_layout_block(ext_words: &[u32], ext_index: u32, component: u32) -> Option<usize> {
    let mask = read_ext_mask(ext_words, ext_index);
    ((mask & component) != 0).then(|| ext_index as usize - 1 + count_ext_words_before(mask, component))
}

// @INVARIANT Pass 0 and the host sink set `LAYOUT_HOST_SIZED` on every element whose record holds a sizing or an image
// block, so an element without the bit has no bounds and pays one test of its flags
#[inline(always)]
fn read_size_bounds(ext_words: &[u32], element: &UiElement) -> SizeBounds {
    if (element.layout_flags & LAYOUT_HOST_SIZED) == 0 {
        return NO_SIZE_BOUNDS;
    }
    SizeBounds::read_sizing_block(ext_words, element.ext_index)
}

// The bounds and the width and the height weight of an element from one search of its sizing block, a weight byte of 0
// read as 1. `SizeBounds` stays without the weights, since 16 bytes more in it made the Passes 2..4 of the dashboard 4 %
// slower in some processes through the cold helpers that read the bounds
fn read_bounds_and_weights(ext_words: &[u32], element: &UiElement) -> (SizeBounds, [i64; 2]) {
    if (element.layout_flags & LAYOUT_HOST_SIZED) == 0 {
        return (NO_SIZE_BOUNDS, [1, 1]);
    }
    find_layout_block(ext_words, element.ext_index, EXT_SIZING).map_or((NO_SIZE_BOUNDS, [1, 1]), |block| {
        let weights = [EXT_SIZING_W_WEIGHT_SHIFT, EXT_SIZING_H_WEIGHT_SHIFT]
            .map(|shift| i64::from((ext_words[block + 2] >> shift) & 0xFF).max(1));
        (SizeBounds::read_block(ext_words, block), weights)
    })
}

// Every write reads the logical words, so a record that many elements share takes the same device words from each of
// them. A bound stops at `u16::MAX` device pixels like a width
fn write_scaled_sizing_block(logical_ext_words: &[u32], ext_words: &mut [u32], ext_index: u32, scale_permille: u16) {
    let Some(block) = find_layout_block(logical_ext_words, ext_index, EXT_SIZING) else {
        return;
    };
    let to_bound = |px: u32| to_device_size(px, scale_permille).min(u16::MAX.into());
    let to_bounds = |word: u32| to_bound(word >> 16) << 16 | to_bound(word & 0xFFFF);
    let line_gap_plus_one = match logical_ext_words[block + 2] & 0xFFFF {
        0 => 0,
        plus_one => to_device_px(plus_one - 1, scale_permille).min(u32::from(u16::MAX) - 1) + 1,
    };
    ext_words[block] = to_bounds(logical_ext_words[block]);
    ext_words[block + 1] = to_bounds(logical_ext_words[block + 1]);
    ext_words[block + 2] = line_gap_plus_one | (logical_ext_words[block + 2] & 0xFFFF_0000);
}

// @INVARIANT Pass 0 accepts container modes up to `CONTAINER_TABLE`, and `mark_tables` rewrites tables to
// `CONTAINER_COL` before Passes 1..4, so every remaining mode except `CONTAINER_COL` uses a horizontal main axis.
#[inline(always)]
const fn is_row_axis(flags: u32) -> bool {
    (flags & CONTAINER_MODE_MASK) != CONTAINER_COL
}

#[inline(always)]
const fn container_mode(flags: u32) -> u32 {
    flags & CONTAINER_MODE_MASK
}

// A masonry places each child itself, so `ALIGN_BASELINE` lines children up only in a row, a wrapping row, a row of
// columns and a stack
#[inline(always)]
const fn is_baseline_row(flags: u32) -> bool {
    (flags & CROSS_ALIGN_MASK) == BASELINE_CROSS
        && matches!(
            container_mode(flags),
            CONTAINER_ROW | CONTAINER_WRAP_GREEDY | CONTAINER_WRAP_COLUMNS | CONTAINER_WRAP_STACK
        )
}

// A wrapping row and a row of columns find each line from the final widths of its children
#[inline(always)]
const fn breaks_greedy_lines(flags: u32) -> bool {
    matches!(container_mode(flags), CONTAINER_WRAP_GREEDY | CONTAINER_WRAP_COLUMNS)
}

// An expanding child with a basis takes the width of a column of a masonry or of a row of columns
#[inline(always)]
const fn takes_column_width(flags: u32) -> bool {
    matches!(container_mode(flags), CONTAINER_WRAP_MASONRY | CONTAINER_WRAP_COLUMNS)
}

// A wrapping row and a stack hand out the widths of their lines in their own visit of Pass 2
#[inline(always)]
const fn hands_out_line_widths(flags: u32) -> bool {
    matches!(container_mode(flags), CONTAINER_WRAP_GREEDY | CONTAINER_WRAP_STACK)
}

// @INVARIANT Pass 0 lets through only `PLACEMENT_FLOW`, `PLACEMENT_OVERLAY`, the three sticky values, none of which sets
// the low bit of the placement, and the two top layers, which set it with a sticky bit, and the leaf kinds `LEAF_BOX`,
// `LEAF_TEXT_INPUT` and `LEAF_PIXELS`. So the low bit of the placement takes an element out of the flow, the two bits of
// the leaf kind name each value, a sticky element counts as flow in every test of the overlay bit, and a top layer counts
// as an overlay. A test of the whole field made the place and emit row of the dashboard 4 % slower, so a value opened in
// Pass 0 with that bit set changes these tests first
#[inline(always)]
const fn is_overlay(flags: u32) -> bool {
    (flags & OVERLAY) != 0
}

const fn is_compact_boundary(element: &UiElement, index: usize) -> bool {
    index == 0
        || element.width != 0
        || element.text_len != 0
        || (element.layout_flags & COMPACT_BOUNDARY_BITS) != 0
        || container_mode(element.layout_flags) == CONTAINER_PARAGRAPH
}

const fn is_expanding_w(element: &UiElement) -> bool {
    (element.layout_flags & (LAYOUT_EXPAND_W | LAYOUT_WIDTH_PERMILLE)) == LAYOUT_EXPAND_W
}

#[inline(always)]
const fn is_top_layer(flags: u32) -> bool {
    (flags & TOP_LAYER) == TOP_LAYER
}

const fn is_hover_layer(flags: u32) -> bool {
    (flags & PLACEMENT_MASK) == HOVER_LAYER
}

const fn is_at_context_point(flags: u32) -> bool {
    (flags & (LAYER_ALIGN_MASK | LAYER_SIDE_MASK)) == LAYER_AT_CONTEXT_POINT
}

// A sticky bit without the bit of an overlay, which a top layer sets with its sticky bit
#[inline(always)]
const fn is_sticky(flags: u32) -> bool {
    !is_overlay(flags) && (flags & STICKY_BITS) != 0
}

const fn is_fit_content_box(flags: u32) -> bool {
    (flags & LAYOUT_SCROLL_X) != 0 && container_mode(flags) != CONTAINER_ROW
}

struct FocusableStop {
    id: u64,
    index: usize,
    radio_group: Option<usize>,
    is_toggled: bool,
}

// A text input takes the focus with any role, as a press on it gives it the focus
// A hidden element does not take the focus, as an element under `display: none` in a browser
fn is_focusable(element: &UiElement) -> bool {
    element.id != 0
        && element.id != DISABLED_ID
        && (element.a11y_flags & A11Y_DISABLED) == 0
        && (element.layout_flags & HOST_HIDDEN) == 0
        && (FOCUSABLE_ROLES.contains(&element.role) || is_text_input(element.layout_flags))
}

fn is_radio(element: &UiElement) -> bool {
    element.role == ROLE_RADIO && !is_text_input(element.layout_flags)
}

fn find_nearest_ancestor_role(elements: &[UiElement], scope_start: usize, mut index: usize, role: u8) -> Option<usize> {
    while index > scope_start {
        let parent = elements[index].parent_index as usize;
        if parent >= index || parent < scope_start {
            return None;
        }
        if elements[parent].role == role {
            return Some(parent);
        }
        index = parent;
    }
    None
}

#[inline(always)]
const fn is_text_input(flags: u32) -> bool {
    (flags & TEXT_INPUT_LEAF) != 0
}

#[inline(always)]
const fn fills_width_from_parent(element: &UiElement) -> bool {
    let flags = element.layout_flags;
    let is_flexible_text = element.text_len > 0
        && !is_pixels(flags)
        && ((flags & LAYOUT_TEXT_WRAP) != 0 || (element.font_size & FONT_ELLIPSIS) != 0);
    (flags & LAYOUT_EXPAND_W) != 0 && (is_flexible_text || is_text_input(flags))
}

#[inline(always)]
const fn keeps_preferred_width(element: &UiElement) -> bool {
    let flags = element.layout_flags;
    let has_text = element.text_len > 0 || is_text_input(flags);
    let cuts = (element.font_size & FONT_ELLIPSIS) != 0;
    is_pixels(flags) || (has_text && (flags & LAYOUT_TEXT_WRAP) == 0 && !cuts)
}

#[inline(always)]
const fn is_pixels(flags: u32) -> bool {
    (flags & PIXELS_LEAF) != 0
}

#[inline(always)]
const fn is_main_spread(flags: u32) -> bool {
    (flags & MAIN_ALIGN_MASK) == ALIGN_SPACE_BETWEEN << MAIN_ALIGN_SHIFT
}

// The room before the first child for `ALIGN_CENTER` and `ALIGN_END`. A spread puts its first child at the start
#[inline(always)]
const fn calculate_main_lead(flags: u32, free: i32) -> i32 {
    match (flags & MAIN_ALIGN_MASK) >> MAIN_ALIGN_SHIFT {
        ALIGN_CENTER => free / 2,
        ALIGN_END => free,
        _ => 0,
    }
}

// @INVARIANT `ALIGN_START`, `ALIGN_CENTER` and `ALIGN_END` take 0, 1 and 2 halves of the free room. A row and a wrapping
// row place `ALIGN_BASELINE` on their baselines before this, so only a column of a frame that aligns baselines reaches it
// with that value, which keeps its children at the start. A free room of at most `MAX_PX` doubled stays inside `i32`
// @PERF The callers in the loop of `place_elements` test the field first. Called for every child, it loaded the inner size
// of the parent and multiplied for each child of a parent at the start, and the place and emit row was 7 % slower
#[inline(always)]
const fn calculate_cross_offset<const ALIGNS_BASELINES: bool>(flags: u32, free: i32) -> i32 {
    let halves = match (flags & CROSS_ALIGN_MASK) >> CROSS_ALIGN_SHIFT {
        ALIGN_BASELINE if ALIGNS_BASELINES => 0,
        halves => halves as i32,
    };
    let free = if free > 0 { free } else { 0 };
    (free * halves) >> 1
}

// The child `k` of a spread is shifted by its share of the free room, which puts the last child against the end with no
// seam from rounding. One child or no free room leaves the children at the start
#[inline(always)]
const fn calculate_spread_offset(free: i32, count: u32, k: u32) -> i32 {
    if count <= 1 || free <= 0 {
        return 0;
    }
    (free as i64 * k as i64 / (count - 1) as i64) as i32
}

#[inline(always)]
const fn calculate_text_halves_hv(flags: u32) -> [i64; 2] {
    let main_halves = calculate_text_halves((flags & MAIN_ALIGN_MASK) >> MAIN_ALIGN_SHIFT);
    let cross_halves = calculate_text_halves((flags & CROSS_ALIGN_MASK) >> CROSS_ALIGN_SHIFT);
    if is_row_axis(flags) {
        [main_halves, cross_halves]
    } else {
        [cross_halves, main_halves]
    }
}

const fn calculate_max_lines(font_size: u16, inner_h: i64, line_h: i64) -> i64 {
    if (font_size & FONT_ELLIPSIS) == 0 {
        return i64::MAX;
    }
    let lines = inner_h / if line_h > 1 { line_h } else { 1 };
    if lines > 1 { lines } else { 1 }
}

fn calculate_text_top(
    text: &str,
    size: &mut impl SizeMetrics,
    flags: u32,
    inner_w: i64,
    inner_h: i64,
    max_lines: i64,
) -> i64 {
    let [_, halves_v] = calculate_text_halves_hv(flags);
    if halves_v == 0 {
        return 0;
    }
    let wrap_limit = ((flags & LAYOUT_TEXT_WRAP) != 0).then_some(inner_w);
    let total_lines = count_text_lines(text, size, wrap_limit).min(max_lines);
    ((inner_h - total_lines * i64::from(size.line_height())).max(0) * halves_v) >> 1
}

// A text is one flow, so a spread aligns it at the start
#[inline(always)]
const fn calculate_text_halves(align: u32) -> i64 {
    match align {
        ALIGN_CENTER => 1,
        ALIGN_END => 2,
        _ => 0,
    }
}

// @INVARIANT Pass 0 and the host sink set `LAYOUT_HOST_SIZED` on every element whose record holds a sizing or an image
// block, so a container without the bit has `gap` between its lines and reads no ext word
#[inline(always)]
fn read_line_gap(ext_words: &[u32], element: &UiElement) -> i64 {
    if (element.layout_flags & LAYOUT_HOST_SIZED) == 0 {
        return element.gap.into();
    }
    read_sized_line_gap(ext_words, element.ext_index, element.gap)
}

// Takes the two fields it reads, so the element of a caller in a hot loop stays in registers
#[cold]
#[inline(never)]
fn read_sized_line_gap(ext_words: &[u32], ext_index: u32, gap: u16) -> i64 {
    let line_gap_plus_one =
        find_layout_block(ext_words, ext_index, EXT_SIZING).map_or(0, |block| ext_words[block + 2] & 0xFFFF);
    match line_gap_plus_one {
        0 => gap.into(),
        plus_one => (plus_one - 1).into(),
    }
}

#[inline(always)]
fn has_unsupported_semantics(element: &UiElement) -> bool {
    (element.role > MAX_ROLE)
        | ((element.dir_level_side & DIR_LEVEL_SIDE_RESERVED_BITS) != 0)
        | ((element.dir_level_side & DIR_MASK) == DIR_RTL)
        | ((element.dir_level_side & HEADING_LEVEL_MASK) > MAX_HEADING_LEVEL << HEADING_LEVEL_SHIFT)
        | ((element.a11y_flags & UNSUPPORTED_A11Y_BITS) != 0)
}

// Maps the physical side of `element` onto its horizontal alignment axis. All elements currently lay out
// left-to-right, so left is start. The host sink resolves sides before `mark_tables` rewrites tables to columns.
fn resolve_side(element: &mut UiElement) {
    let align = match element.dir_level_side & ALIGN_SIDE_MASK {
        ALIGN_SIDE_LEFT => ALIGN_START,
        ALIGN_SIDE_RIGHT => ALIGN_END,
        ALIGN_SIDE_CENTER => ALIGN_CENTER,
        _ => return,
    };
    let is_table = container_mode(element.layout_flags) == CONTAINER_TABLE;
    let [mask, shift] = if is_row_axis(element.layout_flags) && !is_table {
        [MAIN_ALIGN_MASK, MAIN_ALIGN_SHIFT]
    } else {
        [CROSS_ALIGN_MASK, CROSS_ALIGN_SHIFT]
    };
    element.layout_flags = (element.layout_flags & !mask) | align << shift;
}

// @INVARIANT No field has `DISABLED_ID`, so the focused field never has the id that every disabled control answers for
fn is_text_input_id(id: u64) -> bool {
    id != 0 && id != DISABLED_ID
}

// Names the first rule of `capture_text_input` and `GuestArena::append_text_input` that the field breaks. The length is
// read again from the buffer the check read it from, and a guest that rewrote it in between gets `Unnamed`.
#[cold]
#[inline(never)]
fn find_text_input_refusal(
    arena: &GuestArena,
    id: u64,
    address: u32,
    capacity: u32,
    wraps_password: bool,
) -> TextInputRefusal {
    if id == 0 {
        return TextInputRefusal::IdZero;
    }
    if wraps_password {
        return TextInputRefusal::PasswordWraps;
    }
    if (address & 3) != 0 {
        return TextInputRefusal::Unaligned { address };
    }
    if capacity == 0 {
        return TextInputRefusal::CapacityZero;
    }
    let outside = TextInputRefusal::OutsideMemory { address, capacity };
    let Some(field_bytes) = capacity.checked_add(TEXT_INPUT_HEADER_BYTES as u32) else {
        return outside;
    };
    if !arena.is_persistent(address, field_bytes) {
        if arena.is_rodata(address, field_bytes) {
            return TextInputRefusal::InRodata { address };
        }
        return outside;
    }
    let mut header = [0; TEXT_INPUT_HEADER_BYTES];
    let len = arena
        .read_prefix(address, field_bytes, 0, &mut header)
        .map(|_| u32::from_le_bytes(header));
    match len {
        Some(len) if len > capacity => TextInputRefusal::LengthPastCapacity { len, capacity },
        _ => TextInputRefusal::Unnamed,
    }
}

// @SECURITY One check after the loop covers the whole buffer, and a text that starts on a continuation byte passes it when
// the text before it ends with the start of that character. The flag rejects such a text, so every text starts and ends
// on a character boundary, which the slices of `element_text` need.
#[inline(always)]
fn is_continuation_byte_at(text_bytes: &[u8], start: usize) -> bool {
    text_bytes.get(start).is_some_and(|byte| (byte & 0xC0) == 0x80)
}

// The 64 bytes of a `UiElement` with these fields and every other byte 0
const fn element_bytes(layout_flags: u32, font_size: u16, role: u8, dir_level_side: u8, a11y_flags: u16) -> [u8; 64] {
    let mut bytes = [0; 64];
    let flags = layout_flags.to_le_bytes();
    let at = mem::offset_of!(UiElement, layout_flags);
    let mut k = 0;
    while k < flags.len() {
        bytes[at + k] = flags[k];
        k += 1;
    }
    let font = font_size.to_le_bytes();
    let at = mem::offset_of!(UiElement, font_size);
    bytes[at] = font[0];
    bytes[at + 1] = font[1];
    bytes[mem::offset_of!(UiElement, role)] = role;
    bytes[mem::offset_of!(UiElement, dir_level_side)] = dir_level_side;
    let a11y = a11y_flags.to_le_bytes();
    let at = mem::offset_of!(UiElement, a11y_flags);
    bytes[at] = a11y[0];
    bytes[at + 1] = a11y[1];
    bytes
}

fn remove_line_breaks(text_bytes: &mut Vec<u8>, start: usize) {
    let mut end = start;
    for at in start..text_bytes.len() {
        let byte = text_bytes[at];
        text_bytes[end] = byte;
        end += usize::from(!matches!(byte, b'\n' | b'\r'));
    }
    text_bytes.truncate(end);
}

// A length of a paint keeps toward the length of the element at rest the proportion it has at full size, and with a full
// size of 0 it stays as written
fn scale_to_current(px: u32, current_px: u32, full_px: u32) -> u32 {
    match full_px {
        0 => px,
        full_px => {
            let scaled = u64::from(px) * u64::from(current_px) / u64::from(full_px);
            scaled.min(u32::MAX.into()) as u32
        }
    }
}

fn paint_fields(
    element: &mut UiElement,
    fields: u32,
    block: &[u32],
    scale_permille: u16,
    cq_lengths: Option<[CqLengths; 2]>,
) {
    let [radius_low, radius_high, border_width, shadow_blur] = block[3].to_le_bytes();
    let to_line = |px: u8| to_device_size(px.into(), scale_permille).min(u8::MAX.into()) as u8;
    if (fields & EXT_PAINT_BG) != 0 {
        element.bg_color = block[0];
    }
    if (fields & EXT_PAINT_BORDER_COLOR) != 0 {
        element.border_color = block[1];
    }
    if (fields & EXT_PAINT_TEXT_COLOR) != 0 {
        element.text_color = block[2];
    }
    if (fields & EXT_PAINT_RADIUS) != 0 {
        let radius = u16::from_le_bytes([radius_low, radius_high]);
        let mut radius = to_device_px(radius.into(), scale_permille);
        if let Some([current, full]) = cq_lengths {
            radius = scale_to_current(radius, current.corner_radius.into(), full.corner_radius.into());
        }
        element.corner_radius = radius.min(u16::MAX.into()) as u16;
    }
    if (fields & EXT_PAINT_BORDER_WIDTH) != 0 {
        element.border_width = to_line(border_width);
    }
    if (fields & EXT_PAINT_SHADOW) != 0 {
        let mut blur = to_line(shadow_blur).into();
        if let Some([current, full]) = cq_lengths {
            blur = scale_to_current(blur, current.shadow_blur.into(), full.shadow_blur.into());
        }
        element.shadow_blur = blur.min(u8::MAX.into()) as u8;
    }
}

fn calculate_axis_permille(start: i32, end: i32, pointer: i32) -> u16 {
    let length = i64::from(end) - i64::from(start);
    if length <= 0 {
        return 0;
    }
    let offset = (i64::from(pointer) - i64::from(start)).clamp(0, length);
    ((offset * i64::from(MAX_PERMILLE) + length / 2) / length) as u16
}

#[inline(always)]
fn build_box_primitive(
    element: UiElement,
    border_sides: u8,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    parent_clip: ClipRect,
    kind: u32,
) -> GpuPrimitive {
    GpuPrimitive {
        pos: [x as f32, y as f32],
        size: [w as f32, h as f32],
        bg_color: element.bg_color,
        border_color: element.border_color,
        radius: element.corner_radius as f32,
        shadow_blur: f32::from(element.shadow_blur).to_bits(),
        clip_min_xy: parent_clip.pack_min(),
        clip_max_xy: parent_clip.pack_max(),
        kind_and_offset: GpuPrimitive::pack_kind_and_offset(kind, 0),
        border_width_and_sides: GpuPrimitive::pack_border_width_and_sides(element.border_width, border_sides),
    }
}

#[inline]
fn read_border_sides(ext_words: &[u32], element: &UiElement) -> u8 {
    if element.border_width == 0 {
        return 0;
    }
    ((read_ext_mask(ext_words, element.ext_index) & EXT_BORDER_SIDES_MASK) >> EXT_BORDER_SIDES_SHIFT) as u8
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
) -> u64 {
    let drawn = clip.intersect(rect);
    if drawn.is_empty() {
        return 0;
    }
    if *written == out_primitives.len() {
        *dropped += 1;
        return 0;
    }
    out_primitives[*written] = GpuPrimitive {
        pos: [rect.min_x as f32, rect.min_y as f32],
        size: [(rect.max_x - rect.min_x) as f32, (rect.max_y - rect.min_y) as f32],
        bg_color: color,
        border_color: 0,
        radius: 0.0,
        shadow_blur: 0,
        clip_min_xy: clip.pack_min(),
        clip_max_xy: clip.pack_max(),
        kind_and_offset,
        border_width_and_sides: 0,
    };
    *written += 1;
    // The intersect is not empty, so its sides are positive
    let [drawn_w, drawn_h] = [drawn.max_x - drawn.min_x, drawn.max_y - drawn.min_y].map(|side| u64::from(side as u32));
    drawn_w * drawn_h
}

fn measure_unwrapped_text(size: &mut impl SizeMetrics, text: &str, needs_width: bool) -> UnwrappedText {
    let mut width = 0i64;
    let mut line_count = 0;
    for_each_text_line(text, size, None, needs_width, |_, _, line_w, _| {
        width = width.max(line_w);
        line_count += 1;
        ControlFlow::Continue(())
    });
    UnwrappedText {
        w: clamp_to_i32(width),
        line_count,
    }
}

fn count_text_lines(text: &str, size: &mut impl SizeMetrics, wrap_limit: Option<i64>) -> i64 {
    if wrap_limit.is_none() {
        return 1 + text.bytes().filter(|&byte| byte == b'\n').count() as i64;
    }
    let mut lines = 0i64;
    for_each_text_line(text, size, wrap_limit, false, |_, _, _, _| {
        lines += 1;
        ControlFlow::Continue(())
    });
    lines
}

// @INVARIANT Passes 1, 3 and 4 all measure text through `for_each_text_line` with one `26.6` fixed point pen
// rounded up by `(pen + 63) >> 6`, so a subpixel advance does not move a Pass 4 glyph off the widths and line breaks
// of Passes 1 and 3. The four subpixel phases of a glyph share one advance, so every walk reads the advance of phase 0
// @INVARIANT A space does not end a line, and a wrapped line fits `max_width_px` apart from a single wider character.
// The spaces at a break lie outside both lines, and at the end of a paragraph the line keeps those that fit
fn for_each_text_line<'a, S: SizeMetrics>(
    text: &'a str,
    size: &mut S,
    max_width_px: Option<i64>,
    need_width: bool,
    mut on_line: impl FnMut(&mut S, &'a str, i64, usize) -> ControlFlow<()>,
) {
    let mut para_offset = 0usize;
    for para in text.split('\n') {
        let para_start = para_offset;
        para_offset += para.len() + 1;
        let para = if para_offset <= text.len() {
            para.strip_suffix('\r').unwrap_or(para)
        } else {
            para
        };
        let Some(limit_px) = max_width_px else {
            let pen_26_6: i64 = if need_width {
                para.chars().map(|ch| i64::from(size.measure_advance_26_6(ch))).sum()
            } else {
                0
            };
            if on_line(size, para, (pen_26_6 + 63) >> 6, para_start).is_break() {
                return;
            }
            continue;
        };

        if para.is_empty() {
            if on_line(size, "", 0, para_start).is_break() {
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
                let adv = i64::from(size.measure_advance_26_6(char::from(byte)));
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
            let adv = i64::from(size.measure_advance_26_6(ch));
            if ch == ' ' {
                if last_break.is_none() || cur > word_start {
                    last_break = Some((cur, pen_26_6));
                }
                word_start = cur + 1;
                word_start_pen_26_6 = pen_26_6 + adv;
            } else if cur > line_start && pen_26_6 + adv > limit_26_6 {
                if let Some((trim_end, trim_pen)) = last_break.take() {
                    let line = &para[line_start..trim_end];
                    let line_w = (trim_pen + 63) >> 6;
                    if on_line(size, line, line_w, para_start + line_start).is_break() {
                        return;
                    }
                    line_start = word_start;
                    pen_26_6 -= word_start_pen_26_6;
                }
                if cur > line_start && pen_26_6 + adv > limit_26_6 {
                    let line = &para[line_start..cur];
                    let line_w = (pen_26_6 + 63) >> 6;
                    if on_line(size, line, line_w, para_start + line_start).is_break() {
                        return;
                    }
                    line_start = cur;
                    pen_26_6 = 0;
                }
            }
            pen_26_6 += adv;
            cur += ch.len_utf8();
        }
        // A character past the limit takes the break before it, so a break left here opens the spaces at the end
        let mut line_end = bytes.len();
        if pen_26_6 > limit_26_6
            && let Some(spaces) = last_break
        {
            (line_end, pen_26_6) = trim_trailing_spaces(size, spaces, limit_26_6);
        }
        let line = &para[line_start..line_end];
        if on_line(size, line, (pen_26_6 + 63) >> 6, para_start + line_start).is_break() {
            return;
        }
    }
}

// The end and pen of a line that ends with spaces from `first` on and exceeds `limit_26_6`, trimmed before the first
// space that does not fit.
// @PERF Kept cold and out of line so a line pays one compare for its trailing spaces
#[cold]
#[inline(never)]
fn trim_trailing_spaces(
    size: &mut impl SizeMetrics,
    (first, first_pen_26_6): (usize, i64),
    limit_26_6: i64,
) -> (usize, i64) {
    let adv = i64::from(size.measure_advance_26_6(' '));
    let room = (limit_26_6 - first_pen_26_6).max(0);
    let kept = room.checked_div(adv).unwrap_or(0);
    (first + kept as usize, first_pen_26_6 + kept * adv)
}

// The end of any spaces after `line_end` when they run to the end of the paragraph, and `line_end` otherwise.
// Those spaces belong to the line even when they did not fit on it.
fn find_trailing_spaces_end(text: &str, line_end: usize) -> usize {
    let rest = text[line_end..].trim_start_matches(' ');
    if rest.is_empty() || rest.starts_with('\n') || rest.starts_with("\r\n") {
        text.len() - rest.len()
    } else {
        line_end
    }
}

// @INVARIANT Returned parts sum to `amount * total_taken / whole` (so `amount` when `total_taken == whole`), and none
// exceeds its requested `part` while `amount <= whole`.
struct RunningShare {
    amount: i64,
    whole: i64,
    taken: i64,
    given: i64,
}

impl RunningShare {
    fn new(amount: i64, whole: i64) -> Self {
        Self {
            amount,
            whole,
            taken: 0,
            given: 0,
        }
    }

    fn take(&mut self, part: i64) -> i64 {
        self.taken += part;
        let given = i128::from(self.amount) * i128::from(self.taken) / i128::from(self.whole.max(1));
        let given = given as i64;
        given - mem::replace(&mut self.given, given)
    }
}

fn measure_wrap_line(
    nodes: &[LayoutNodeScratch],
    intrinsic: &[IntrinsicNode],
    line_start: u32,
    inner_w: i64,
    gap: i64,
) -> WrapLine {
    let first = &nodes[line_start as usize];
    let mut line = WrapLine {
        w: i64::from(first.w),
        h: i64::from(first.h),
        next_line_start: intrinsic[line_start as usize].next_sibling,
    };
    while line.next_line_start != 0 {
        let child_index = line.next_line_start as usize;
        let child = &nodes[child_index];
        if line.w + gap + i64::from(child.w) > inner_w {
            break;
        }
        line.w += gap + i64::from(child.w);
        line.h = line.h.max(i64::from(child.h));
        line.next_line_start = intrinsic[child_index].next_sibling;
    }
    line
}

// @INVARIANT Pass 2 decided the lines of the stack, so a child alone on a line ends its line and a stack on one line holds
// every child, as tall as the tallest of them
fn calculate_stack_line(
    nodes: &[LayoutNodeScratch],
    intrinsic: &[IntrinsicNode],
    stack: usize,
    child: u32,
) -> WrapLine {
    let node = &nodes[child as usize];
    let stack_node = &nodes[stack];
    if stack_node.is_stacked {
        WrapLine {
            w: i64::from(node.w),
            h: i64::from(node.h),
            next_line_start: intrinsic[child as usize].next_sibling,
        }
    } else {
        WrapLine {
            w: i64::from(stack_node.inner_w) - i64::from(stack_node.remaining_free_w),
            h: i64::from(stack_node.child_line_h),
            next_line_start: 0,
        }
    }
}

// The lead of a line for `ALIGN_CENTER` and `ALIGN_END`. A spread line starts its count at its first child
#[cold]
#[inline(never)]
fn align_wrap_line(
    nodes: &mut [LayoutNodeScratch],
    intrinsic: &[IntrinsicNode],
    flags: u32,
    row: usize,
    line_start: u32,
    line: &WrapLine,
    free: i32,
) -> i32 {
    if is_main_spread(flags) {
        let mut count = 0;
        let mut child = line_start;
        while child != line.next_line_start {
            count += 1;
            child = intrinsic[child as usize].next_sibling;
        }
        let node = &mut nodes[row];
        node.remaining_free_w = free;
        node.remaining_expand_w_count = count;
        node.remaining_free_h = 0;
    }
    calculate_main_lead(flags, free)
}

fn calculate_permille_width(inner_w: i64, permille: u16) -> i64 {
    inner_w * i64::from(permille.min(MAX_PERMILLE)) / i64::from(MAX_PERMILLE)
}

// At least 1 pixel, since a length of 0 lets the content set the size
fn calculate_view_length(viewport: i64, permille: u16) -> u16 {
    calculate_permille_width(viewport, permille).clamp(1, u16::MAX.into()) as u16
}

// @PERF Stays cold and out of line like `hand_out_permille_widths`, so the Pass 2 loop keeps its registers for the
// elements that are no fluid masonry card
// @INVARIANT For the first card of a masonry `place_masonry_children` finds this count of columns from the stride of
// this width, so the columns fill the inner width up to a remainder below their count
#[cold]
#[inline(never)]
fn calculate_column_width(parent: &UiElement, inner_w: i64, narrowest_w: i64) -> i64 {
    let gap = i64::from(parent.gap);
    // A masonry keeps the height of each column in an array of `MAX_MASONRY_COLS`, and a row of columns finds its lines from
    // the widths of its children
    let most_columns = if container_mode(parent.layout_flags) == CONTAINER_WRAP_MASONRY {
        MAX_MASONRY_COLS as i64
    } else {
        i64::MAX
    };
    let columns = ((inner_w + gap) / (narrowest_w + gap)).clamp(1, most_columns);
    ((inner_w - (columns - 1) * gap) / columns).max(narrowest_w)
}

fn grow_scrolled(rect: ClipRect, flags: u32, halves: i32) -> ClipRect {
    let grow = |min: i32, max: i32| (i64::from(max) - i64::from(min)) * i64::from(halves) / 2;
    let w = if (flags & LAYOUT_SCROLL_X) != 0 {
        grow(rect.min_x, rect.max_x).clamp(0, i64::from(i32::MAX)) as i32
    } else {
        0
    };
    let h = if (flags & LAYOUT_SCROLL_Y) != 0 {
        grow(rect.min_y, rect.max_y).clamp(0, i64::from(i32::MAX)) as i32
    } else {
        0
    };
    ClipRect {
        min_x: rect.min_x.saturating_sub(w),
        min_y: rect.min_y.saturating_sub(h),
        max_x: rect.max_x.saturating_add(w),
        max_y: rect.max_y.saturating_add(h),
    }
}

fn calculate_distance(shown: ClipRect, picture_box: ClipRect) -> u64 {
    let gap = |[shown_min, shown_max]: [i32; 2], [box_min, box_max]: [i32; 2]| {
        let before = i64::from(shown_min) - i64::from(box_max);
        let after = i64::from(box_min) - i64::from(shown_max);
        before.max(after).max(0) as u64
    };
    [HORIZONTAL, VERTICAL]
        .map(|axis| gap(shown.span(axis), picture_box.span(axis)))
        .iter()
        .sum()
}

fn calculate_watch_flags(clip: ClipRect) -> u32 {
    if clip.is_empty() { 0 } else { WATCH_FLAG_VISIBLE }
}

fn clamp_to_u16(value: i32) -> u16 {
    value.clamp(0, i32::from(u16::MAX)) as u16
}

// The store of a cold helper, which computes a size in `i64` and writes it back into a table of the solver
fn clamp_to_px(value: i64) -> i32 {
    value.clamp(0, MAX_PX.into()) as i32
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
pub(crate) mod tests;
